use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::{Condvar, Mutex, mpsc},
    thread,
    time::{Duration, SystemTime},
};

pub use crate::resume::{RestoreOutcome, RestorePreparation};
pub use aws_credential_types::Credentials;
use aws_sigv4::{
    http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    },
    sign::v4,
};
use reqwest::{
    StatusCode, Url,
    blocking::{Client, Response},
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE},
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    DirectoryChain, Inventory, LimitedWriter, MANIFEST, MAX_INDEX_SIZE, ZSTD_LEVEL,
    encode_inventory, format, parse_index, windows::invalid,
};

const CONCURRENCY: usize = 4;
pub const EXPORT_STATE_DIRECTORY: &str = "NetworkRepacker-resume";
const EXPORT_OWNER_FILE: &str = "owner.json";

struct SourceExportState {
    directory: crate::Directory,
    _lock: fs::File,
}

impl SourceExportState {
    fn open(source: &Path) -> io::Result<Self> {
        let path = source.join(EXPORT_STATE_DIRECTORY);
        let created = match fs::create_dir(&path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(error) => return Err(error),
        };
        let directory = crate::Directory::open(path)?;
        let marker = directory.path().join(EXPORT_OWNER_FILE);
        if created {
            let identity = crate::resume::directory_id(directory.path())?;
            let mut file = crate::new_file(&marker)?;
            file.write_all(&serde_json::to_vec(&(
                "NetworkRepacker-export-v1",
                identity,
            ))?)?;
            file.sync_all()?;
        }
        Self::require_exact_name(source)?;
        Self::validate_owner(directory.path())?;
        // Check for unknown entries before creating the lock or any plan.
        Self::validate_files(directory.path())?;
        let state = Self {
            _lock: crate::resume::lock_session(directory.path())?,
            directory,
        };
        state.validate(source)?;
        drop(tempfile::tempfile_in(state.directory.path())?);
        Ok(state)
    }

    fn validate_owner(path: &Path) -> io::Result<()> {
        let owner = crate::resume::read_state::<(String, [u32; 3])>(&path.join(EXPORT_OWNER_FILE))?;
        let expected = (
            "NetworkRepacker-export-v1".to_owned(),
            crate::resume::directory_id(path)?,
        );
        if owner != Some(expected) {
            return Err(invalid(format!(
                "Dossier réservé non reconnu : {}",
                path.display()
            )));
        }
        Ok(())
    }

    fn validate_files(path: &Path) -> io::Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if !matches!(
                entry.file_name().to_str(),
                Some(EXPORT_OWNER_FILE | "lock" | "export.json")
            ) {
                return Err(invalid(format!(
                    "Entrée inattendue dans le dossier réservé : {}",
                    entry.path().display()
                )));
            }
            crate::resume::open_writable(&entry.path(), false)?;
        }
        Ok(())
    }

    fn require_exact_name(source: &Path) -> io::Result<()> {
        // Exclude only the exact root entry, including on case-sensitive directories.
        for entry in fs::read_dir(source)? {
            if entry?.file_name() == EXPORT_STATE_DIRECTORY {
                return Ok(());
            }
        }
        Err(invalid(
            "Le nom du dossier réservé ne correspond pas exactement",
        ))
    }

    fn validate(&self, source: &Path) -> io::Result<()> {
        Self::require_exact_name(source)?;
        Self::validate_owner(self.directory.path())?;
        Self::validate_files(self.directory.path())
    }

    fn scan(&self, source: &Path, progress: impl FnMut(usize, u64)) -> io::Result<Inventory> {
        self.validate(source)?;
        Inventory::scan_with_progress_excluding(source, Some(EXPORT_STATE_DIRECTORY), progress)
    }
}

fn scan_export_without_source_state(
    source: &Path,
    progress: impl FnMut(usize, u64),
) -> io::Result<Inventory> {
    crate::windows::absent(&source.join(EXPORT_STATE_DIRECTORY))?;
    let inventory = Inventory::scan_with_progress(source, progress)?;
    crate::windows::absent(&source.join(EXPORT_STATE_DIRECTORY))?;
    if inventory
        .directories
        .iter()
        .any(|name| name == EXPORT_STATE_DIRECTORY)
    {
        return Err(invalid(
            "Le dossier de reprise est apparu pendant l’indexation",
        ));
    }
    Ok(inventory)
}

/// A path-style S3 destination. Credentials are explicit and remain in memory.
pub struct S3Upload {
    client: Client,
    bucket_url: Url,
    region: String,
    credentials: Credentials,
}

