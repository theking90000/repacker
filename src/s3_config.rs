use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT},
};

use crate::Settings;

pub const FILE_NAME: &str = "NetworkRepacker.s3.json";
const MAX_FILE_SIZE: u64 = 256 * 1024;

#[derive(Clone, Default)]
pub struct S3Keys {
    pub id: String,
    pub secret: String,
    pub token: String,
}

#[derive(Clone, Default)]
pub struct S3Connection {
    pub target: ConnectionTarget,
    pub keys: S3Keys,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ConnectionTarget {
    pub name: String,
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub public_base: String,
}

impl Default for ConnectionTarget {
    fn default() -> Self {
        Self {
            name: String::new(),
            endpoint: String::new(),
            bucket: String::new(),
            region: "us-east-1".into(),
            public_base: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    settings: Settings,
    connections: Vec<StoredConnection>,
    selected: Option<usize>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredConnection {
    target: ConnectionTarget,
    access_key_id: String,
    secret_dpapi: Option<String>,
    token_dpapi: Option<String>,
}

impl StoredConnection {
    fn decrypt(self) -> io::Result<S3Connection> {
        Ok(S3Connection {
            target: self.target,
            keys: S3Keys {
                id: self.access_key_id,
                secret: unprotect(self.secret_dpapi.as_deref())?,
                token: unprotect(self.token_dpapi.as_deref())?,
            },
        })
    }

    fn encrypt(connection: &S3Connection) -> io::Result<Self> {
        Ok(Self {
            target: connection.target.clone(),
            access_key_id: connection.keys.id.clone(),
            secret_dpapi: protect(&connection.keys.secret)?,
            token_dpapi: protect(&connection.keys.token)?,
        })
    }
}

#[derive(Deserialize)]
struct LegacySettings {
    #[serde(flatten)]
    preferences: Settings,
    endpoint: String,
    bucket: String,
    region: String,
    public_base: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyStored {
    version: u32,
    settings: LegacySettings,
    access_key_id: String,
    secret_dpapi: Option<String>,
    token_dpapi: Option<String>,
}

pub struct Loaded {
    pub settings: Settings,
    pub connections: Vec<S3Connection>,
    pub selected: Option<usize>,
    pub snapshot: Vec<u8>,
}

pub fn beside_executable() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(FILE_NAME))
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("Fichier de configuration non ordinaire"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_SIZE {
        return Err(io::Error::other("Configuration trop volumineuse"));
    }
    Ok(Some(bytes))
}

pub fn load(path: &Path) -> io::Result<Option<Loaded>> {
    let Some(bytes) = read(path)? else {
        return Ok(None);
    };
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    let invalid = |_| io::Error::other("JSON de configuration invalide");
    let version = serde_json::from_slice::<Version>(&bytes)
        .map_err(invalid)?
        .version;
    let (settings, connections, selected) = match version {
        1 => {
            let old: LegacyStored = serde_json::from_slice(&bytes).map_err(invalid)?;
            debug_assert_eq!(old.version, version);
            let legacy = old.settings;
            let connection = StoredConnection {
                target: ConnectionTarget {
                    name: "Par défaut".into(),
                    endpoint: legacy.endpoint,
                    bucket: legacy.bucket,
                    region: legacy.region,
                    public_base: legacy.public_base,
                },
                access_key_id: old.access_key_id,
                secret_dpapi: old.secret_dpapi,
                token_dpapi: old.token_dpapi,
            }
            .decrypt()?;
            (legacy.preferences, vec![connection], Some(0))
        }
        2 => {
            let stored: Stored = serde_json::from_slice(&bytes).map_err(invalid)?;
            let connections = stored
                .connections
                .into_iter()
                .map(StoredConnection::decrypt)
                .collect::<io::Result<Vec<_>>>()?;
            if stored
                .selected
                .is_some_and(|index| index >= connections.len())
            {
                return Err(io::Error::other("Connexion sélectionnée introuvable"));
            }
            (stored.settings, connections, stored.selected)
        }
        _ => return Err(io::Error::other("Version de configuration inconnue")),
    };
    Ok(Some(Loaded {
        settings,
        connections,
        selected,
        snapshot: bytes,
    }))
}

pub fn save(
    path: &Path,
    settings: &Settings,
    connections: &[S3Connection],
    selected: Option<usize>,
    previous: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    let current = read(path)?;
    if current.as_deref() != previous {
        return Err(io::Error::other(
            "Configuration modifiée sur disque. Relancez l’application avant de l’enregistrer.",
        ));
    }
    let stored = Stored {
        version: 2,
        settings: settings.clone(),
        connections: connections
            .iter()
            .map(StoredConnection::encrypt)
            .collect::<io::Result<_>>()?,
        selected,
    };
    let bytes = serde_json::to_vec_pretty(&stored)?;
    if bytes.len() as u64 > MAX_FILE_SIZE {
        return Err(io::Error::other("Configuration trop volumineuse"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Dossier de l’exécutable introuvable"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    if previous.is_none() {
        temp.persist_noclobber(path).map_err(|error| error.error)?;
    } else {
        if read(path)?.as_deref() != previous {
            return Err(io::Error::other(
                "Configuration modifiée pendant l’enregistrement",
            ));
        }
        temp.persist(path).map_err(|error| error.error)?;
    }
    Ok(bytes)
}

pub fn reject_config_in_source(source: &Path, config: &Path) -> io::Result<()> {
    let source = source.canonicalize()?;
    let nominal = config
        .parent()
        .ok_or_else(|| io::Error::other("Dossier de configuration introuvable"))?
        .canonicalize()?
        .join(FILE_NAME);
    let active = match config.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Guard the location even if the configuration is created during the export.
            nominal.clone()
        }
        Err(error) => return Err(error),
    };
    if [&nominal, &active].into_iter().any(|path| {
        path.ancestors()
            .skip(1)
            .any(|ancestor| windows_path_eq(ancestor, &source))
    }) {
        return Err(io::Error::other(format!(
            "La source contient l’emplacement de {FILE_NAME}. Choisissez un dossier qui ne le contient pas."
        )));
    }
    Ok(())
}

fn windows_path_eq(left: &Path, right: &Path) -> bool {
    let left: Vec<_> = left.as_os_str().encode_wide().collect();
    let right: Vec<_> = right.as_os_str().encode_wide().collect();
    // Both pointers remain valid for the duration of the call; lengths are in UTF-16 units.
    unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        ) == CSTR_EQUAL
    }
}

fn protect(value: &str) -> io::Result<Option<String>> {
    if value.is_empty() {
        return Ok(None);
    }
    Ok(Some(STANDARD.encode(dpapi(value.as_bytes(), true)?)))
}

fn unprotect(value: Option<&str>) -> io::Result<String> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    let encoded = STANDARD
        .decode(value)
        .map_err(|_| io::Error::other("Blob DPAPI invalide"))?;
    String::from_utf8(dpapi(&encoded, false)?)
        .map_err(|_| io::Error::other("Valeur DPAPI invalide"))
}

struct DpapiOutput(CRYPT_INTEGER_BLOB);

impl Drop for DpapiOutput {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // DPAPI allocates the result with LocalAlloc.
            unsafe {
                LocalFree(self.0.pbData.cast());
            }
        }
    }
}

fn dpapi(input: &[u8], protect: bool) -> io::Result<Vec<u8>> {
    let blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(input.len())
            .map_err(|_| io::Error::other("Valeur DPAPI trop longue"))?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut output = DpapiOutput(CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    });
    // DPAPI reads the input blob and owns the output allocation until LocalFree.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &blob,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        } else {
            CryptUnprotectData(
                &blob,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        }
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if output.0.cbData == 0 {
        return Ok(Vec::new());
    }
    if output.0.pbData.is_null() {
        return Err(io::Error::other("Résultat DPAPI invalide"));
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) }.to_vec();
    if !protect {
        unsafe {
            std::ptr::write_bytes(output.0.pbData, 0, output.0.cbData as usize);
        }
    }
    Ok(bytes)
}
