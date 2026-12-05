use super::*;

fn fixture() -> io::Result<tempfile::TempDir> {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&target)?;
    tempfile::tempdir_in(target)
}

#[test]
fn round_trip_crosses_files_and_rejects_a_late_corruption() -> io::Result<()> {
    let root = fixture()?;
    let source = root.path().join("source");
    let store = root.path().join("blocks");
    let restored = root.path().join("restored");
    fs::create_dir_all(source.join("deep/nested/empty-dir"))?;

    let mut state = 0x6af2248d_u32;
    let mixed: Vec<_> = (0..151)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    let entries = [
        ("a.txt", b"abc".to_vec()),
        ("deep/nested/b.bin", vec![17; 200]),
        ("deep/nested/c.bin", mixed),
        ("deep/nested/zero.txt", Vec::new()),
        ("z.txt", b"fin".to_vec()),
    ];
    for (path, bytes) in &entries {
        fs::write(source.join(path), bytes)?;
    }

    pack_local(&source, &store, 64)?;
    let manifest: Manifest = serde_json::from_slice(&fs::read(store.join(MANIFEST))?)?;
    assert_eq!(manifest.files[1].offset, 3);
    assert_eq!(manifest.files[2].offset, 203);
    assert_eq!(
        manifest.blocks.iter().map(|b| b.length).collect::<Vec<_>>(),
        [64, 64, 64, 64, 64, 37]
    );
    assert!(manifest.blocks.iter().any(|b| b.codec == Codec::Raw));
    assert!(manifest.blocks.iter().any(|b| b.codec == Codec::Zstd));
    restore_local(&store, &restored)?;
    assert!(restored.join("deep/nested/empty-dir").is_dir());
    for (path, expected) in &entries {
        assert_eq!(fs::read(restored.join(path))?, *expected, "{path}");
    }
    assert_eq!(
        restore_local(&store, &restored).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        pack_local(&source, &store, 64).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let occupied = root.path().join("occupied");
    fs::write(&occupied, b"intact")?;
    assert_eq!(
        restore_local(&store, &occupied).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(occupied)?, b"intact");

    let corrupt = store.join(format::object_name(manifest.blocks.len() - 1));
    let mut bytes = fs::read(&corrupt)?;
    bytes[0] ^= 1;
    fs::write(corrupt, bytes)?;
    let rejected = root.path().join("rejected");
    let before = fs::read_dir(root.path())?.count();
    let error = restore_local(&store, &rejected).unwrap_err();
    assert!(error.to_string().contains("SHA-256"));
    assert!(!rejected.exists());
    assert_eq!(fs::read_dir(root.path())?.count(), before);
    eprintln!(
        "357 octets, 6 blocs, {} octets stockés (hors manifeste)",
        manifest.blocks.iter().map(|b| b.stored_length).sum::<u64>()
    );
    Ok(())
}

#[test]
fn invalid_manifest_is_rejected_before_staging() -> io::Result<()> {
    let root = fixture()?;
    let source = root.path().join("source");
    let store = root.path().join("blocks");
    fs::create_dir(&source)?;
    fs::write(source.join("alpha"), b"alpha")?;
    fs::write(source.join("beta"), b"beta")?;
    pack_local(&source, &store, DEFAULT_BLOCK_SIZE)?;
    let index = store.join(MANIFEST);
    let valid = fs::read(&index)?;
    let rejected = root.path().join("rejected");

    for (field, reason) in [
        ("escape", "invalide"),
        ("reserved", "invalide"),
        ("case", "Collision"),
        ("gap", "Plage"),
        ("limit", "hors limites"),
    ] {
        let mut manifest: Manifest = serde_json::from_slice(&valid)?;
        match field {
            "escape" => manifest.files[0].path = "../escape".into(),
            "reserved" => manifest.files[0].path = "LPT¹.txt".into(),
            "case" => manifest.files[1].path = "ALPHA".into(),
            "gap" => manifest.files[1].offset += 1,
            "limit" => manifest.block_size = format::MAX_BLOCK_SIZE + 1,
            _ => unreachable!(),
        }
        fs::write(&index, serde_json::to_vec(&manifest)?)?;
        let before = fs::read_dir(root.path())?.count();
        let error = restore_local(&store, &rejected).unwrap_err();
        assert!(error.to_string().contains(reason), "{field}: {error}");
        assert!(!rejected.exists());
        assert_eq!(fs::read_dir(root.path())?.count(), before);
    }
    Ok(())
}

#[test]
fn junctions_are_refused_in_the_source_and_destination_ancestry() -> io::Result<()> {
    let root = fixture()?;
    let source = root.path().join("source");
    let store = root.path().join("blocks");
    fs::create_dir(&source)?;
    fs::create_dir(root.path().join("ordinary"))?;
    let output = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J", "source\\redirect", "ordinary"])
        .current_dir(root.path())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let error = pack_local(&source, &store, DEFAULT_BLOCK_SIZE).unwrap_err();
    assert!(error.to_string().contains("point de réanalyse"), "{error}");
    assert!(!store.exists());

    fs::create_dir(root.path().join("clean"))?;
    pack_local(&root.path().join("clean"), &store, DEFAULT_BLOCK_SIZE)?;
    let error = restore_local(&store, &source.join("redirect/rejected")).unwrap_err();
    assert!(error.to_string().contains("point de réanalyse"), "{error}");
    assert!(!root.path().join("ordinary/rejected").exists());
    Ok(())
}

#[test]
fn publication_preserves_a_destination_created_after_preflight() -> io::Result<()> {
    let root = fixture()?;
    let path = root.path().join("destination");
    let destination = Destination::check(&path)?;
    let staging = destination.stage()?;
    fs::write(staging.path().join("new"), b"new")?;
    fs::create_dir(&path)?;
    fs::write(path.join("existing"), b"intact")?;
    assert!(destination.publish(staging).is_err());
    assert_eq!(fs::read(path.join("existing"))?, b"intact");
    assert!(!path.join("new").exists());
    Ok(())
}

#[test]
fn durable_restore_rechecks_partial_data_and_recognizes_publication() -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    let root = fixture()?;
    let source = root.path().join("source");
    let store = root.path().join("store");
    let destination = root.path().join("destination");
    fs::create_dir_all(source.join("nested/empty"))?;
    fs::write(source.join("head"), b"abc")?;
    fs::write(source.join("nested/data"), vec![8; 200])?;
    fs::write(source.join("zero"), [])?;
    pack_local(&source, &store, 64)?;
    let raw = fs::read(store.join(MANIFEST))?;
    let manifest = parse_index(raw.as_slice())?;
    let hash = digest(&raw);
    let read = |id| fs::read(store.join(format::object_name(id)));

    let mut requested = Vec::new();
    let failed = resume::restore(&destination, &manifest, hash.clone(), |id, _| {
        requested.push(id);
        if id == 2 {
            return Err(io::Error::other("Interruption de test"));
        }
        read(id)
    });
    assert!(failed.is_err());
    assert_eq!(requested, [0, 1, 2]);
    assert!(!destination.exists());

    let journal = fs::read_dir(root.path())?
        .filter_map(Result::ok)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".repackstream-restore-")
        })
        .expect("journal")
        .path();
    assert_eq!(fs::metadata(journal.join("blocks"))?.len(), 64);
    // Simulate a torn append and a same-size modification in the second block.
    fs::OpenOptions::new()
        .append(true)
        .open(journal.join("blocks"))?
        .write_all(&[13, 14])?;
    let mut altered = fs::OpenOptions::new()
        .write(true)
        .open(journal.join("payload/nested/data"))?;
    altered.seek(SeekFrom::Start(80))?;
    altered.write_all(&[11])?;
    drop(altered);

    assert!(
        resume::restore(
            &destination,
            &manifest,
            digest(b"another manifest"),
            |_, _| { panic!("A different manifest must not use the journal") }
        )
        .is_err()
    );

    let header = fs::read(journal.join("restore.json"))?;
    requested.clear();
    resume::restore(&destination, &manifest, hash.clone(), |id, _| {
        requested.push(id);
        read(id)
    })?;
    assert_eq!(requested, [1, 2, 3]);
    assert_eq!(fs::read(destination.join("head"))?, b"abc");
    assert_eq!(fs::read(destination.join("nested/data"))?, vec![8; 200]);
    assert_eq!(fs::metadata(destination.join("zero"))?.len(), 0);
    assert!(destination.join("nested/empty").is_dir());
    // A successful restore removes its journal: the published folder is never reused.
    assert!(!journal.exists());
    let again = resume::restore(&destination, &manifest, hash.clone(), |_, _| {
        panic!("Déjà finalisé")
    });
    assert_eq!(again.unwrap_err().kind(), io::ErrorKind::AlreadyExists);

    // Interruption between publication and journal cleanup: the next run
    // recognizes the published folder and only removes the journal.
    fs::create_dir(&journal)?;
    fs::write(journal.join("restore.json"), header)?;
    fs::write(
        journal.join("blocks"),
        vec![0; manifest.blocks.len() * resume::JOURNAL_RECORD],
    )?;
    resume::write_state(
        &journal.join("payload-id.json"),
        &resume::directory_id(&destination)?,
    )?;
    resume::restore(&destination, &manifest, hash, |_, _| {
        panic!("Déjà finalisé")
    })?;
    assert!(!journal.exists());
    assert_eq!(fs::read(destination.join("head"))?, b"abc");
    Ok(())
}