impl S3Upload {
    pub fn new(
        endpoint: &str,
        bucket: &str,
        region: &str,
        credentials: Credentials,
    ) -> io::Result<Self> {
        Self::connect(endpoint, bucket, region, credentials, false)
    }

    fn connect(
        endpoint: &str,
        bucket: &str,
        region: &str,
        credentials: Credentials,
        loopback_http: bool,
    ) -> io::Result<Self> {
        let mut url = secure_url(endpoint, loopback_http)?;
        if !(3..=63).contains(&bucket.len())
            || !bucket
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'.')
            || !bucket
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !bucket
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !component(region)
            || region.len() > 100
            || url
                .path()
                .trim_matches('/')
                .split('/')
                .any(|p| !p.is_empty() && !component(p))
        {
            return Err(invalid("Paramètres S3 invalides"));
        }
        url.path_segments_mut()
            .map_err(|_| invalid("Endpoint S3 invalide"))?
            .pop_if_empty()
            .push(bucket);
        Ok(Self {
            client: client(loopback_http)?,
            bucket_url: url,
            region: region.to_owned(),
            credentials,
        })
    }

    /// Uploads a new export and returns its manifest object key.
    pub fn upload(&self, source: &Path, prefix: &str, block_size: u64) -> io::Result<String> {
        check_prefix(prefix)?;
        let id = Uuid::new_v4();
        let id = id.to_string();
        let source = DirectoryChain::open(source)?;
        let inventory = scan_export_without_source_state(source.path(), |_, _| {})?;
        self.check_export_prefix(prefix, &inventory, block_size, None)?;
        let mut manifest = self.upload_blocks(
            &source,
            inventory,
            block_size,
            prefix,
            &id,
            false,
            || scan_export_without_source_state(source.path(), |_, _| {}),
            |_, _, _, _| {},
        )?;
        manifest.export_id = Some(id);
        let mut encoded = Vec::new();
        serde_json::to_writer(LimitedWriter(&mut encoded, MAX_INDEX_SIZE), &manifest)?;
        let key = export_key(prefix, MANIFEST);
        self.require_absent(&key)?;
        self.put(&key, encoded, "application/json", &[])?;
        Ok(key)
    }

    /// Starts or resumes one export from a dedicated private local session directory.
    /// A single writer owns this export. Reopening needs the same source and S3 destination.
    pub fn upload_resumable(
        &self,
        source: &Path,
        prefix: &str,
        block_size: u64,
        session: &Path,
    ) -> io::Result<String> {
        self.upload_resumable_with_progress(source, prefix, block_size, session, |_| {})
    }

    pub fn upload_resumable_with_progress(
        &self,
        source: &Path,
        prefix: &str,
        block_size: u64,
        session: &Path,
        mut report: impl FnMut(usize),
    ) -> io::Result<String> {
        self.upload_resumable_with_transfer_progress(
            source,
            prefix,
            block_size,
            session,
            |_, _| {},
            |done, _, _| {
                if done != 0 {
                    report(done);
                }
            },
        )
    }

    /// Reports confirmed blocks, total blocks and cumulative bytes PUT in this run.
    pub fn upload_resumable_with_transfer_progress(
        &self,
        source: &Path,
        prefix: &str,
        block_size: u64,
        session: &Path,
        indexing: impl FnMut(usize, u64),
        mut report: impl FnMut(usize, usize, u64),
    ) -> io::Result<String> {
        self.upload_resumable_with_byte_progress(
            source,
            prefix,
            block_size,
            session,
            indexing,
            |done, total, stored, _| report(done, total, stored),
        )
    }

    /// Reports confirmed blocks, total blocks, bytes PUT, and their original size.
    pub fn upload_resumable_with_byte_progress(
        &self,
        source: &Path,
        prefix: &str,
        block_size: u64,
        session: &Path,
        indexing: impl FnMut(usize, u64),
        report: impl FnMut(usize, usize, u64, u64),
    ) -> io::Result<String> {
        check_prefix(prefix)?;
        format::block_size(block_size)?;
        let source = crate::DirectoryChain::open(source)?;
        crate::windows::absent(&source.path().join(EXPORT_STATE_DIRECTORY))?;
        let session = crate::resume::session_dir_outside(session, source.path())?;
        let _lock = crate::resume::lock_session(session.path())?;
        let inventory = scan_export_without_source_state(source.path(), indexing)?;
        self.export_with_plan(
            &source,
            prefix,
            block_size,
            session.path(),
            inventory,
            || scan_export_without_source_state(source.path(), |_, _| {}),
            report,
        )
    }

    /// Resumes from the visible, owned journal inside the source folder.
    /// Returns the manifest key and any warning from cleanup after publication.
    pub fn upload_from_source_state(
        &self,
        source: &Path,
        prefix: &str,
        block_size: u64,
        indexing: impl FnMut(usize, u64),
        report: impl FnMut(usize, usize, u64, u64),
    ) -> io::Result<(String, Option<String>)> {
        check_prefix(prefix)?;
        format::block_size(block_size)?;
        let source = DirectoryChain::open(source)?;
        let state = SourceExportState::open(source.path())?;
        let inventory = state.scan(source.path(), indexing)?;
        state.validate(source.path())?;
        let key = self.export_with_plan(
            &source,
            prefix,
            block_size,
            state.directory.path(),
            inventory,
            || state.scan(source.path(), |_, _| {}),
            report,
        )?;
        let cleanup = state
            .validate(source.path())
            .and_then(|()| fs::remove_file(state.directory.path().join("export.json")));
        Ok((key, cleanup.err().map(|error| error.to_string())))
    }

    fn export_with_plan(
        &self,
        source: &DirectoryChain,
        prefix: &str,
        block_size: u64,
        session: &Path,
        inventory: Inventory,
        rescan: impl Fn() -> io::Result<Inventory>,
        report: impl FnMut(usize, usize, u64, u64),
    ) -> io::Result<String> {
        let path = session.join("export.json");
        let saved = crate::resume::read_state::<ExportPlan>(&path)?;
        let continuing = saved.is_some();
        let plan = if let Some(plan) = saved {
            if plan.version != 1
                || plan.compression_level != Some(ZSTD_LEVEL)
                || !plan.direct_prefix
            {
                return Err(invalid(
                    "Session d’export incompatible. Lancez un nouvel export.",
                ));
            }
            if plan.source != source.path().canonicalize()?
                || plan.bucket != self.bucket_url.as_str()
                || plan.region != self.region
                || plan.prefix != prefix
                || plan.block_size != block_size
                || !Uuid::parse_str(&plan.id).is_ok_and(|id| id.to_string() == plan.id)
            {
                return Err(invalid(
                    "La configuration ne correspond pas au plan d’export",
                ));
            }
            plan.inventory.matches(&inventory)?;
            plan
        } else {
            let plan = ExportPlan {
                version: 1,
                compression_level: Some(ZSTD_LEVEL),
                direct_prefix: true,
                id: Uuid::new_v4().to_string(),
                source: source.path().canonicalize()?,
                bucket: self.bucket_url.as_str().to_owned(),
                region: self.region.clone(),
                prefix: prefix.to_owned(),
                block_size,
                inventory: inventory.clone(),
            };
            crate::resume::write_state(&path, &plan)?;
            plan
        };
        let key = export_key(prefix, MANIFEST);
        let present = self.check_export_prefix(
            prefix,
            &inventory,
            block_size,
            continuing.then_some(plan.id.as_str()),
        )?;
        if !present.is_empty() {
            // Validate every existing block against the source before issuing any PUT.
            encode_inventory(
                source,
                inventory.clone(),
                block_size,
                &rescan,
                |_| {},
                |index, block, _| {
                    if present.contains(&index)
                        && !self.confirm_export_block(prefix, index, block, &plan.id)?
                    {
                        return Err(invalid(format!("Bloc de reprise absent : {index}")));
                    }
                    Ok(())
                },
            )?;
            self.require_absent(&key)?;
        }
        let mut manifest = self.upload_blocks(
            source, inventory, block_size, prefix, &plan.id, continuing, rescan, report,
        )?;
        manifest.export_id = Some(plan.id);
        let mut encoded = Vec::new();
        serde_json::to_writer(LimitedWriter(&mut encoded, MAX_INDEX_SIZE), &manifest)?;
        self.require_absent(&key)?;
        self.put(&key, encoded, "application/json", &[])?;
        Ok(key)
    }

    fn remote_block_matches(
        &self,
        key: &str,
        block: &format::Block,
        metadata: &[(&str, &str)],
    ) -> io::Result<Option<bool>> {
        let Some(mut response) = self.get_signed(key)? else {
            return Ok(None);
        };
        if response
            .content_length()
            .is_some_and(|len| len != block.stored_length)
            || metadata.iter().any(|(name, value)| {
                response.headers().get(*name).and_then(|h| h.to_str().ok()) != Some(*value)
            })
        {
            return Ok(Some(false));
        }
        let mut hash = Sha256::new();
        let mut bytes = [0_u8; 64 * 1024];
        let mut remaining = block.stored_length;
        while remaining > 0 {
            let length = (remaining as usize).min(bytes.len());
            let read = response.read(&mut bytes[..length])?;
            if read == 0 {
                return Ok(Some(false));
            }
            hash.update(&bytes[..read]);
            remaining -= read as u64;
        }
        Ok(Some(
            response.read(&mut bytes[..1])? == 0
                && format!("{:x}", hash.finalize()) == block.sha256,
        ))
    }

    fn head_signed(&self, key: &str) -> io::Result<Option<Response>> {
        let response = self.send_signed(reqwest::Method::HEAD, key, None, &[])?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::OK => Ok(Some(response)),
            status => Err(status_error("HEAD S3", status)),
        }
    }

    fn require_absent(&self, key: &str) -> io::Result<()> {
        if self.head_signed(key)?.is_some() {
            return Err(invalid(format!("Objet S3 déjà présent : {key}")));
        }
        Ok(())
    }

    fn check_export_prefix(
        &self,
        prefix: &str,
        inventory: &Inventory,
        block_size: u64,
        owner: Option<&str>,
    ) -> io::Result<std::collections::BTreeSet<usize>> {
        let block_size = format::block_size(block_size)?;
        self.require_absent(&export_key(prefix, MANIFEST))?;
        let total = inventory.files.iter().try_fold(0_u64, |sum, file| {
            sum.checked_add(file.length)
                .ok_or_else(|| invalid("Flux trop long"))
        })?;
        let blocks = format::block_count(total, block_size)?;
        self.require_absent(&export_key(prefix, &format::object_name(blocks)))?;
        thread::scope(|scope| {
            let workers = (0..CONCURRENCY.min(blocks))
                .map(|start| {
                    scope.spawn(move || {
                        let mut present = Vec::new();
                        for index in (start..blocks).step_by(CONCURRENCY) {
                            let key = export_key(prefix, &format::object_name(index));
                            if let Some(response) = self.head_signed(&key)? {
                                let actual = response
                                    .headers()
                                    .get("x-amz-meta-export-id")
                                    .and_then(|value| value.to_str().ok());
                                if owner.is_none() || actual != owner {
                                    return Err(invalid(format!("Collision S3 : {key}")));
                                }
                                present.push(index);
                            }
                        }
                        Ok(present)
                    })
                })
                .collect::<Vec<_>>();
            let results = workers.into_iter().map(join_worker).collect::<Vec<_>>();
            Ok(results
                .into_iter()
                .collect::<io::Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect())
        })
    }

    fn get_signed(&self, key: &str) -> io::Result<Option<Response>> {
        let response = self.send_signed(
            reqwest::Method::GET,
            key,
            None,
            &[("accept-encoding", "identity")],
        )?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::OK => {
                check_full_response(&response)?;
                Ok(Some(response))
            }
            status => Err(status_error("GET S3", status)),
        }
    }

    fn upload_blocks(
        &self,
        source: &DirectoryChain,
        inventory: Inventory,
        block_size: u64,
        folder: &str,
        owner: &str,
        check_remote: bool,
        rescan: impl FnOnce() -> io::Result<Inventory>,
        report: impl FnMut(usize, usize, u64, u64),
    ) -> io::Result<format::Manifest> {
        thread::scope(|scope| {
            let (send, receive) = mpsc::channel();
            let mut active = 0;
            let mut confirmed = 0;
            let mut uploaded = 0;
            let mut original = 0;
            let total = Cell::new(0);
            let report = RefCell::new(report);
            let mut confirm = |result: io::Result<(u64, u64)>| {
                let (stored, logical) = result?;
                uploaded += stored;
                original += logical;
                confirmed += 1;
                report.borrow_mut()(confirmed, total.get(), uploaded, original);
                Ok::<_, io::Error>(())
            };
            let wait = || {
                receive
                    .recv()
                    .map_err(|_| io::Error::other("Worker S3 interrompu"))
            };
            let manifest = encode_inventory(
                source,
                inventory,
                block_size,
                rescan,
                |count| {
                    total.set(count);
                    report.borrow_mut()(0, count, 0, 0);
                },
                |index, block, bytes| {
                    while let Ok(result) = receive.try_recv() {
                        active -= 1;
                        confirm(result)?;
                    }
                    if active == CONCURRENCY {
                        confirm(wait()?)?;
                        active -= 1;
                    }
                    let send = send.clone();
                    let block = block.clone();
                    thread::Builder::new().spawn_scoped(scope, move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            self.upload_block(folder, index, block, bytes, owner, check_remote)
                        }))
                        .unwrap_or_else(|_| Err(io::Error::other("Worker S3 interrompu")));
                        let _ = send.send(result);
                    })?;
                    active += 1;
                    Ok(())
                },
            )?;
            for _ in 0..active {
                confirm(wait()?)?;
            }
            Ok(manifest)
        })
    }

    fn upload_block(
        &self,
        folder: &str,
        index: usize,
        block: format::Block,
        bytes: Vec<u8>,
        owner: &str,
        check_remote: bool,
    ) -> io::Result<(u64, u64)> {
        let key = export_key(folder, &format::object_name(index));
        (|| -> io::Result<(u64, u64)> {
            if check_remote {
                if self.confirm_export_block(folder, index, &block, owner)? {
                    return Ok((0, 0));
                }
            } else {
                self.require_absent(&key)?;
            }
            self.put(
                &key,
                bytes,
                "application/octet-stream",
                &export_block_metadata(
                    &block,
                    owner,
                    &block.length.to_string(),
                    &block.stored_length.to_string(),
                ),
            )?;
            Ok((block.stored_length, block.length))
        })()
        .map_err(|error| io::Error::new(error.kind(), format!("Bloc {index} : {error}")))
    }

    fn confirm_export_block(
        &self,
        prefix: &str,
        index: usize,
        block: &format::Block,
        owner: &str,
    ) -> io::Result<bool> {
        let key = export_key(prefix, &format::object_name(index));
        let length = block.length.to_string();
        let stored_length = block.stored_length.to_string();
        let metadata = export_block_metadata(block, owner, &length, &stored_length);
        match self.remote_block_matches(&key, block, &metadata)? {
            Some(true) => Ok(true),
            Some(false) => Err(invalid(format!(
                "Bloc S3 incompatible avec cette reprise : {key}"
            ))),
            None => Ok(false),
        }
    }

    fn put(
        &self,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
        metadata: &[(&str, &str)],
    ) -> io::Result<()> {
        let mut headers = vec![("content-type", content_type)];
        headers.extend_from_slice(metadata);
        let response = self.send_signed(reqwest::Method::PUT, key, Some(bytes), &headers)?;
        if response.status() != StatusCode::OK {
            return Err(status_error("PUT S3", response.status()));
        }
        Ok(())
    }

    fn send_signed(
        &self,
        method: reqwest::Method,
        key: &str,
        bytes: Option<Vec<u8>>,
        headers: &[(&str, &str)],
    ) -> io::Result<Response> {
        let mut url = self.bucket_url.clone();
        url.path_segments_mut()
            .map_err(|_| invalid("Endpoint S3 invalide"))?
            .extend(key.split('/'));
        let identity = self.credentials.clone().into();
        let mut settings = SigningSettings::default();
        settings.percent_encoding_mode = PercentEncodingMode::Single;
        settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
        let params = v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.region)
            .name("s3")
            .time(SystemTime::now())
            .settings(settings)
            .build()
            .map_err(|_| invalid("Paramètres de signature S3 invalides"))?
            .into();
        let signable = SignableRequest::new(
            method.as_str(),
            url.as_str(),
            headers.iter().copied(),
            SignableBody::Bytes(bytes.as_deref().unwrap_or_default()),
        )
        .map_err(|_| invalid("Requête S3 invalide"))?;
        let (instructions, _) = sign(signable, &params)
            .map_err(|_| invalid("Échec de la signature S3"))?
            .into_parts();
        let mut signed = http::Request::builder()
            .method(&method)
            .uri(url.as_str())
            .body(())
            .map_err(|_| invalid("Requête S3 invalide"))?;
        instructions.apply_to_request_http1x(&mut signed);
        let mut request = self
            .client
            .request(method, url)
            .headers(signed.into_parts().0.headers);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(bytes) = bytes {
            request = request.body(bytes);
        }
        request
            .send()
            .map_err(|_| io::Error::other("Échec HTTP de la requête signée S3"))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ExportPlan {
    version: u32,
    compression_level: Option<i32>,
    #[serde(default)]
    direct_prefix: bool,
    id: String,
    source: std::path::PathBuf,
    bucket: String,
    region: String,
    prefix: String,
    block_size: u64,
    inventory: crate::Inventory,
}

