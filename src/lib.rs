#![cfg(windows)]

mod format;
mod resume;
pub mod transport;
mod windows;

use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::ffi::OsStrExt,
    path::Path,
    thread,
    time::SystemTime,
};

pub use format::DEFAULT_BLOCK_SIZE;
use format::{Block, Codec, FileEntry, MAX_ENTRIES, MAX_INDEX_SIZE, Manifest, VERSION};
use sha2::{Digest, Sha256};
use windows::{Directory, DirectoryChain, invalid, new_file, open_existing};

const MANIFEST: &str = "manifest.json";
const ZSTD_LEVEL: i32 = 3;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct SourceFile {
    path: String,
    length: u64,
    modified: SystemTime,
}

impl SourceFile {
    fn check(&self, file: &File) -> io::Result<()> {
        let metadata = file.metadata()?;
        if metadata.len() != self.length || metadata.modified()? != self.modified {
            return Err(invalid(format!("Source modifiée : {:?}", self.path)));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct Inventory {
    directories: Vec<String>,
    files: Vec<SourceFile>,
    path_bytes: usize,
}

impl Inventory {
    fn scan(root: &Path) -> io::Result<Self> {
        Self::scan_with_progress(root, |_, _| {})
    }

    fn scan_with_progress(root: &Path, report: impl FnMut(usize, u64)) -> io::Result<Self> {
        Self::scan_with_progress_excluding(root, None, report)
    }

    fn scan_with_progress_excluding(
        root: &Path,
        excluded_root_entry: Option<&str>,
        mut report: impl FnMut(usize, u64),
    ) -> io::Result<Self> {
        let mut bytes = 0_u64;
        let mut last = std::time::Instant::now();
        let inventory = Self::scan_entries(root, excluded_root_entry, |_, files, length| {
            let Some(length) = length else { return Ok(()) };
            bytes = bytes
                .checked_add(length)
                .ok_or_else(|| invalid("Flux trop long"))?;
            if last.elapsed() >= std::time::Duration::from_millis(250) {
                report(files, bytes);
                last = std::time::Instant::now();
            }
            Ok(())
        })?;
        report(inventory.files.len(), bytes);
        Ok(inventory)
    }

    fn scan_with_entries(
        root: &Path,
        found: impl FnMut(usize, usize, Option<u64>) -> io::Result<()>,
    ) -> io::Result<Self> {
        Self::scan_entries(root, None, found)
    }

    fn scan_entries(
        root: &Path,
        excluded_root_entry: Option<&str>,
        mut found: impl FnMut(usize, usize, Option<u64>) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut inventory = Self::default();
        inventory.visit(root, "", excluded_root_entry, &mut found)?;
        inventory.directories.sort_unstable();
        inventory.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(inventory)
    }

    fn visit(
        &mut self,
        root: &Path,
        relative: &str,
        excluded_root_entry: Option<&str>,
        found: &mut impl FnMut(usize, usize, Option<u64>) -> io::Result<()>,
    ) -> io::Result<()> {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| invalid("Nom source non Unicode"))?;
            if relative.is_empty() && excluded_root_entry == Some(name.as_str()) {
                continue;
            }
            windows::validate_name(&name)?;
            let path = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            windows::validate_relative(&path)?;
            self.path_bytes += path.len();
            if self.files.len() + self.directories.len() >= MAX_ENTRIES
                || self.path_bytes > 16 * 1024 * 1024
            {
                return Err(invalid("Inventaire source trop volumineux"));
            }
            if entry.file_type()?.is_dir() {
                let dir = Directory::open(entry.path())?;
                self.visit(dir.path(), &path, None, found)?;
                self.directories.push(path);
                found(
                    self.files.len() + self.directories.len(),
                    self.files.len(),
                    None,
                )?;
            } else {
                let file = open_existing(&entry.path(), false)?;
                let metadata = file.metadata()?;
                self.files.push(SourceFile {
                    path,
                    length: metadata.len(),
                    modified: metadata.modified()?,
                });
                found(
                    self.files.len() + self.directories.len(),
                    self.files.len(),
                    Some(metadata.len()),
                )?;
            }
        }
        Ok(())
    }

    fn matches(&self, current: &Self) -> io::Result<()> {
        if self == current {
            return Ok(());
        }
        for (before, after) in self.files.iter().zip(&current.files) {
            if before != after {
                return Err(invalid(format!(
                    "Inventaire source modifié : {:?}, {:?}",
                    before.path, after.path
                )));
            }
        }
        for (before, after) in self.directories.iter().zip(&current.directories) {
            if before != after {
                return Err(invalid(format!(
                    "Inventaire source modifié : {before:?}, {after:?}"
                )));
            }
        }
        let changed = self
            .files
            .get(current.files.len())
            .or_else(|| current.files.get(self.files.len()))
            .map(|entry| entry.path.as_str())
            .or_else(|| {
                self.directories
                    .get(current.directories.len())
                    .map(String::as_str)
            })
            .or_else(|| {
                current
                    .directories
                    .get(self.directories.len())
                    .map(String::as_str)
            });
        Err(invalid(format!(
            "Inventaire source modifié : {}",
            changed.unwrap_or("source")
        )))
    }
}

struct Destination {
    parent: DirectoryChain,
    name: String,
}

impl Destination {
    fn check(path: &Path) -> io::Result<Self> {
        let destination = Self::resolve(path)?;
        windows::absent(&destination.parent.path().join(&destination.name))?;
        Ok(destination)
    }

