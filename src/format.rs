use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io};

use crate::windows::{invalid, ordinal_case_insensitive, validate_relative};

pub const DEFAULT_BLOCK_SIZE: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_BLOCK_SIZE: u64 = 128 * 1024 * 1024;
pub(crate) const MAX_INDEX_SIZE: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_ENTRIES: usize = 250_000;
pub(crate) const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_id: Option<String>,
    pub block_size: u64,
    pub directories: Vec<String>,
    pub files: Vec<FileEntry>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileEntry {
    pub path: String,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Codec {
    Raw,
    Zstd,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Block {
    pub offset: u64,
    pub length: u64,
    pub stored_length: u64,
    pub codec: Codec,
    pub sha256: String,
}

pub(crate) fn block_size(value: u64) -> io::Result<u64> {
    if !(1..=MAX_BLOCK_SIZE).contains(&value) {
        return Err(invalid("Taille de bloc hors limites"));
    }
    Ok(value)
}

pub(crate) fn block_count(total: u64, block_size: u64) -> io::Result<usize> {
    let count = total.div_ceil(block_size);
    if count > MAX_ENTRIES as u64 {
        return Err(invalid("Trop de blocs"));
    }
    Ok(count as usize)
}

impl Manifest {
    pub(crate) fn validate_paths(&self) -> io::Result<()> {
        if self.files.len().saturating_add(self.directories.len()) > MAX_ENTRIES {
            return Err(invalid("Trop d’entrées dans l’index"));
        }
        let dirs: BTreeSet<&str> = self.directories.iter().map(String::as_str).collect();
        let mut names = Vec::with_capacity(self.files.len() + self.directories.len());
        for path in self
            .directories
            .iter()
            .chain(self.files.iter().map(|file| &file.path))
        {
            validate_relative(path)?;
            if let Some((parent, _)) = path.rsplit_once('/') {
                if !dirs.contains(parent) {
                    return Err(invalid(format!("Dossier parent absent : {path:?}")));
                }
            }
            names.push((path, path.encode_utf16().collect::<Vec<_>>()));
        }
        names.sort_unstable_by(|a, b| ordinal_case_insensitive(&a.1, &b.1));
        for pair in names.windows(2) {
            if ordinal_case_insensitive(&pair[0].1, &pair[1].1).is_eq() {
                return Err(invalid(format!(
                    "Collision de chemins : {:?} et {:?}",
                    pair[0].0, pair[1].0
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.version != VERSION {
            return Err(invalid("Version de manifeste inconnue"));
        }
        let block_size = block_size(self.block_size)?;
        self.validate_paths()?;

        let mut total = 0_u64;
        for file in &self.files {
            if file.offset != total || file.length > i64::MAX as u64 {
                return Err(invalid(format!(
                    "Plage de fichier invalide : {:?}",
                    file.path
                )));
            }
            total = total
                .checked_add(file.length)
                .ok_or_else(|| invalid("Flux trop long"))?;
        }
        if block_count(total, block_size)? != self.blocks.len() {
            return Err(invalid("Nombre de blocs incompatible avec le flux"));
        }
        let mut offset = 0;
        for (id, block) in self.blocks.iter().enumerate() {
            let length = (total - offset).min(block_size);
            block.check(id, offset, length)?;
            offset += length;
        }
        Ok(())
    }
}

impl Block {
    /// Checks a descriptor against its expected place in the logical stream.
    pub(crate) fn check(&self, id: usize, offset: u64, length: u64) -> io::Result<()> {
        let valid_storage = match self.codec {
            Codec::Raw => self.stored_length == length,
            Codec::Zstd => self.stored_length > 0 && self.stored_length < length,
        };
        if self.offset != offset
            || self.length != length
            || !valid_storage
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid(format!("Métadonnées invalides pour le bloc {id}")));
        }
        Ok(())
    }
}

// Object names in the validation store are derived from block order, not from
// untrusted paths. The local store is not a transport or a public format contract.
pub(crate) fn object_name(index: usize) -> String {
    format!("block-{index:06}.bin")
}