fn export_block_metadata<'a>(
    block: &'a format::Block,
    owner: &'a str,
    length: &'a str,
    stored_length: &'a str,
) -> [(&'static str, &'a str); 5] {
    let codec = match block.codec {
        format::Codec::Raw => "raw",
        format::Codec::Zstd => "zstd",
    };
    [
        ("x-amz-meta-export-id", owner),
        ("x-amz-meta-sha256", &block.sha256),
        ("x-amz-meta-codec", codec),
        ("x-amz-meta-decoded-length", length),
        ("x-amz-meta-stored-length", stored_length),
    ]
}

fn export_key(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

fn check_prefix(prefix: &str) -> io::Result<()> {
    if prefix.len() > 900 || (!prefix.is_empty() && !prefix.split('/').all(component)) {
        return Err(invalid("Préfixe S3 invalide"));
    }
    Ok(())
}

fn read_index_bytes(response: Response) -> io::Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_INDEX_SIZE)
    {
        return Err(invalid("Manifeste trop volumineux"));
    }
    let mut bytes = Vec::new();
    response.take(MAX_INDEX_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INDEX_SIZE {
        return Err(invalid("Manifeste trop volumineux"));
    }
    Ok(bytes)
}

/// Restores a new directory from an unsigned HTTPS manifest URL.
pub fn restore_https(manifest_url: &str, destination: &Path) -> io::Result<()> {
    restore_url(manifest_url, destination, false)
}

