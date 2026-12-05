use super::*;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::Command,
    sync::{Arc, Mutex},
};

fn workspace() -> io::Result<tempfile::TempDir> {
    tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target"))
}

fn source(root: &Path) -> io::Result<(std::path::PathBuf, Vec<u8>)> {
    let path = root.join("source");
    let bytes = vec![73; 343];
    fs::create_dir_all(path.join("nested/empty"))?;
    fs::write(path.join("intro"), b"abc")?;
    fs::write(path.join("nested/data"), &bytes)?;
    fs::write(path.join("nested/zero"), [])?;
    Ok((path, bytes))
}

#[test]
fn signed_put_and_anonymous_get_fixture() -> io::Result<()> {
    let root = workspace()?;
    let (source, bytes) = source(root.path())?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let objects = Arc::new(Mutex::new(BTreeMap::<String, Vec<u8>>::new()));
    let backing = objects.clone();
    // Export, successful restore, corruption, then retry of the last block and two HTTP errors.
    let server = thread::spawn(move || -> io::Result<()> {
        for _ in 0..(7 + 7 + 7 + 1 + 1 + 2) {
            let (mut stream, _) = listener.accept()?;
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&mut stream);
            let mut first = String::new();
            reader.read_line(&mut first)?;
            let mut request_line = first.split_whitespace();
            let method = request_line.next().unwrap();
            let path = request_line.next().unwrap();
            let mut headers = BTreeMap::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line)?;
                if line.trim().is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }

            let mut store = backing.lock().unwrap();
            let (status, body, extra) = match method {
                "PUT" => {
                    assert!(headers["authorization"].starts_with("AWS4-HMAC-SHA256 "));
                    assert!(!headers.contains_key("if-none-match"));
                    assert!(!headers.contains_key("x-amz-acl"));
                    let mut body = vec![0; headers["content-length"].parse().unwrap()];
                    reader.read_exact(&mut body)?;
                    assert_eq!(headers["x-amz-content-sha256"], crate::digest(&body));
                    if path.ends_with(MANIFEST) {
                        let parsed = parse_index(body.as_slice())?;
                        assert_eq!(parsed.blocks.len(), 6);
                        assert_eq!(store.len(), 6);
                        for (id, block) in parsed.blocks.iter().enumerate() {
                            let key = format!(
                                "{}{}",
                                path.strip_suffix(MANIFEST).unwrap(),
                                format::object_name(id)
                            );
                            assert_eq!(crate::digest(&store[&key]), block.sha256);
                        }
                    } else {
                        assert_eq!(headers["x-amz-meta-sha256"], crate::digest(&body));
                    }
                    assert!(store.insert(path.to_owned(), body).is_none());
                    ("200 OK", Vec::new(), "")
                }
                "GET" => {
                    for forbidden in ["authorization", "cookie", "range", "x-amz-security-token"] {
                        assert!(!headers.contains_key(forbidden));
                    }
                    if path == "/redirect" {
                        ("302 Found", Vec::new(), "Location: /not-allowed\r\n")
                    } else if path == "/partial" {
                        (
                            "206 Partial Content",
                            Vec::new(),
                            "Content-Range: bytes 0-0/1\r\n",
                        )
                    } else {
                        ("200 OK", store[path].clone(), "")
                    }
                }
                _ => panic!("Unexpected HTTP method"),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )?;
            stream.write_all(&body)?;
        }
        Ok(())
    });
    let upload = S3Upload::connect(
        &endpoint,
        "fixture-bucket",
        "us-east-1",
        Credentials::new("fixture-access", "fixture-secret", None, None, "fixture"),
        true,
    )?;
    let key = upload.upload(&source, "sample/nested", 64)?;
    let url = format!("{endpoint}/fixture-bucket/{key}");
    let dest = root.path().join("restored");
    assert!(
        restore_https(&url, &dest).is_err(),
        "production requires TLS"
    );
    restore_url(&url, &dest, true)?;
    assert_eq!(fs::read(dest.join("nested/data"))?, bytes);
    assert_eq!(fs::read(dest.join("intro"))?, b"abc");
    assert!(dest.join("nested/empty").is_dir());
    assert_eq!(fs::metadata(dest.join("nested/zero"))?.len(), 0);

    let last = format!(
        "/fixture-bucket/{}{}",
        key.strip_suffix(MANIFEST).unwrap(),
        format::object_name(5)
    );
    objects.lock().unwrap().get_mut(&last).unwrap()[0] ^= 1;
    let rejected = root.path().join("rejected");
    let err = restore_url(&url, &rejected, true).unwrap_err();
    assert!(err.to_string().contains("SHA-256"), "{err}");
    for (path, code) in [("redirect", "302"), ("partial", "206")] {
        let err = restore_url(&format!("{endpoint}/{path}"), &rejected, true).unwrap_err();
        assert!(err.to_string().contains(code), "{err}");
    }
    assert!(!rejected.exists());
    objects.lock().unwrap().get_mut(&last).unwrap()[0] ^= 1;
    restore_url(&url, &rejected, true)?;
    assert_eq!(fs::read(rejected.join("nested/data"))?, bytes);
    join_worker_result(server.join())?;
    Ok(())
}