    fn resolve(path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("Nom de destination absent"))?;
        windows::validate_name(name)?;
        let parent = DirectoryChain::open(path.parent().ok_or_else(|| invalid("Parent absent"))?)?;
        Ok(Self {
            parent,
            name: name.to_owned(),
        })
    }

    fn stage(&self) -> io::Result<tempfile::TempDir> {
        tempfile::Builder::new()
            .prefix(".networkrepacker-")
            .tempdir_in(self.parent.path())
    }

    fn publish(&self, staging: tempfile::TempDir) -> io::Result<()> {
        let parent = self.parent.path().canonicalize()?;
        windows::publish(staging.path(), &parent, &self.name)?;
        let _ = staging.keep();
        Ok(())
    }
}

fn reject_inside(source: &Path, destination_parent: &Path) -> io::Result<()> {
    let source = source.canonicalize()?;
    let source: Vec<u16> = source.as_os_str().encode_wide().collect();
    for parent in destination_parent.canonicalize()?.ancestors() {
        let parent: Vec<u16> = parent.as_os_str().encode_wide().collect();
        if windows::ordinal_case_insensitive(&source, &parent).is_eq() {
            return Err(invalid(
                "La destination ne peut pas se trouver dans la source ou le dépôt",
            ));
        }
    }
    Ok(())
}

/// Packs a Windows directory into a new local validation store.
pub fn pack_local(source: &Path, store: &Path, block_size: u64) -> io::Result<()> {
    let source_dir = DirectoryChain::open(source)?;
    let store = Destination::check(store)?;
    reject_inside(source_dir.path(), store.parent.path())?;
    let staging = store.stage()?;
    let staging_root = Directory::open(staging.path().to_owned())?;
    let inventory = Inventory::scan(source_dir.path())?;
    let manifest = encode_inventory(
        &source_dir,
        inventory,
        block_size,
        &BTreeMap::new(),
        || Inventory::scan(source_dir.path()),
        |_| {},
        |id, _, bytes| {
            new_file(&staging_root.path().join(format::object_name(id)))?.write_all(&bytes)
        },
    )?;
    let out = new_file(&staging_root.path().join(MANIFEST))?;
    serde_json::to_writer(LimitedWriter(out, MAX_INDEX_SIZE), &manifest)?;
    drop(staging_root);
    store.publish(staging)
}

/// Encodes the logical stream block by block. Blocks listed in `known` keep their
/// descriptor and are neither read from the source nor passed to `emit`.
fn encode_inventory(
    source: &DirectoryChain,
    inventory: Inventory,
    block_size: u64,
    known: &BTreeMap<usize, Block>,
    rescan: impl FnOnce() -> io::Result<Inventory>,
    indexed: impl FnOnce(usize),
    mut emit: impl FnMut(usize, &Block, Vec<u8>) -> io::Result<()>,
) -> io::Result<Manifest> {
    let block_size = format::block_size(block_size)?;
    let mut total = 0_u64;
    let mut files = Vec::with_capacity(inventory.files.len());
    for file in &inventory.files {
        files.push(FileEntry {
            path: file.path.clone(),
            offset: total,
            length: file.length,
        });
        total = total
            .checked_add(file.length)
            .ok_or_else(|| invalid("Flux trop long"))?;
    }
    let count = format::block_count(total, block_size)?;
    if known.keys().next_back().is_some_and(|&last| last >= count) {
        return Err(invalid("Journal de blocs incompatible avec la source"));
    }
    let mut manifest = Manifest {
        version: VERSION,
        export_id: None,
        block_size,
        directories: inventory.directories.clone(),
        files,
        blocks: Vec::with_capacity(count),
    };
    manifest.validate_paths()?;
    indexed(count);
    let workers = thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .clamp(1, 4);
    thread::scope(|scope| -> io::Result<()> {
        let mut reader = SourceReader::new(source, &inventory.files);
        let mut pending = VecDeque::with_capacity(workers + 1);
        let mut encoded_any = false;
        for id in 0..count {
            let offset = id as u64 * block_size;
            let length = (total - offset).min(block_size);
            if let Some(block) = known.get(&id) {
                block.check(id, offset, length)?;
                pending.push_back(Pending::Known(block.clone()));
            } else {
                let mut buffer = vec![0; length as usize];
                reader.read_at(offset, &mut buffer)?;
                pending.push_back(Pending::Encoding(
                    scope.spawn(move || encode_block(id, block_size, buffer)),
                ));
            }
            while let Some(front) = pending.front() {
                // Known blocks cost nothing; the first new block is emitted early.
                if !matches!(front, Pending::Known(_)) && encoded_any && pending.len() < workers {
                    break;
                }
                encoded_any |=
                    emit_pending(&mut manifest, pending.pop_front().unwrap(), &mut emit)?;
            }
        }
        reader.finish()?;
        while let Some(item) = pending.pop_front() {
            emit_pending(&mut manifest, item, &mut emit)?;
        }
        Ok(())
    })?;
    inventory.matches(&rescan()?)?;
    manifest.validate()?;
    Ok(manifest)
}