fn restore_url(manifest_url: &str, destination: &Path, loopback_http: bool) -> io::Result<()> {
    let url = secure_url(manifest_url, loopback_http)?;
    restore_http(
        client(loopback_http)?,
        url,
        destination,
        &RestoreControl::default(),
        |_, _| {},
        |_| {},
        |_| {},
    )
    .map(|_| ())
}

/// Checks that the unsigned URL serves a valid manifest and all objects answer
/// anonymous HEAD requests with the expected stored length.
pub fn verify_public_access(manifest_url: &str) -> io::Result<()> {
    let url = secure_url(manifest_url, false)?;
    let client = client(false)?;
    let data = read_index_bytes(get(&client, url.clone())?)?;
    let manifest = parse_index(data.as_slice())?;
    manifest.validate()?;
    for (base, blocks) in manifest.blocks.chunks(CONCURRENCY).enumerate() {
        let results = thread::scope(|scope| {
            let handles = blocks
                .iter()
                .enumerate()
                .map(|(offset, block)| {
                    let client = &client;
                    let url = &url;
                    scope.spawn(move || {
                        let id = base * CONCURRENCY + offset;
                        let object = url
                            .join(&format::object_name(id))
                            .map_err(|_| invalid("URL de bloc invalide"))?;
                        let response = client
                            .head(object)
                            .header(ACCEPT_ENCODING, "identity")
                            .send()
                            .map_err(|_| io::Error::other("Échec du HEAD anonyme"))?;
                        if response.status() != StatusCode::OK {
                            return Err(status_error("HEAD anonyme", response.status()));
                        }
                        check_full_response(&response)?;
                        let length = response
                            .headers()
                            .get(reqwest::header::CONTENT_LENGTH)
                            .and_then(|value| value.to_str().ok())
                            .and_then(|value| value.parse::<u64>().ok());
                        if length != Some(block.stored_length) {
                            return Err(invalid(format!(
                                "Longueur publique inattendue pour le bloc {id}"
                            )));
                        }
                        Ok(())
                    })
                })
                .collect::<Vec<_>>();
            handles.into_iter().map(join_worker).collect::<Vec<_>>()
        });
        results.into_iter().collect::<io::Result<()>>()?;
    }
    Ok(())
}

