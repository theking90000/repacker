use std::{
    collections::VecDeque,
    io::{self, Read},
    path::Path,
    thread,
    time::{Duration, SystemTime},
};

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
    LimitedWriter, MANIFEST, MAX_INDEX_SIZE, encode_source, format, parse_index, windows::invalid,
};

const CONCURRENCY: usize = 4;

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
        let folder = export_folder(prefix, &id.to_string());
        let mut batch = Vec::new();
        let mut manifest = encode_source(source, block_size, |index, block, bytes, last| {
            batch.push((index, block.clone(), bytes.to_vec()));
            if batch.len() == CONCURRENCY || last {
                self.upload_batch(&folder, std::mem::take(&mut batch), false, false)?;
            }
            Ok(())
        })?;
        manifest.export_id = Some(id.to_string());
        let mut encoded = Vec::new();
        serde_json::to_writer(LimitedWriter(&mut encoded, MAX_INDEX_SIZE), &manifest)?;
        let key = format!("{folder}/{MANIFEST}");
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
        check_prefix(prefix)?;
        format::block_size(block_size)?;
        let source = crate::DirectoryChain::open(source)?;
        let session = crate::resume::session_dir_outside(session, source.path())?;
        let _lock = crate::resume::lock_session(session.path())?;
        let inventory = crate::Inventory::scan(source.path())?;
        let path = session.path().join("export.json");
        let saved = crate::resume::read_state::<ExportPlan>(&path)?;
        let continuing = saved.is_some();
        let plan = if let Some(plan) = saved {
            if plan.version != 1
                || plan.source != source.path().canonicalize()?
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
        let folder = export_folder(prefix, &plan.id);
        let key = format!("{folder}/{MANIFEST}");
        let existing = if continuing {
            self.get_signed(&key)?.map(read_index_bytes).transpose()?
        } else {
            None
        };
        let mut batch = Vec::new();
        let mut manifest = crate::encode_inventory(
            &source,
            inventory,
            block_size,
            |index, block, bytes, last| {
                batch.push((index, block.clone(), bytes.to_vec()));
                if batch.len() == CONCURRENCY || last {
                    self.upload_batch(
                        &folder,
                        std::mem::take(&mut batch),
                        continuing,
                        existing.is_some(),
                    )?;
                    report(index + 1);
                }
                Ok(())
            },
        )?;
        manifest.export_id = Some(plan.id);
        let mut encoded = Vec::new();
        serde_json::to_writer(LimitedWriter(&mut encoded, MAX_INDEX_SIZE), &manifest)?;
        if let Some(existing) = existing {
            if encoded != existing {
                return Err(invalid(
                    "Un manifeste différent est déjà publié pour cet export",
                ));
            }
        } else {
            self.put(&key, encoded, "application/json", &[])?;
        }
        Ok(key)
    }

    fn remote_block_matches(
        &self,
        key: &str,
        block: &format::Block,
        metadata: &[(&str, &str)],
    ) -> io::Result<bool> {
        let Some(mut response) = self.get_signed(key)? else {
            return Ok(false);
        };
        if response
            .content_length()
            .is_some_and(|len| len != block.stored_length)
            || metadata.iter().any(|(name, value)| {
                response.headers().get(*name).and_then(|h| h.to_str().ok()) != Some(*value)
            })
        {
            return Ok(false);
        }
        let mut hash = Sha256::new();
        let mut bytes = [0_u8; 64 * 1024];
        let mut remaining = block.stored_length;
        while remaining > 0 {
            let length = (remaining as usize).min(bytes.len());
            let read = response.read(&mut bytes[..length])?;
            if read == 0 {
                return Ok(false);
            }
            hash.update(&bytes[..read]);
            remaining -= read as u64;
        }
        Ok(
            response.read(&mut bytes[..1])? == 0
                && format!("{:x}", hash.finalize()) == block.sha256,
        )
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

    fn upload_batch(
        &self,
        folder: &str,
        batch: Vec<(usize, format::Block, Vec<u8>)>,
        check_remote: bool,
        published: bool,
    ) -> io::Result<()> {
        let group = thread::scope(|scope| {
            batch
                .into_iter()
                .map(|(index, block, bytes)| {
                    scope.spawn(move || {
                        let key = format!("{folder}/{}", format::object_name(index));
                        let length = block.length.to_string();
                        let stored_length = block.stored_length.to_string();
                        let codec = match block.codec {
                            format::Codec::Raw => "raw",
                            format::Codec::Zstd => "zstd",
                        };
                        let metadata = [
                            ("x-amz-meta-sha256", block.sha256.as_str()),
                            ("x-amz-meta-codec", codec),
                            ("x-amz-meta-decoded-length", length.as_str()),
                            ("x-amz-meta-stored-length", stored_length.as_str()),
                        ];
                        (|| {
                            if check_remote && self.remote_block_matches(&key, &block, &metadata)? {
                                return Ok(());
                            }
                            if published {
                                return Err(invalid(
                                    "Bloc incohérent après publication du manifeste",
                                ));
                            }
                            self.put(&key, bytes, "application/octet-stream", &metadata)
                        })()
                        .map_err(|error| {
                            io::Error::new(error.kind(), format!("Bloc {index} : {error}"))
                        })
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(join_worker)
                .collect::<Vec<_>>()
        });
        group.into_iter().collect()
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
    id: String,
    source: std::path::PathBuf,
    bucket: String,
    region: String,
    prefix: String,
    block_size: u64,
    inventory: crate::Inventory,
}

fn export_folder(prefix: &str, id: &str) -> String {
    if prefix.is_empty() {
        id.to_owned()
    } else {
        format!("{prefix}/{id}")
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
    restore_http(client(loopback_http)?, url, destination, |_| {})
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
    progress: impl FnMut(usize),
) -> io::Result<()> {
    let url = secure_url(manifest_url, false)?;
    restore_http(client(false)?, url, destination, progress)
}

fn restore_http(
    client: Client,
    url: Url,
    destination: &Path,
    report: impl FnMut(usize),
) -> io::Result<()> {
    let bytes = read_index_bytes(get(&client, url.clone())?)?;
    let manifest = parse_index(bytes.as_slice())?;
    let hash = crate::digest(&bytes);
    drop(bytes);

    let mut pending = VecDeque::new();
    crate::resume::restore_with_progress(
        destination,
        &manifest,
        hash,
        |index, _| {
            if pending.is_empty() {
                let batch = manifest
                    .blocks
                    .iter()
                    .enumerate()
                    .skip(index)
                    .take(CONCURRENCY)
                    .collect::<Vec<_>>();
                pending = thread::scope(|scope| {
                    let workers: Vec<_> = batch
                        .into_iter()
                        .map(|(id, block)| {
                            let client = &client;
                            let url = &url;
                            scope.spawn(move || {
                                download_block(client, url, id, block.stored_length).map_err(
                                    |error| {
                                        io::Error::new(error.kind(), format!("Bloc {id} : {error}"))
                                    },
                                )
                            })
                        })
                        .collect();
                    // Join every worker even when a transfer in the batch fails.
                    workers
                        .into_iter()
                        .map(join_worker)
                        .collect::<VecDeque<_>>()
                });
            }
            pending
                .pop_front()
                .ok_or_else(|| invalid(format!("Bloc {index} absent")))?
        },
        report,
    )
}

fn download_block(client: &Client, manifest: &Url, id: usize, size: u64) -> io::Result<Vec<u8>> {
    let url = manifest
        .join(&format::object_name(id))
        .map_err(|_| invalid("URL de bloc invalide"))?;
    let mut response = get(client, url)?;
    if response
        .content_length()
        .is_some_and(|length| length != size)
    {
        return Err(invalid("Longueur HTTP incompatible avec le manifeste"));
    }
    let mut bytes = vec![0; size as usize];
    response
        .read_exact(&mut bytes)
        .map_err(|_| invalid("Réponse HTTP incomplète"))?;
    if response
        .read(&mut [0])
        .map_err(|_| invalid("Réponse HTTP invalide"))?
        != 0
    {
        return Err(invalid("Réponse HTTP plus longue que le bloc déclaré"));
    }
    Ok(bytes)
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