fn join_worker_result(result: thread::Result<io::Result<()>>) -> io::Result<()> {
    result.map_err(|_| io::Error::other("La fixture HTTP s’est arrêtée"))?
}

#[test]
#[ignore = "Requires an explicitly authorized profile, endpoint and test bucket"]
fn configured_s3_synthetic_round_trip() -> io::Result<()> {
    use aws_config::profile::ProfileFileCredentialsProvider;
    use aws_credential_types::provider::ProvideCredentials;
    let endpoint = test_setting("ENDPOINT")?;
    let bucket = test_setting("BUCKET")?;
    let profile = test_setting("PROFILE")?;
    let region = test_setting("REGION")?;

    let root = workspace()?;
    let (source, bytes) = source(root.path())?;
    let runtime = tokio::runtime::Runtime::new()?;
    let provider = ProfileFileCredentialsProvider::builder()
        .profile_name(&profile)
        .build();
    let credentials = runtime
        .block_on(provider.provide_credentials())
        .map_err(|_| io::Error::other("Profil s3 indisponible"))?;
    drop(runtime);

    let upload = S3Upload::new(&endpoint, &bucket, &region, credentials)?;
    let key = upload.upload(&source, "networkrepacker-test", 64)?;
    eprintln!("Clé de manifeste créée : {key}");
    let prefix = key.strip_suffix(MANIFEST).unwrap();
    let cached = root.path().join("authenticated-store");
    fs::create_dir(&cached)?;
    let fetch = |name: &str| -> io::Result<()> {
        let output = Command::new("aws.exe")
            .args([
                "--profile",
                &profile,
                "--region",
                &region,
                "--endpoint-url",
                &endpoint,
                "--no-cli-pager",
                "s3api",
                "get-object",
                "--bucket",
                &bucket,
                "--key",
                &format!("{prefix}{name}"),
            ])
            .arg(cached.join(name))
            .output()?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            let reason = [
                "AccessDenied",
                "NoSuchKey",
                "InvalidAccessKeyId",
                "SignatureDoesNotMatch",
            ]
            .into_iter()
            .find(|code| detail.contains(code))
            .unwrap_or("erreur CLI");
            return Err(io::Error::other(format!(
                "GET S3 authentifié {name} : {reason}"
            )));
        }
        Ok(())
    };
    fetch(MANIFEST)?;
    let manifest = parse_index(fs::File::open(cached.join(MANIFEST))?)?;
    manifest.validate()?;
    assert_eq!(manifest.blocks.len(), 6);
    for id in 0..manifest.blocks.len() {
        fetch(&format::object_name(id))?;
    }
    let restored = root.path().join("authenticated-restore");
    crate::restore_local(&cached, &restored)?;
    assert_eq!(fs::read(restored.join("nested/data"))?, bytes);
    assert_eq!(fs::read(restored.join("intro"))?, b"abc");
    assert!(restored.join("nested/empty").is_dir());
    assert_eq!(fs::metadata(restored.join("nested/zero"))?.len(), 0);
    eprintln!("Aller-retour S3 authentifié validé : 346 octets, 6 blocs.");
    let public = root.path().join("anonymous-restore");
    match restore_https(
        &format!("{}/{bucket}/{key}", endpoint.trim_end_matches('/')),
        &public,
    ) {
        Ok(()) => {
            assert_eq!(fs::read(public.join("nested/data"))?, bytes);
            assert_eq!(fs::read(public.join("intro"))?, b"abc");
            assert!(public.join("nested/empty").is_dir());
            eprintln!("Aller-retour HTTPS anonyme validé.");
        }
        Err(err)
            if err.to_string().contains("HTTP 403") || err.to_string().contains("HTTP 401") =>
        {
            assert!(!public.exists());
            eprintln!("L’accès HTTPS anonyme est refusé : {err}");
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

fn test_setting(setting: &str) -> io::Result<String> {
    let key = format!("NETWORKREPACKER_TEST_S3_{setting}");
    std::env::var(&key).map_err(|_| invalid(format!("Paramètre de test absent : {key}")))
}

#[test]
fn durable_upload_reuses_a_put_after_lost_confirmation() -> io::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = workspace()?;
    let (source, _) = source(root.path())?;
    let session = root.path().join("private-session");
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let server = thread::spawn(move || -> io::Result<(Vec<String>, Vec<String>)> {
        let mut objects = BTreeMap::new();
        let mut puts = Vec::new();
        let mut gets = Vec::new();
        while !shutdown.load(Ordering::Acquire) {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => return Err(error),
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&mut stream);
            let mut first = String::new();
            reader.read_line(&mut first)?;
            let mut request_line = first.split_whitespace();
            let method = request_line.next().unwrap();
            let path = request_line.next().unwrap().to_owned();
            let leaf = path.rsplit('/').next().unwrap().to_owned();
            let mut headers = BTreeMap::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line)?;
                if line.trim().is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
            assert!(headers["authorization"].starts_with("AWS4-HMAC-SHA256 "));
            assert!(!headers.contains_key("x-amz-acl"));
            let mut metadata = BTreeMap::new();
            let (status, bytes) = match method {
                "PUT" => {
                    let mut body = vec![0; headers["content-length"].parse().unwrap()];
                    reader.read_exact(&mut body)?;
                    assert_eq!(headers["x-amz-content-sha256"], crate::digest(&body));
                    let initial = !puts.contains(&leaf);
                    puts.push(leaf.clone());
                    for (name, value) in headers {
                        if name.starts_with("x-amz-meta-") {
                            metadata.insert(name, value);
                        }
                    }
                    if leaf == "block-000002.bin" && initial {
                        body[0] ^= 1;
                    }
                    if leaf == MANIFEST {
                        let parsed = parse_index(body.as_slice())?;
                        assert_eq!(objects.len(), parsed.blocks.len());
                        assert!(!String::from_utf8_lossy(&body).contains("private-session"));
                    }
                    objects.insert(path, (body, metadata.clone()));
                    // The object exists on S3, but the caller gets no success response.
                    if leaf == "block-000001.bin" && initial {
                        ("500 Internal Server Error", Vec::new())
                    } else {
                        ("200 OK", Vec::new())
                    }
                }
                "GET" => {
                    gets.push(leaf);
                    assert!(!headers.contains_key("range"));
                    match objects.get(&path) {
                        Some((bytes, stored)) => {
                            metadata.clone_from(stored);
                            ("200 OK", bytes.clone())
                        }
                        None => ("404 Not Found", Vec::new()),
                    }
                }
                _ => panic!("Méthode inattendue"),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                bytes.len()
            )?;
            for (name, value) in metadata {
                write!(stream, "{name}: {value}\r\n")?;
            }
            write!(stream, "\r\n")?;
            stream.write_all(&bytes)?;
        }
        Ok((puts, gets))
    });

    let outcome = (|| -> io::Result<()> {
        let make = || {
            S3Upload::connect(
                &endpoint,
                "fixture-bucket",
                "us-east-1",
                Credentials::new("fixture-access", "fixture-secret", None, None, "fixture"),
                true,
            )
        };
        let first = make()?.upload_resumable(&source, "test", 64, &session);
        let first_error = first.unwrap_err();
        assert!(
            first_error.to_string().contains("HTTP 500"),
            "{first_error}"
        );
        let key = make()?.upload_resumable(&source, "test", 64, &session)?;
        assert_eq!(
            make()?.upload_resumable(&source, "test", 64, &session)?,
            key
        );
        fs::write(source.join("intro"), b"modified source")?;
        let changed = make()?
            .upload_resumable(&source, "test", 64, &session)
            .unwrap_err();
        assert!(changed.to_string().contains("source modifié"), "{changed}");
        Ok(())
    })();
    stop.store(true, Ordering::Release);
    let (puts, gets) = server.join().expect("fixture")?;
    outcome?;
    assert_eq!(puts.last().map(String::as_str), Some(MANIFEST));
    assert_eq!(puts.len(), 8);
    assert_eq!(
        puts.iter()
            .filter(|name| *name == "block-000001.bin")
            .count(),
        1
    );
    assert_eq!(
        puts.iter()
            .filter(|name| *name == "block-000002.bin")
            .count(),
        2
    );
    assert_eq!(gets.len(), 14);
    Ok(())
}