pub fn restore_https_with_progress(
    manifest_url: &str,
    destination: &Path,
    mut progress: impl FnMut(usize),
) -> io::Result<()> {
    restore_https_with_block_progress(manifest_url, destination, |done, _| progress(done))
}

pub fn restore_https_with_block_progress(
    manifest_url: &str,
    destination: &Path,
    progress: impl FnMut(usize, usize),
) -> io::Result<()> {
    restore_https_with_write_progress(manifest_url, destination, progress, |_| {})
}

pub fn restore_https_with_write_progress(
    manifest_url: &str,
    destination: &Path,
    confirmed: impl FnMut(usize, usize),
    written: impl FnMut(u64),
) -> io::Result<()> {
    restore_https_controlled(
        manifest_url,
        destination,
        &RestoreControl::default(),
        confirmed,
        written,
    )
    .map(|_| ())
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum RestoreState {
    #[default]
    Running,
    Pausing,
    Paused,
    Cancelling,
    Publishing,
}

#[derive(Default)]
pub struct RestoreControl {
    state: Mutex<RestoreState>,
    changed: Condvar,
}

impl RestoreControl {
    pub fn state(&self) -> RestoreState {
        *self.state.lock().unwrap()
    }

    pub fn pause(&self) {
        let mut state = self.state.lock().unwrap();
        if *state == RestoreState::Running {
            *state = RestoreState::Pausing;
        }
    }

    pub fn resume(&self) {
        let mut state = self.state.lock().unwrap();
        if *state == RestoreState::Paused {
            *state = RestoreState::Running;
            self.changed.notify_one();
        }
    }

    pub fn cancel(&self) {
        let mut state = self.state.lock().unwrap();
        if *state != RestoreState::Publishing {
            *state = RestoreState::Cancelling;
            self.changed.notify_one();
        }
    }
}

/// Returns false after a confirmed cancellation and cleanup.
pub fn restore_https_controlled(
    manifest_url: &str,
    destination: &Path,
    control: &RestoreControl,
    confirmed: impl FnMut(usize, usize),
    written: impl FnMut(u64),
) -> io::Result<bool> {
    restore_https_with_phases(
        manifest_url,
        destination,
        control,
        confirmed,
        written,
        |_| {},
    )
    .map(|outcome| outcome.published)
}

pub fn restore_https_with_phases(
    manifest_url: &str,
    destination: &Path,
    control: &RestoreControl,
    confirmed: impl FnMut(usize, usize),
    written: impl FnMut(u64),
    preparation: impl FnMut(RestorePreparation),
) -> io::Result<RestoreOutcome> {
    restore_http(
        client(false)?,
        secure_url(manifest_url, false)?,
        destination,
        control,
        confirmed,
        written,
        preparation,
    )
}

fn restore_http(
    client: Client,
    url: Url,
    destination: &Path,
    control: &RestoreControl,
    report: impl FnMut(usize, usize),
    written: impl FnMut(u64),
    preparation: impl FnMut(RestorePreparation),
) -> io::Result<RestoreOutcome> {
    use crate::resume::RestoreStep;
    let bytes = read_index_bytes(get(&client, url.clone())?)?;
    let manifest = parse_index(bytes.as_slice())?;
    let hash = crate::digest(&bytes);
    drop(bytes);

    thread::scope(|scope| {
        let mut pending = VecDeque::new();
        let mut current = None::<thread::ScopedJoinHandle<'_, io::Result<()>>>;
        crate::resume::restore_streaming(
            destination,
            &manifest,
            hash,
            |index| {
                if let Some(worker) = current.take() {
                    join_worker(worker)?;
                }
                let mut state = control.state.lock().unwrap();
                if pending.is_empty() {
                    if *state == RestoreState::Pausing {
                        *state = RestoreState::Paused;
                    }
                    while *state == RestoreState::Paused {
                        state = control.changed.wait(state).unwrap();
                    }
                    if *state == RestoreState::Cancelling {
                        return Ok(RestoreStep::Cancel);
                    }
                }
                let Some(index) = index else {
                    *state = RestoreState::Publishing;
                    return Ok(RestoreStep::Publish);
                };
                while *state == RestoreState::Running && pending.len() < CONCURRENCY {
                    let id = index + pending.len();
                    let Some(block) = manifest.blocks.get(id) else {
                        break;
                    };
                    let (send, receive) = mpsc::sync_channel(2);
                    let client = &client;
                    let url = &url;
                    let worker = thread::Builder::new().spawn_scoped(scope, move || {
                        let result = stream_block(client, url, id, block, &send).map_err(|error| {
                            io::Error::new(error.kind(), format!("Bloc {id} : {error}"))
                        });
                        let _ = send.send(result.map(|()| Vec::new()));
                        Ok(())
                    })?;
                    pending.push_back((receive, worker));
                }
                let (receive, worker) =
                    pending.pop_front().ok_or_else(|| invalid("Bloc absent"))?;
                current = Some(worker);
                Ok(RestoreStep::Read(Box::new(BlockPipe {
                    receive,
                    chunk: io::Cursor::new(Vec::new()),
                })))
            },
            report,
            written,
            preparation,
        )
    })
}

// Only an empty message marks verified EOF.
struct BlockPipe {
    receive: mpsc::Receiver<io::Result<Vec<u8>>>,
    chunk: io::Cursor<Vec<u8>>,
}

impl Read for BlockPipe {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let count = self.chunk.read(out)?;
        if count != 0 {
            return Ok(count);
        }
        let chunk = self
            .receive
            .recv()
            .map_err(|_| io::Error::other("Flux de restauration interrompu"))??;
        self.chunk = io::Cursor::new(chunk);
        self.chunk.read(out)
    }
}

