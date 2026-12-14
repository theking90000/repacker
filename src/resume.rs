use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
};

use crate::{
    Destination, Directory, DirectoryChain, LimitedWriter, MAX_INDEX_SIZE, Manifest,
    format::{Block, FileEntry},
    open_existing,
    windows::{self, invalid},
};
#[cfg(test)]
use crate::{MAX_WINDOW_LOG, decode_block};

pub(crate) const JOURNAL_RECORD: usize = 32;
const SESSION_VERSION: u32 = 1;

pub(crate) fn session_dir(path: &Path) -> io::Result<DirectoryChain> {
    let leaf = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Nom de session invalide"))?;
    windows::validate_name(leaf)?;
    let parent = DirectoryChain::open(
        path.parent()
            .ok_or_else(|| invalid("Parent de session absent"))?,
    )?;
    ensure_dir(&parent.path().join(leaf))?;
    DirectoryChain::open(path)
}

fn ensure_dir(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        outcome => outcome,
    }
}

pub(crate) fn open_writable(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(
            windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ
                | windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE,
        )
        .open(path)?;
    windows::check_type(&file, path, false)?;
    if file_info(&file)?.nNumberOfLinks != 1 {
        return Err(invalid("Fichier de session avec liens physiques"));
    }
    Ok(file)
}

pub(crate) fn lock_session(root: &Path) -> io::Result<File> {
    lock_file(&root.join("lock"))
}

fn lock_file(path: &Path) -> io::Result<File> {
    let lock = open_writable(path, true)?;
    lock.try_lock()
        .map_err(|_| io::Error::other("Session locale déjà ouverte ou verrou indisponible"))?;
    Ok(lock)
}

