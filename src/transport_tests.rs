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
        // HEAD collision checks come on top and are not counted.
        let mut counted = 0;
        while counted < 7 + 7 + 7 + 3 + 1 + 1 + 2 {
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
            if method != "HEAD" {
                counted += 1;
            }
            let (status, body, extra) = match method {
                "HEAD" => {
                    assert!(headers["authorization"].starts_with("AWS4-HMAC-SHA256 "));
                    let status = if store.contains_key(path) {
                        "200 OK"
                    } else {
                        "404 Not Found"
                    };
                    (status, Vec::new(), "")
                }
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
    // Change the repeated byte value inside the zstd frame: it still decodes,
    // to different bytes, so the SHA-256 check is what rejects it.
    let corrupt = |objects: &Mutex<BTreeMap<String, Vec<u8>>>| {
        let mut store = objects.lock().unwrap();
        let block = store.get_mut(&last).unwrap();
        let at = block
            .iter()
            .rposition(|byte| *byte == 73 || *byte == 72)
            .unwrap();
        block[at] ^= 73 ^ 72;
    };
    corrupt(&objects);
    let rejected = root.path().join("rejected");
    let err = restore_url(&url, &rejected, true).unwrap_err();
    assert!(err.to_string().contains("SHA-256"), "{err}");
    for (path, code) in [("redirect", "302"), ("partial", "206")] {
        let err = restore_url(&format!("{endpoint}/{path}"), &rejected, true).unwrap_err();
        assert!(err.to_string().contains(code), "{err}");
    }
    assert!(!rejected.exists());
    corrupt(&objects);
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
    let key = upload.upload(&source, "repackstream-test", 64)?;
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
    let key = format!("REPACKSTREAM_TEST_S3_{setting}");
    std::env::var(&key).map_err(|_| invalid(format!("Paramètre de test absent : {key}")))
}

type FixtureObjects = BTreeMap<String, (Vec<u8>, BTreeMap<String, String>)>;

#[derive(Default)]
struct FixtureS3 {
    objects: FixtureObjects,
    requests: Vec<(String, String)>,
    fail_manifest: bool,
}

/// Minimal signed S3 fixture: PUT, HEAD and GET on an in-memory store.
fn serve_fixture(
    listener: TcpListener,
    state: Arc<Mutex<FixtureS3>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    while !stop.load(Ordering::Acquire) {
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
        let method = request_line.next().unwrap().to_owned();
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
        let mut state = state.lock().unwrap();
        state.requests.push((method.clone(), leaf.clone()));
        let (status, length, body, metadata) = match method.as_str() {
            "PUT" => {
                let mut body = vec![0; headers["content-length"].parse().unwrap()];
                reader.read_exact(&mut body)?;
                assert_eq!(headers["x-amz-content-sha256"], crate::digest(&body));
                if leaf == MANIFEST {
                    let parsed = parse_index(body.as_slice())?;
                    for (id, block) in parsed.blocks.iter().enumerate() {
                        let key = format!(
                            "{}{}",
                            path.strip_suffix(MANIFEST).unwrap(),
                            format::object_name(id)
                        );
                        assert_eq!(crate::digest(&state.objects[&key].0), block.sha256);
                    }
                }
                if leaf == MANIFEST && state.fail_manifest {
                    ("500 Internal Server Error", 0, Vec::new(), BTreeMap::new())
                } else {
                    let metadata = headers
                        .into_iter()
                        .filter(|(name, _)| name.starts_with("x-amz-meta-"))
                        .collect();
                    assert!(state.objects.insert(path, (body, metadata)).is_none());
                    ("200 OK", 0, Vec::new(), BTreeMap::new())
                }
            }
            "HEAD" | "GET" => match state.objects.get(&path) {
                Some((bytes, metadata)) => {
                    let body = if method == "GET" {
                        bytes.clone()
                    } else {
                        Vec::new()
                    };
                    ("200 OK", bytes.len(), body, metadata.clone())
                }
                None => ("404 Not Found", 0, Vec::new(), BTreeMap::new()),
            },
            _ => panic!("Méthode inattendue"),
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n"
        )?;
        for (name, value) in metadata {
            write!(stream, "{name}: {value}\r\n")?;
        }
        write!(stream, "\r\n")?;
        stream.write_all(&body)?;
    }
    Ok(())
}

#[test]
fn resumed_upload_skips_confirmed_blocks_and_heads_only_ambiguous_ones() -> io::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = workspace()?;
    let source = root.path().join("source");
    fs::create_dir_all(&source)?;
    // 228 bytes in 64-byte blocks: 0 and 1 in "a", 2 and 3 in "b".
    let first: Vec<u8> = (0..128_u8).collect();
    let second: Vec<u8> = (0..100_u8).map(|byte| byte.wrapping_mul(7)).collect();
    fs::write(source.join("a"), &first)?;
    fs::write(source.join("b"), &second)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let state = Arc::new(Mutex::new(FixtureS3 {
        fail_manifest: true,
        ..FixtureS3::default()
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let (state, stop) = (state.clone(), stop.clone());
        thread::spawn(move || serve_fixture(listener, state, stop))
    };
    let journal = source
        .join(EXPORT_STATE_DIRECTORY)
        .join(EXPORT_JOURNAL_FILE);
    let block = |index: usize| format!("/fixture-bucket/test/{}", format::object_name(index));

    let outcome = (|| -> io::Result<()> {
        let upload = || -> io::Result<(String, Option<String>)> {
            S3Upload::connect(
                &endpoint,
                "fixture-bucket",
                "us-east-1",
                Credentials::new("fixture-access", "fixture-secret", None, None, "fixture"),
                true,
            )?
            .upload_from_source_state(&source, "test", 64, |_, _| {}, |_, _, _, _| {})
        };
        // Run 1: every block is confirmed, then publishing the manifest fails.
        let error = upload().unwrap_err();
        assert!(error.to_string().contains("HTTP 500"), "{error}");
        let text = fs::read_to_string(&journal)?;
        assert_eq!(text.lines().count(), 8);
        assert!(!text.contains("fixture-secret") && !text.contains("fixture-access"));

        // Simulated crash: blocks 2 and 3 were sent but never confirmed, block 3
        // never reached S3, and the last journal line is torn.
        let kept: String = text
            .lines()
            .filter(|line| {
                !(line.contains("\"confirmed\"")
                    && (line.contains("\"index\":2") || line.contains("\"index\":3")))
            })
            .map(|line| format!("{line}\n"))
            .collect();
        fs::write(&journal, format!("{kept}{{\"state\":\"confir"))?;
        {
            let mut state = state.lock().unwrap();
            state.fail_manifest = false;
            state.objects.remove(&block(3));
        }

        // A different object under an ambiguous key is never overwritten.
        let original = {
            let mut state = state.lock().unwrap();
            let metadata = &mut state.objects.get_mut(&block(2)).unwrap().1;
            let sha = metadata["x-amz-meta-sha256"].clone();
            metadata.insert("x-amz-meta-sha256".into(), "0".repeat(64));
            sha
        };
        let error = upload().unwrap_err();
        assert!(error.to_string().contains("différent"), "{error}");
        {
            let mut state = state.lock().unwrap();
            assert!(state.requests.iter().all(|(method, _)| method != "GET"));
            state
                .objects
                .get_mut(&block(2))
                .unwrap()
                .1
                .insert("x-amz-meta-sha256".into(), original);
            state.requests.clear();
        }

        // Undetectable change (same size and date) in the confirmed range: accepted.
        let modified = fs::metadata(source.join("a"))?.modified()?;
        let file = fs::OpenOptions::new().write(true).open(source.join("a"))?;
        file.set_len(0)?;
        (&file).write_all(&[0xEE; 128])?;
        file.set_modified(modified)?;
        drop(file);

        crate::SOURCE_BYTES_READ.with(|read| read.set(0));
        let (key, warning) = upload()?;
        assert_eq!(key, "test/manifest.json");
        assert_eq!(warning, None);
        // Only block 3 (36 bytes) is read again.
        assert_eq!(crate::SOURCE_BYTES_READ.with(std::cell::Cell::get), 36);
        assert!(!journal.exists());
        assert!(
            !source
                .join(EXPORT_STATE_DIRECTORY)
                .join("export.json")
                .exists()
        );
        Ok(())
    })();
    stop.store(true, Ordering::Release);
    server.join().expect("fixture")?;
    outcome?;
    let state = state.lock().unwrap();
    let requests: Vec<_> = state
        .requests
        .iter()
        .map(|(method, leaf)| format!("{method} {leaf}"))
        .collect();
    assert_eq!(
        requests,
        [
            "HEAD manifest.json",
            "HEAD block-000004.bin",
            "HEAD block-000002.bin",
            "HEAD block-000003.bin",
            "HEAD block-000003.bin",
            "PUT block-000003.bin",
            "HEAD manifest.json",
            "PUT manifest.json",
        ]
    );
    // Confirmed blocks keep the original bytes and descriptors.
    assert_eq!(state.objects.len(), 5);
    Ok(())
}

#[test]
fn retry_timing_and_limits() {
    assert_eq!(
        (1..=11)
            .map(|n| retry_delay(n).as_secs())
            .collect::<Vec<_>>(),
        [1, 2, 4, 8, 15, 30, 30, 30, 30, 30, 60]
    );
    assert_eq!(retry_after("123"), Some(Duration::from_secs(123)));
    assert!(retry_after("Sun, 06 Nov 2095 08:49:37 GMT").is_some());
    assert_eq!(retry_after("invalid"), None);
    let error = |policy| {
        io::Error::other(BlockFailure {
            policy,
            error: io::Error::other("test"),
        })
    };
    let control = RestoreControl::interactive();
    assert!(
        schedule_retry(&control, 0, 4, error(RetryPolicy::Limited))
            .unwrap()
            .deadline
            .is_none()
    );
    assert!(
        schedule_retry(
            &control,
            0,
            11,
            error(RetryPolicy::Transient(Duration::ZERO))
        )
        .unwrap()
        .deadline
        .is_some()
    );
    assert!(
        schedule_retry(&control, 0, 1, io::Error::from(io::ErrorKind::StorageFull))
            .unwrap()
            .deadline
            .is_none()
    );
    assert!(
        schedule_retry(
            &control,
            0,
            1,
            io::Error::from(io::ErrorKind::PermissionDenied)
        )
        .is_err()
    );
}

#[test]
fn retries_failed_blocks_and_keeps_other_downloads_moving() -> io::Result<()> {
    let root = workspace()?;
    let (source, bytes) = source(root.path())?;
    let store = root.path().join("store");
    crate::pack_local(&source, &store, 64)?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/{MANIFEST}", listener.local_addr()?);
    let server = thread::spawn(move || -> io::Result<Vec<String>> {
        let mut requests = Vec::new();
        // One manifest, six blocks and three retries.
        for _ in 0..10 {
            let (mut socket, _) = listener.accept()?;
            let mut reader = BufReader::new(&mut socket);
            let mut first = String::new();
            reader.read_line(&mut first)?;
            let name = first
                .split_whitespace()
                .nth(1)
                .unwrap()
                .trim_start_matches('/')
                .to_owned();
            for header in reader.lines() {
                if header?.is_empty() {
                    break;
                }
            }
            let mut body = fs::read(store.join(&name))?;
            let mut length = body.len();
            let mut status = "200 OK";
            if !requests.contains(&name) {
                if name == format::object_name(0) {
                    // This block spans two files. Fail after sending part of the frame.
                    body.truncate(length / 2);
                } else if name == format::object_name(1) {
                    status = "500 Internal Server Error";
                    body.clear();
                    length = 0;
                } else if name == format::object_name(2) {
                    let pos = body.iter().rposition(|b| *b == 73).unwrap();
                    body[pos] ^= 1;
                }
            }
            requests.push(name);
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
            )?;
            socket.write_all(&body)?;
        }
        Ok(requests)
    });
    let dest = root.path().join("restored");
    let mut progress = Vec::new();
    let mut confirmed = Vec::new();
    let outcome = restore_http(
        client(true)?,
        secure_url(&url, true)?,
        &dest,
        &RestoreControl::default(),
        |n, _| confirmed.push(n),
        |n| progress.push(n),
        |_| {},
    )?;
    assert!(outcome.published);
    assert_eq!(confirmed, [0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(progress.last(), Some(&346));
    assert!(progress.iter().all(|n| *n <= 346));
    assert_eq!(fs::read(dest.join("intro"))?, b"abc");
    assert_eq!(fs::read(dest.join("nested/data"))?, bytes);
    let requests = server.join().unwrap()?;
    for id in 0..6 {
        let positions = requests
            .iter()
            .enumerate()
            .filter(|(_, name)| **name == format::object_name(id))
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert_eq!(positions.len(), if id < 3 { 2 } else { 1 });
        if id < 3 {
            assert!(positions[1] > 6);
        }
    }
    Ok(())
}

#[test]
fn retry_wait_supports_pause_resume_retry_now_and_cancel() -> io::Result<()> {
    let root = workspace()?;
    let (source, _) = source(root.path())?;
    let store = root.path().join("store");
    crate::pack_local(&source, &store, 1024)?;
    let manifest = fs::read(store.join(MANIFEST))?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/{MANIFEST}", listener.local_addr()?);
    let server = thread::spawn(move || -> io::Result<()> {
        for status in ["200 OK", "503 Service Unavailable", "403 Forbidden"] {
            let (mut socket, _) = listener.accept()?;
            for header in BufReader::new(&mut socket).lines() {
                if header?.is_empty() {
                    break;
                }
            }
            let body = if status == "200 OK" {
                manifest.as_slice()
            } else {
                &[]
            };
            write!(
                socket,
                "HTTP/1.1 {status}\r\nRetry-After: 120\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )?;
            socket.write_all(body)?;
        }
        Ok(())
    });
    let control = RestoreControl::interactive();
    let dest = root.path().join("restored");
    thread::scope(|scope| -> io::Result<()> {
        let worker = scope.spawn(|| {
            restore_http(
                client(true)?,
                secure_url(&url, true)?,
                &dest,
                &control,
                |_, _| {},
                |_| {},
                |_| {},
            )
        });
        let wait_for = |condition: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(5);
            while !condition() {
                if Instant::now() >= until {
                    control.cancel();
                    panic!("timed out waiting for restore state");
                }
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(&|| {
            control.retry_info().is_some_and(|r| {
                r.deadline
                    .is_some_and(|d| d > Instant::now() + Duration::from_secs(100))
            })
        });
        control.pause();
        wait_for(&|| control.state() == RestoreState::Paused);
        control.resume();
        control.retry_now();
        wait_for(&|| {
            control
                .retry_info()
                .is_some_and(|r| r.deadline.is_none() && r.reason.contains("403"))
        });
        control.cancel();
        assert!(!worker.join().unwrap()?.published);
        Ok(())
    })?;
    assert!(!dest.exists());
    server.join().unwrap()
}

#[test]
fn resume_skips_verified_blocks_after_a_gap() -> io::Result<()> {
    use crate::resume::{RestoreStep, restore_streaming};
    let root = workspace()?;
    let (source, bytes) = source(root.path())?;
    let store = root.path().join("store");
    let dest = root.path().join("restored");
    crate::pack_local(&source, &store, 64)?;
    let raw = fs::read(store.join(MANIFEST))?;
    let manifest = parse_index(raw.as_slice())?;
    let hash = crate::digest(&raw);
    let mut first = true;
    let interrupted = restore_streaming(
        &dest,
        &manifest,
        hash.clone(),
        |missing, _| {
            if !first {
                return Err(io::Error::other("stop"));
            }
            first = false;
            let id = missing.remove(1).unwrap();
            Ok(RestoreStep::Read(
                id,
                Box::new(io::Cursor::new(vec![73u8; 64])),
            ))
        },
        |_, _| {},
        |_| {},
        |_| {},
    );
    assert!(interrupted.is_err());
    let mut requested = Vec::new();
    crate::resume::restore(&dest, &manifest, hash, |id, _| {
        requested.push(id);
        fs::read(store.join(format::object_name(id)))
    })?;
    assert_eq!(requested, [0, 2, 3, 4, 5]);
    assert_eq!(fs::read(dest.join("nested/data"))?, bytes);
    Ok(())
}