struct StoredBlock {
    body: io::Take<Response>,
    hash: Sha256,
}

impl Read for StoredBlock {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = self.body.read(out)?;
        self.hash.update(&out[..count]);
        Ok(count)
    }
}

fn stream_block(
    client: &Client,
    manifest: &Url,
    id: usize,
    block: &format::Block,
    send: &mpsc::SyncSender<io::Result<Vec<u8>>>,
) -> io::Result<()> {
    let url = manifest
        .join(&format::object_name(id))
        .map_err(|_| invalid("URL de bloc invalide"))?;
    let response = get(client, url)?;
    if response
        .content_length()
        .is_some_and(|len| len != block.stored_length)
    {
        return Err(invalid("Longueur HTTP incompatible avec le manifeste"));
    }
    let mut stored = StoredBlock {
        body: response.take(block.stored_length),
        hash: Sha256::new(),
    };
    if block.codec == format::Codec::Zstd {
        let mut magic = [0; 4];
        stored.read_exact(&mut magic)?;
        if magic != [0x28, 0xb5, 0x2f, 0xfd] {
            return Err(invalid("Trame zstd invalide"));
        }
        let input = io::Cursor::new(magic).chain(&mut stored);
        let mut decoder = zstd::stream::read::Decoder::new(input)?.single_frame();
        decoder.window_log_max(crate::MAX_WINDOW_LOG)?;
        send_decoded(&mut decoder, send)?;
        if decoder.finish().read(&mut [0])? != 0 {
            return Err(invalid("Données après la trame zstd"));
        }
    } else {
        send_decoded(&mut stored, send)?;
    }
    if stored.body.limit() != 0 || stored.body.into_inner().read(&mut [0])? != 0 {
        return Err(invalid("Longueur stockée invalide"));
    }
    if format!("{:x}", stored.hash.finalize()) != block.sha256 {
        return Err(invalid("SHA-256 du bloc invalide"));
    }
    Ok(())
}