enum Pending<'scope> {
    Known(Block),
    Encoding(thread::ScopedJoinHandle<'scope, io::Result<(Block, Vec<u8>)>>),
}

#[cfg(test)]
thread_local! {
    /// Source bytes read by `SourceReader` on this thread, for resume tests.
    pub(crate) static SOURCE_BYTES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Reads arbitrary ranges of the logical stream, keeping one source file open.
/// Each file is checked against the inventory when opened and when released.
struct SourceReader<'a> {
    source: &'a DirectoryChain,
    files: &'a [SourceFile],
    ends: Vec<u64>,
    open: Option<(usize, File, DirectoryChain)>,
}

impl<'a> SourceReader<'a> {
    fn new(source: &'a DirectoryChain, files: &'a [SourceFile]) -> Self {
        let mut end = 0;
        let ends = files
            .iter()
            .map(|file| {
                end += file.length;
                end
            })
            .collect();
        Self {
            source,
            files,
            ends,
            open: None,
        }
    }

    fn read_at(&mut self, mut offset: u64, mut out: &mut [u8]) -> io::Result<()> {
        #[cfg(test)]
        SOURCE_BYTES_READ.with(|read| read.set(read.get() + out.len() as u64));
        while !out.is_empty() {
            let index = self.ends.partition_point(|&end| end <= offset);
            let entry = self
                .files
                .get(index)
                .ok_or_else(|| invalid("Plage hors du flux source"))?;
            if self.open.as_ref().map(|open| open.0) != Some(index) {
                self.finish()?;
                let path = self.source.path().join(&entry.path);
                let parents = DirectoryChain::open(path.parent().expect("source has a parent"))?;
                let file = open_existing(&path, false)?;
                entry.check(&file)?;
                self.open = Some((index, file, parents));
            }
            let file = &mut self.open.as_mut().expect("source file is open").1;
            let start = self.ends[index] - entry.length;
            let length = (self.ends[index] - offset).min(out.len() as u64) as usize;
            file.seek(SeekFrom::Start(offset - start))?;
            file.read_exact(&mut out[..length])?;
            offset += length as u64;
            out = &mut out[length..];
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        if let Some((index, file, _)) = self.open.take() {
            self.files[index].check(&file)?;
        }
        Ok(())
    }
}

fn encode_block(id: usize, block_size: u64, bytes: Vec<u8>) -> io::Result<(Block, Vec<u8>)> {
    let mut compressor = zstd::bulk::Compressor::new(ZSTD_LEVEL)?;
    let decoded_length = bytes.len() as u64;
    let compressed = compressor.compress(&bytes)?;
    let (codec, stored) = if compressed.len() < bytes.len() {
        (Codec::Zstd, compressed)
    } else {
        (Codec::Raw, bytes)
    };
    let metadata = Block {
        offset: id as u64 * block_size,
        length: decoded_length,
        stored_length: stored.len() as u64,
        codec,
        sha256: digest(&stored),
    };
    Ok((metadata, stored))
}

/// Adds the next block to the manifest; returns whether it was newly encoded.
fn emit_pending(
    manifest: &mut Manifest,
    item: Pending<'_>,
    emit: &mut impl FnMut(usize, &Block, Vec<u8>) -> io::Result<()>,
) -> io::Result<bool> {
    let id = manifest.blocks.len();
    let (metadata, encoded) = match item {
        Pending::Known(block) => (block, false),
        Pending::Encoding(worker) => {
            let (metadata, stored) = worker
                .join()
                .map_err(|_| io::Error::other("Échec d’un worker de compression"))??;
            emit(id, &metadata, stored)?;
            (metadata, true)
        }
    };
    manifest.blocks.push(metadata);
    Ok(encoded)
}

struct LimitedWriter<W>(W, u64);

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.1 {
            return Err(invalid("Manifeste trop volumineux"));
        }
        let written = self.0.write(bytes)?;
        self.1 -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn decode_block(
    mut bytes: Vec<u8>,
    id: usize,
    block: &Block,
    decoder: &mut zstd::bulk::Decompressor<'_>,
) -> io::Result<Vec<u8>> {
    if bytes.len() as u64 != block.stored_length {
        return Err(invalid(format!(
            "Longueur stockée incorrecte pour le bloc {id}"
        )));
    }
    if digest(&bytes) != block.sha256 {
        return Err(invalid(format!("SHA-256 incorrect pour le bloc {id}")));
    }
    if block.codec == Codec::Zstd {
        if !bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
            || zstd::zstd_safe::find_frame_compressed_size(&bytes) != Ok(bytes.len())
        {
            return Err(invalid(format!("Trame zstd invalide pour le bloc {id}")));
        }
        bytes = decoder
            .decompress(&bytes, block.length as usize)
            .map_err(|error| invalid(format!("Bloc {id} : {error}")))?;
    }
    if bytes.len() as u64 != block.length {
        return Err(invalid(format!(
            "Longueur décodée incorrecte pour le bloc {id}"
        )));
    }
    Ok(bytes)
}

/// Restores a local validation store into a new Windows directory.
pub fn restore_local(store: &Path, destination: &Path) -> io::Result<()> {
    let store = DirectoryChain::open(store)?;
    let destination = Destination::check(destination)?;
    reject_inside(store.path(), destination.parent.path())?;
    let index = open_existing(&store.path().join(MANIFEST), false)?;
    let manifest = parse_index(index)?;
    manifest.validate()?;
    // Check all object types and stored lengths before creating output.
    for (id, block) in manifest.blocks.iter().enumerate() {
        let object = open_existing(&store.path().join(format::object_name(id)), false)?;
        if object.metadata()?.len() != block.stored_length {
            return Err(invalid(format!(
                "Longueur stockée incorrecte pour le bloc {id}"
            )));
        }
    }
    restore_checked(&destination, &manifest, |id, block| {
        let mut object = open_existing(&store.path().join(format::object_name(id)), false)?;
        if object.metadata()?.len() != block.stored_length {
            return Err(invalid(format!(
                "Longueur stockée incorrecte pour le bloc {id}"
            )));
        }
        let mut bytes = vec![0; block.stored_length as usize];
        object.read_exact(&mut bytes)?;
        Ok(bytes)
    })
}

fn parse_index(input: impl Read) -> io::Result<Manifest> {
    let mut bytes = Vec::new();
    input.take(MAX_INDEX_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INDEX_SIZE {
        return Err(invalid("Manifeste trop volumineux"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn restore_checked(
    destination: &Destination,
    manifest: &Manifest,
    load: impl FnMut(usize, &Block) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    let staging = destination.stage()?;
    let staging_root = Directory::open(staging.path().to_owned())?;
    restore_files(staging_root.path(), manifest, load)?;
    drop(staging_root);
    destination.publish(staging)
}

fn restore_files(
    output: &Path,
    manifest: &Manifest,
    mut load: impl FnMut(usize, &Block) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    let mut directories = manifest.directories.iter().collect::<Vec<_>>();
    directories.sort_unstable();
    for directory in directories {
        let path = output.join(directory);
        let _parents = DirectoryChain::open(path.parent().expect("staging has a parent"))?;
        fs::create_dir(path)?;
    }

    let mut decoder = zstd::bulk::Decompressor::new()?;
    decoder.window_log_max(MAX_WINDOW_LOG)?;
    let mut blocks = manifest.blocks.iter().enumerate();
    let mut block = Vec::new();
    let mut cursor = 0;
    for entry in &manifest.files {
        let path = output.join(&entry.path);
        let _parents = DirectoryChain::open(path.parent().expect("staging has a parent"))?;
        let mut file = new_file(&path)?;
        let mut remaining = entry.length;
        while remaining > 0 {
            if cursor == block.len() {
                let (id, metadata) = blocks
                    .next()
                    .ok_or_else(|| invalid("Flux de blocs incomplet"))?;
                drop(block);
                block = decode_block(load(id, metadata)?, id, metadata, &mut decoder)?;
                cursor = 0;
            }
            let length = remaining.min((block.len() - cursor) as u64) as usize;
            file.write_all(&block[cursor..cursor + length])?;
            cursor += length;
            remaining -= length as u64;
        }
    }
    Ok(())
}

const MAX_WINDOW_LOG: u32 = 27;

#[cfg(test)]
mod tests;
