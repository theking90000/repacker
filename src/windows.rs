use std::cmp::Ordering;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::{
    Globalization::CompareStringOrdinal,
    Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileRenameInfo, SetFileInformationByHandle,
    },
};

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn validate_name(name: &str) -> io::Result<()> {
    let device = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
        device.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.encode_utf16().count() > 255
        || name.chars().any(|c| c < ' ' || "<>:\"/\\|?*".contains(c))
        || matches!(
            device.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || numbered_device
    {
        return Err(invalid(format!("Nom Windows invalide : {name:?}")));
    }
    Ok(())
}

pub(crate) fn validate_relative(path: &str) -> io::Result<()> {
    if path.encode_utf16().count() > 4096 || path.split('/').count() > 128 {
        return Err(invalid(format!("Chemin relatif trop long : {path:?}")));
    }
    for name in path.split('/') {
        validate_name(name)?;
    }
    Ok(())
}

pub(crate) fn ordinal_case_insensitive(a: &[u16], b: &[u16]) -> Ordering {
    // Both slices contain at most 4096 UTF-16 code units.
    let result =
        unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) };
    match result {
        1 => Ordering::Less,
        3 => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

// Keep ancestor handles alive while using a path. No delete sharing allows
// metadata checks on the opened object and blocks ordinary replacement of ancestors.
pub(crate) struct Directory {
    path: PathBuf,
    _handle: File,
}

impl Directory {
    pub(crate) fn open(path: PathBuf) -> io::Result<Self> {
        let handle = open_existing(&path, true)?;
        Ok(Self {
            path,
            _handle: handle,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

pub(crate) struct DirectoryChain(Vec<Directory>);

impl DirectoryChain {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let mut parts = path.components();
        let mut current = match parts.next() {
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => {
                PathBuf::from(prefix.as_os_str())
            }
            _ => {
                return Err(invalid(
                    "Un chemin absolu sur un lecteur Windows est requis",
                ));
            }
        };
        if parts.next() != Some(Component::RootDir) {
            return Err(invalid(
                "Un chemin absolu sur un lecteur Windows est requis",
            ));
        }
        current.push(r"\");
        let mut directories = vec![Directory::open(current.clone())?];
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(invalid("Composant de chemin absolu invalide"));
            };
            validate_name(name.to_str().ok_or_else(|| invalid("Nom non Unicode"))?)?;
            current.push(name);
            directories.push(Directory::open(current.clone())?);
        }
        Ok(Self(directories))
    }

    pub(crate) fn path(&self) -> &Path {
        self.0.last().expect("drive root is always open").path()
    }
}

pub(crate) fn open_existing(path: &Path, directory: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(if directory {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            FILE_SHARE_READ
        })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{} : {e}", path.display())))?;
    check_type(&file, path, directory)?;
    Ok(file)
}

pub(crate) fn check_type(file: &File, path: &Path, directory: bool) -> io::Result<()> {
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(invalid(format!(
            "Type de fichier ou point de réanalyse refusé : {}",
            path.display()
        )));
    }
    Ok(())
}

pub(crate) fn new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path)
}

pub(crate) fn absent(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("Destination existante : {}", path.display()),
        )),
    }
}

pub(crate) fn publish(staging: &Path, parent: &Path, name: &str) -> io::Result<()> {
    let directory = OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(staging)?;
    check_type(&directory, staging, true)?;

    let target: Vec<u16> = parent
        .join(name)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let bytes = size_of::<FILE_RENAME_INFO>() + size_of_val(target.as_slice());
    let mut buffer = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // The zeroed buffer is aligned for FILE_RENAME_INFO and has room for
    // the UTF-16 suffix. The zero replacement flag protects an existing target.
    let result = unsafe {
        (*info).FileNameLength = ((target.len() - 1) * size_of::<u16>()) as u32;
        std::ptr::addr_of_mut!((*info).FileName)
            .cast::<u16>()
            .copy_from_nonoverlapping(target.as_ptr(), target.len());
        SetFileInformationByHandle(
            directory.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            bytes as u32,
        )
    };
    if result == 0 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("Publication de {name:?} : {error}"),
        ));
    }
    Ok(())
}
