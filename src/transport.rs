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
use uuid::Uuid;

use crate::{
    Destination, LimitedWriter, MANIFEST, MAX_INDEX_SIZE, encode_source, format, parse_index,
    restore_checked, windows::invalid,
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
        if prefix.len() > 900 || (!prefix.is_empty() && !prefix.split('/').all(component)) {
            return Err(invalid("Préfixe S3 invalide"));
        }
        let id = Uuid::new_v4();
        let folder = if prefix.is_empty() {
            id.to_string()
        } else {
            format!("{prefix}/{id}")
        };
        let mut batch = Vec::new();
        let mut manifest = encode_source(source, block_size, |index, block, bytes, last| {
            batch.push((index, block.clone(), bytes.to_vec()));
            if batch.len() == CONCURRENCY || last {
                self.upload_batch(&folder, std::mem::take(&mut batch))?;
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

    fn upload_batch(
        &self,
        folder: &str,
        batch: Vec<(usize, format::Block, Vec<u8>)>,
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
                        self.put(
                            &key,
                            bytes,
                            "application/octet-stream",
                            &[
                                ("x-amz-meta-sha256", &block.sha256),
                                ("x-amz-meta-codec", codec),
                                ("x-amz-meta-decoded-length", &length),
                                ("x-amz-meta-stored-length", &stored_length),
                            ],
                        )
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
        let mut url = self.bucket_url.clone();
        url.path_segments_mut()
            .map_err(|_| invalid("Endpoint S3 invalide"))?
            .extend(key.split('/'));
        let mut headers = vec![("content-type", content_type)];
        headers.extend_from_slice(metadata);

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
            "PUT",
            url.as_str(),
            headers.iter().copied(),
            SignableBody::Bytes(&bytes),
        )
        .map_err(|_| invalid("Requête S3 invalide"))?;
        let (instructions, _) = sign(signable, &params)
            .map_err(|_| invalid("Échec de la signature S3"))?
            .into_parts();
        let mut signed = http::Request::put(url.as_str())
            .body(())
            .map_err(|_| invalid("Requête S3 invalide"))?;
        instructions.apply_to_request_http1x(&mut signed);
        let mut request = self.client.put(url).headers(signed.into_parts().0.headers);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request
            .body(bytes)
            .send()
            .map_err(|_| io::Error::other("Échec HTTP du PUT S3"))?;
        if response.status() != StatusCode::OK {
            return Err(status_error("PUT S3", response.status()));
        }
        Ok(())
    }
}

/// Restores a new directory from an unsigned HTTPS manifest URL.
pub fn restore_https(manifest_url: &str, destination: &Path) -> io::Result<()> {
    restore_url(manifest_url, destination, false)
}

fn restore_url(manifest_url: &str, destination: &Path, loopback_http: bool) -> io::Result<()> {
    let url = secure_url(manifest_url, loopback_http)?;
    restore_http(client(loopback_http)?, url, destination)
}

fn restore_http(client: Client, url: Url, destination: &Path) -> io::Result<()> {
    let destination = Destination::check(destination)?;
    let response = get(&client, url.clone())?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_INDEX_SIZE)
    {
        return Err(invalid("Manifeste trop volumineux"));
    }
    let manifest = parse_index(response)?;
    manifest.validate()?;

    let mut pending = VecDeque::new();
    let mut next_batch = manifest.blocks.iter().enumerate();
    restore_checked(&destination, &manifest, |index, _| {
        if pending.is_empty() {
            let batch = next_batch.by_ref().take(CONCURRENCY).collect::<Vec<_>>();
            pending = thread::scope(|scope| {
                let workers: Vec<_> = batch
                    .into_iter()
                    .map(|(id, block)| {
                        let client = &client;
                        let url = &url;
                        scope.spawn(move || {
                            download_block(client, url, id, block.stored_length).map_err(|error| {
                                io::Error::new(error.kind(), format!("Bloc {id} : {error}"))
                            })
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
    })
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
    let headers = response.headers();
    if headers.contains_key(CONTENT_RANGE)
        || headers
            .get(CONTENT_ENCODING)
            .is_some_and(|value| value != "identity")
    {
        return Err(invalid("Réponse HTTP partielle ou encodée"));
    }
    Ok(response)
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