pub(crate) fn read_state<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let file = match open_existing(path, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_INDEX_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INDEX_SIZE {
        return Err(invalid("État local trop volumineux"));
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub(crate) fn write_state(path: &Path, state: &impl Serialize) -> io::Result<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
    serde_json::to_writer(LimitedWriter(tmp.as_file_mut(), MAX_INDEX_SIZE), state)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path)
        .map_err(|error| error.error)?
        .sync_all()?;
    Ok(())
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
struct JournalHeader {
    version: u32,
    manifest_sha256: String,
    destination: PathBuf,
}

pub(crate) fn directory_id(path: &Path) -> io::Result<[u32; 3]> {
    let file = open_existing(path, true)?;
    let info = file_info(&file)?;
    Ok([
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ])
}

fn file_info(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The file handle and output structure remain alive for the Win32 call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(test)]
pub(crate) fn restore(
    destination_path: &Path,
    manifest: &Manifest,
    manifest_sha256: String,
    load: impl FnMut(usize, &Block) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    restore_with_progress(destination_path, manifest, manifest_sha256, load, |_| {})
}

#[cfg(test)]
pub(crate) fn restore_with_progress(
    destination_path: &Path,
    manifest: &Manifest,
    manifest_sha256: String,
    mut load: impl FnMut(usize, &Block) -> io::Result<Vec<u8>>,
    mut report: impl FnMut(usize),
) -> io::Result<()> {
    let mut decoder = zstd::bulk::Decompressor::new()?;
    decoder.window_log_max(MAX_WINDOW_LOG)?;
    restore_streaming(
        destination_path,
        manifest,
        manifest_sha256,
        |missing, failure| {
            if let Some(error) = failure {
                return Err(error);
            }
            let Some(id) = missing.pop_front() else {
                return Ok(RestoreStep::Publish);
            };
            let block = &manifest.blocks[id];
            let decoded = decode_block(load(id, block)?, id, block, &mut decoder)?;
            Ok(RestoreStep::Read(id, Box::new(io::Cursor::new(decoded))))
        },
        |done, _| report(done),
        |_| {},
        |_| {},
    )
    .map(|_| ())
}

pub(crate) enum RestoreStep {
    Read(usize, Box<dyn Read>),
    Publish,
    Cancel,
}

pub struct RestoreOutcome {
    pub published: bool,
    pub cleanup_warning: Option<String>,
}

#[derive(Clone, Copy)]
pub enum RestorePreparation {
    Create {
        done: usize,
        total: usize,
    },
    CheckTree {
        done: usize,
        finished: bool,
    },
    CheckResume {
        done: usize,
        total: usize,
        finished: bool,
    },
}

pub(crate) fn restore_streaming(
    destination_path: &Path,
    manifest: &Manifest,
    manifest_sha256: String,
    mut step: impl FnMut(&mut VecDeque<usize>, Option<io::Error>) -> io::Result<RestoreStep>,
    mut report: impl FnMut(usize, usize),
    mut written: impl FnMut(u64),
    mut prepare: impl FnMut(RestorePreparation),
) -> io::Result<RestoreOutcome> {
    manifest.validate()?;
    let entries = manifest.directories.len() + manifest.files.len();
    prepare(RestorePreparation::Create {
        done: 0,
        total: entries,
    });
    let destination = Destination::resolve(destination_path)?;
    let parent = destination.parent.path().canonicalize()?;
    let final_path = parent.join(&destination.name);
    let identity = JournalHeader {
        version: SESSION_VERSION,
        manifest_sha256,
        destination: final_path.clone(),
    };
    let path_bytes: Vec<_> = final_path
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    let session_key = crate::digest(&path_bytes);
    // Keep this stable lock outside the journal until its directory is gone.
    let _destination_lock = lock_file(
        &destination
            .parent
            .path()
            .join(format!(".repackstream-lock-{session_key}")),
    )?;
    let journal_path = destination
        .parent
        .path()
        .join(format!(".repackstream-restore-{session_key}"));
    if !journal_path.try_exists()? {
        windows::absent(&final_path)?;
    }
    let journal_dir = session_dir(&journal_path)?;
    let lock = lock_session(journal_dir.path())?;
    let header = journal_dir.path().join("restore.json");
    match read_state::<JournalHeader>(&header)? {
        Some(saved) if saved != identity => {
            return Err(invalid("Le journal concerne un autre manifeste ou dossier"));
        }
        None => {
            windows::absent(&final_path)?;
            for entry in fs::read_dir(journal_dir.path())? {
                if entry?.file_name() != "lock" {
                    return Err(invalid("Journal préexistant sans identité"));
                }
            }
            write_state(&header, &identity)?;
        }
        _ => {}
    }
    let payload = journal_dir.path().join("payload");
    let payload_identity = journal_dir.path().join("payload-id.json");
    let saved_id = read_state::<[u32; 3]>(&payload_identity)?;
    let mut progress = open_writable(&journal_dir.path().join("blocks"), true)?;
    match windows::absent(&final_path) {
        Ok(()) => {}
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && windows::absent(&payload).is_ok() =>
        {
            if saved_id.is_some_and(|id| directory_id(&final_path).is_ok_and(|found| found == id))
                && progress.metadata()?.len()
                    == manifest.blocks.len() as u64 * JOURNAL_RECORD as u64
            {
                written(
                    manifest
                        .blocks
                        .last()
                        .map_or(0, |block| block.offset + block.length),
                );
                report(manifest.blocks.len(), manifest.blocks.len());
                drop(progress);
                return Ok(published_outcome(clean_published_journal(
                    journal_dir,
                    lock,
                    &identity,
                    &final_path,
                    saved_id.expect("matched payload identity"),
                )));
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    }
    if saved_id.is_none() {
        fs::create_dir(&payload)?;
    }
    let work = Directory::open(payload.clone())?;
    let id = directory_id(work.path())?;
    match saved_id {
        Some(saved) if saved != id => return Err(invalid("Le dossier partiel a été remplacé")),
        None if fs::read_dir(work.path())?.next().is_some() => {
            return Err(invalid("Dossier partiel déjà occupé"));
        }
        None => write_state(&payload_identity, &id)?,
        _ => {}
    }

    prepare_tree(work.path(), manifest, saved_id.is_none(), |done| {
        prepare(RestorePreparation::Create {
            done,
            total: entries,
        });
    })?;
    prepare(RestorePreparation::CheckTree {
        done: 0,
        finished: false,
    });
    check_tree_with_progress(work.path(), manifest, |done| {
        prepare(RestorePreparation::CheckTree {
            done,
            finished: false,
        });
    })?;
    prepare(RestorePreparation::CheckTree {
        done: entries,
        finished: true,
    });
    let recorded = (progress.metadata()?.len() / JOURNAL_RECORD as u64)
        .min(manifest.blocks.len() as u64) as usize;
    let mut missing = VecDeque::new();
    let mut confirmed_bytes = 0;
    let mut cursor = 0;
    let mut expected = [0u8; JOURNAL_RECORD];
    if recorded != 0 {
        prepare(RestorePreparation::CheckResume {
            done: 0,
            total: recorded,
            finished: false,
        });
    }
    for (id, block) in manifest.blocks.iter().take(recorded).enumerate() {
        progress.read_exact(&mut expected)?;
        // A delayed block may leave a zero-filled slot before a valid record.
        if expected == [0; JOURNAL_RECORD]
            || read_back(work.path(), &manifest.files, block, &mut cursor)? != expected
        {
            missing.push_back(id);
        } else {
            confirmed_bytes += block.length;
        }
        prepare(RestorePreparation::CheckResume {
            done: id + 1,
            total: recorded,
            finished: false,
        });
    }
    if recorded != 0 {
        prepare(RestorePreparation::CheckResume {
            done: recorded,
            total: recorded,
            finished: true,
        });
    }
    missing.extend(recorded..manifest.blocks.len());
    let mut done = manifest.blocks.len() - missing.len();
    written(confirmed_bytes);
    report(done, manifest.blocks.len());
    progress.set_len(recorded as u64 * JOURNAL_RECORD as u64)?;
    progress.sync_all()?;

    let mut buffer = [0; 64 * 1024];
    let mut failure = None;
    let publish = loop {
        let (id, mut decoded) = match step(&mut missing, failure.take())? {
            RestoreStep::Read(id, reader) => (id, reader),
            RestoreStep::Cancel => break false,
            RestoreStep::Publish if done == manifest.blocks.len() => break true,
            RestoreStep::Publish => return Err(invalid("Publication prématurée")),
        };
        let block = &manifest.blocks[id];
        // Each attempt starts at the same file offsets, even across file boundaries.
        let mut cursor = manifest
            .files
            .partition_point(|file| file.offset + file.length <= block.offset);
        let attempt = (|| -> io::Result<()> {
            let mut hash = Sha256::new();
            let mut logical_offset = block.offset;
            visit_ranges(
                &manifest.files,
                block,
                &mut cursor,
                |file, file_offset, _, mut length| {
                    let path = work.path().join(&file.path);
                    let _parents = DirectoryChain::open(
                        path.parent().ok_or_else(|| invalid("Parent absent"))?,
                    )?;
                    let mut output = open_writable(&path, false)?;
                    output.seek(SeekFrom::Start(file_offset))?;
                    while length > 0 {
                        let size = length.min(buffer.len());
                        let bytes = &mut buffer[..size];
                        decoded.read_exact(bytes)?;
                        output.write_all(bytes)?;
                        hash.update(bytes);
                        logical_offset += size as u64;
                        written(confirmed_bytes + (logical_offset - block.offset));
                        length -= size;
                    }
                    output.sync_all()
                },
            )?;
            if decoded.read(&mut [0])? != 0 || logical_offset != block.offset + block.length {
                return Err(invalid(format!(
                    "Longueur décodée invalide pour le bloc {id}"
                )));
            }
            progress.seek(SeekFrom::Start(id as u64 * JOURNAL_RECORD as u64))?;
            progress.write_all(&hash.finalize())?;
            progress.sync_all()
        })();
        if let Err(error) = attempt {
            written(confirmed_bytes);
            failure = Some(error);
            continue;
        }
        confirmed_bytes += block.length;
        done += 1;
        report(done, manifest.blocks.len());
    };
    drop(work);
    drop(progress);
    if publish {
        windows::publish(&payload, &parent, &destination.name)?;
        Ok(published_outcome(clean_published_journal(
            journal_dir,
            lock,
            &identity,
            &final_path,
            id,
        )))
    } else {
        windows::absent(&final_path)?;
        if read_state::<JournalHeader>(&header)?.as_ref() != Some(&identity)
            || read_state::<[u32; 3]>(&payload_identity)? != Some(id)
            || directory_id(&payload)? != id
        {
            return Err(invalid(
                "Propriété de la restauration non confirmée. Aucune suppression.",
            ));
        }
        remove_restore_data(journal_dir.path(), &payload, manifest)?;
        remove_restore_journal(journal_dir, lock)?;
        Ok(RestoreOutcome {
            published: false,
            cleanup_warning: None,
        })
    }
}

fn published_outcome(cleanup: io::Result<()>) -> RestoreOutcome {
    RestoreOutcome {
        published: true,
        cleanup_warning: cleanup.err().map(|error| error.to_string()),
    }
}

fn clean_published_journal(
    journal: DirectoryChain,
    lock: File,
    identity: &JournalHeader,
    final_path: &Path,
    id: [u32; 3],
) -> io::Result<()> {
    let final_dir = Directory::open(final_path.to_owned())?;
    windows::absent(&journal.path().join("payload"))?;
    if directory_id(final_dir.path())? != id
        || read_state::<[u32; 3]>(&journal.path().join("payload-id.json"))? != Some(id)
        || read_state::<JournalHeader>(&journal.path().join("restore.json"))?.as_ref()
            != Some(identity)
    {
        return Err(invalid(
            "Propriété du journal non confirmée. Aucune suppression.",
        ));
    }
    validate_journal_files(journal.path(), false)?;
    remove_restore_journal(journal, lock)
}

const RESTORE_STATE_FILES: [&str; 3] = ["blocks", "restore.json", "payload-id.json"];

fn validate_journal_files(journal: &Path, has_payload: bool) -> io::Result<()> {
    for entry in fs::read_dir(journal)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_str().is_some_and(|name| {
            RESTORE_STATE_FILES.contains(&name)
                || name == "lock"
                || (has_payload && name == "payload")
        }) {
            return Err(invalid(
                "Fichier inconnu dans le journal. Aucune suppression.",
            ));
        }
    }
    for name in RESTORE_STATE_FILES {
        open_writable(&journal.join(name), false)?;
    }
    Ok(())
}

fn remove_restore_data(journal: &Path, payload: &Path, manifest: &Manifest) -> io::Result<()> {
    check_tree(payload, manifest)?;
    validate_journal_files(journal, true)?;
    for file in &manifest.files {
        let path = payload.join(&file.path);
        let _parents =
            DirectoryChain::open(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
        open_writable(&path, false)?;
    }
    for file in &manifest.files {
        let path = payload.join(&file.path);
        let _parents =
            DirectoryChain::open(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
        fs::remove_file(path)?;
    }
    let mut directories = manifest.directories.iter().collect::<Vec<_>>();
    directories.sort_unstable_by_key(|path| std::cmp::Reverse(path.len()));
    for directory in directories {
        let path = payload.join(directory);
        let _parents =
            DirectoryChain::open(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
        fs::remove_dir(path)?;
    }
    fs::remove_dir(payload)
}

fn remove_restore_journal(journal: DirectoryChain, lock: File) -> io::Result<()> {
    for name in RESTORE_STATE_FILES {
        fs::remove_file(journal.path().join(name))?;
    }
    let path = journal.path().to_owned();
    drop(lock);
    // An older binary can still use the inner lock. If it opens it before
    // deletion, Windows denies the delete. A nonrecursive rmdir also fails
    // if anything was added after the lock file was removed.
    fs::remove_file(path.join("lock"))?;
    drop(journal);
    fs::remove_dir(path)
}

fn prepare_tree(
    root: &Path,
    manifest: &Manifest,
    fresh: bool,
    mut progress: impl FnMut(usize),
) -> io::Result<()> {
    let mut done = 0;
    let mut directories = manifest.directories.iter().collect::<Vec<_>>();
    directories.sort_unstable();
    for name in directories {
        let path = root.join(name);
        let _parents =
            DirectoryChain::open(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
        ensure_dir(&path)?;
        Directory::open(path)?;
        done += 1;
        progress(done);
    }
    for entry in &manifest.files {
        let path = root.join(&entry.path);
        let _parents =
            DirectoryChain::open(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
        let output = open_writable(&path, true)?;
        if output.metadata()?.len() != entry.length {
            output.set_len(entry.length)?;
            // Fresh nonempty files are flushed as their data is written, before
            // the corresponding block can enter the journal.
            if !fresh || entry.length == 0 {
                output.sync_all()?;
            }
        } else if entry.length == 0 {
            output.sync_all()?;
        }
        done += 1;
        progress(done);
    }
    Ok(())
}

fn read_back(
    root: &Path,
    files: &[FileEntry],
    block: &Block,
    cursor: &mut usize,
) -> io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    visit_ranges(files, block, cursor, |file, offset, _, length| {
        let path = root.join(&file.path);
        let _parents =
            DirectoryChain::open(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
        let mut input = open_existing(&path, false)?;
        input.seek(SeekFrom::Start(offset))?;
        let mut rest = length;
        while rest != 0 {
            let length = rest.min(buffer.len());
            input.read_exact(&mut buffer[..length])?;
            digest.update(&buffer[..length]);
            rest -= length;
        }
        Ok(())
    })?;
    Ok(digest.finalize().into())
}

fn visit_ranges(
    files: &[FileEntry],
    block: &Block,
    cursor: &mut usize,
    mut visit: impl FnMut(&FileEntry, u64, usize, usize) -> io::Result<()>,
) -> io::Result<()> {
    let block_end = block.offset + block.length;
    while let Some(file) = files.get(*cursor) {
        let file_end = file.offset + file.length;
        if file.offset >= block_end {
            break;
        }
        let start = file.offset.max(block.offset);
        let end = file_end.min(block_end);
        if start < end {
            visit(
                file,
                start - file.offset,
                (start - block.offset) as usize,
                (end - start) as usize,
            )?;
        }
        if file_end > block_end {
            break;
        }
        *cursor += 1;
    }
    Ok(())
}

fn check_tree(root: &Path, manifest: &Manifest) -> io::Result<()> {
    check_tree_with_progress(root, manifest, |_| {})
}

fn check_tree_with_progress(
    root: &Path,
    manifest: &Manifest,
    mut progress: impl FnMut(usize),
) -> io::Result<()> {
    let inventory = crate::Inventory::scan_with_entries(root, |entries, _, _| {
        progress(entries);
        Ok(())
    })?;
    let mut directories = manifest
        .directories
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    directories.sort_unstable();
    let mut files = manifest
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.length))
        .collect::<Vec<_>>();
    files.sort_unstable();
    if inventory
        .directories
        .iter()
        .map(String::as_str)
        .ne(directories)
        || inventory
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.length))
            .ne(files)
    {
        return Err(invalid(
            "Arborescence partielle incompatible avec le manifeste",
        ));
    }
    Ok(())
}

pub(crate) fn session_dir_outside(path: &Path, source: &Path) -> io::Result<DirectoryChain> {
    let parent = DirectoryChain::open(
        path.parent()
            .ok_or_else(|| invalid("Parent de session absent"))?,
    )?;
    crate::reject_inside(source, parent.path())?;
    let session = session_dir(path)?;
    crate::reject_inside(source, session.path())?;
    Ok(session)
}