fn send_decoded(
    input: &mut impl Read,
    send: &mpsc::SyncSender<io::Result<Vec<u8>>>,
) -> io::Result<()> {
    loop {
        let mut chunk = vec![0; 64 * 1024];
        let count = input.read(&mut chunk)?;
        if count == 0 {
            return Ok(());
        }
        chunk.truncate(count);
        send.send(Ok(chunk))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Restauration interrompue"))?;
    }
}

fn get(client: &Client, url: Url) -> io::Result<Response> {
    let response = client
        .get(url)
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .map_err(|_| io::Error::other("Échec HTTP du GET anonyme"))?;
    if response.status() != StatusCode::OK {
        return Err(status_error("GET anonyme", response.status()));
    }
    check_full_response(&response)?;
    Ok(response)
}

fn check_full_response(response: &Response) -> io::Result<()> {
    let headers = response.headers();
    if headers.contains_key(CONTENT_RANGE)
        || headers
            .get(CONTENT_ENCODING)
            .is_some_and(|value| value != "identity")
    {
        return Err(invalid("Réponse HTTP partielle ou encodée"));
    }
    Ok(())
}

fn secure_url(value: &str, loopback_http: bool) -> io::Result<Url> {
    let url = Url::parse(value).map_err(|_| invalid("URL invalide"))?;
    let acceptable_http =
        loopback_http && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    if (url.scheme() != "https" && !acceptable_http)
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "Une URL HTTPS sans identifiants, requête ni fragment est requise",
        ));
    }
    Ok(url)
}

fn client(loopback_http: bool) -> io::Result<Client> {
    Client::builder()
        .https_only(!loopback_http)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .pool_max_idle_per_host(CONCURRENCY)
        .build()
        .map_err(|_| io::Error::other("Impossible d’initialiser le client HTTP"))
}

fn component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
}

fn status_error(operation: &str, status: StatusCode) -> io::Error {
    io::Error::other(format!("{operation} : HTTP {}", status.as_u16()))
}

fn join_worker<T>(worker: thread::ScopedJoinHandle<'_, io::Result<T>>) -> io::Result<T> {
    worker
        .join()
        .map_err(|_| io::Error::other("Une tâche de transport s’est arrêtée"))?
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
