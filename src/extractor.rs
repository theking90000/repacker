//! Self-contained extractor: an unmodified copy of this executable followed by
//! a small trailer `config JSON · u32 LE length · MARKER`. At startup only the
//! last bytes of the running executable are read to detect it.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};

/// Fixed marker ending an extractor. Never at the end of a normal build.
const MARKER: &[u8; 16] = b"NRPK-EXTRACT-END";
/// Upper bound for the embedded config, far above a manifest URL.
const MAX_CONFIG: u32 = 8 * 1024;
const VERSION: u32 = 1;
const TAIL: u64 = MARKER.len() as u64 + 4;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    manifest_url: String,
}

#[derive(Debug, PartialEq)]
pub enum Embedded {
    /// No marker: the normal application.
    Absent,
    /// Marker present but unusable data.
    Invalid(String),
    /// Validated manifest URL.
    Link(String),
}

/// Inspects the running executable. If it cannot be read, opens the normal app.
pub fn current() -> Embedded {
    std::env::current_exe()
        .and_then(File::open)
        .and_then(|mut file| read(&mut file))
        .unwrap_or(Embedded::Absent)
}

/// Reads only the trailer at the end of `file`.
pub fn read(file: &mut (impl Read + Seek)) -> io::Result<Embedded> {
    let size = file.seek(SeekFrom::End(0))?;
    if size < TAIL {
        return Ok(Embedded::Absent);
    }
    let mut tail = [0u8; TAIL as usize];
    file.seek(SeekFrom::Start(size - TAIL))?;
    file.read_exact(&mut tail)?;
    if &tail[4..] != MARKER {
        return Ok(Embedded::Absent);
    }
    let length = u32::from_le_bytes(tail[..4].try_into().expect("four bytes"));
    if length == 0 || length > MAX_CONFIG || u64::from(length) > size - TAIL {
        return Ok(invalid(tr!(
            "longueur de configuration incohérente (fichier tronqué ou modifié)",
            "inconsistent configuration length (truncated or modified file)"
        )));
    }
    let mut config = vec![0u8; length as usize];
    file.seek(SeekFrom::Start(size - TAIL - u64::from(length)))?;
    file.read_exact(&mut config)?;
    let Ok(config) = serde_json::from_slice::<Config>(&config) else {
        return Ok(invalid(tr!(
            "configuration illisible (fichier tronqué ou modifié)",
            "unreadable configuration (truncated or modified file)"
        )));
    };
    if config.version != VERSION {
        return Ok(invalid(&trf!(
            "version de configuration {} non prise en charge",
            "unsupported configuration version {}",
            config.version
        )));
    }
    Ok(match validate_url(&config.manifest_url) {
        Ok(url) => Embedded::Link(url),
        Err(error) => invalid(&error.to_string()),
    })
}

fn invalid(reason: &str) -> Embedded {
    Embedded::Invalid(trf!(
        "Cet extracteur est invalide : {reason}. Demandez un nouvel extracteur à l’expéditeur.",
        "This extractor is invalid: {reason}. Ask the sender for a new extractor."
    ))
}

fn validate_url(url: &str) -> io::Result<String> {
    let url = url.trim();
    if url.is_empty() {
        return Err(io::Error::other(tr!(
            "Renseignez l’URL du manifeste.",
            "Enter the manifest URL."
        )));
    }
    crate::check_https_url(url)?;
    Ok(url.to_owned())
}

/// Bytes appended to the copied executable.
fn trailer(url: &str) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&Config {
        version: VERSION,
        manifest_url: url.to_owned(),
    })?;
    let length = u32::try_from(bytes.len())
        .ok()
        .filter(|length| *length <= MAX_CONFIG)
        .ok_or_else(|| io::Error::other(tr!("URL trop longue.", "URL too long.")))?;
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(MARKER);
    Ok(bytes)
}

/// Writes `output` as a copy of `source` followed by the trailer. Replaces an
/// existing file only when `overwrite` is set, and never the source itself.
pub fn create(source: &Path, output: &Path, url: &str, overwrite: bool) -> io::Result<()> {
    let url = validate_url(url)?;
    if !output
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return Err(io::Error::other(tr!(
            "Le fichier de sortie doit se terminer par .exe.",
            "The output file must end with .exe."
        )));
    }
    let source = source.canonicalize()?;
    let parent = match output.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.canonicalize()?,
        _ => {
            return Err(io::Error::other(tr!(
                "Indiquez un chemin complet pour le fichier de sortie.",
                "Enter a full path for the output file."
            )));
        }
    };
    let name = output
        .file_name()
        .ok_or_else(|| io::Error::other("invalid output name"))?;
    let target = parent.join(name);
    let same = target == source
        || target
            .canonicalize()
            .is_ok_and(|existing| existing == source);
    if same {
        return Err(io::Error::other(tr!(
            "Choisissez un autre fichier que l’exécutable en cours.",
            "Choose a file other than the running executable."
        )));
    }
    let mut input = File::open(&source)?;
    if read(&mut input)? != Embedded::Absent {
        return Err(io::Error::other(tr!(
            "Cet exécutable est déjà un extracteur.",
            "This executable is already an extractor."
        )));
    }
    input.seek(SeekFrom::Start(0))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".NetworkRepacker-extractor")
        .suffix(".tmp")
        .tempfile_in(&parent)?;
    io::copy(&mut input, temp.as_file_mut())?;
    temp.as_file_mut().write_all(&trailer(&url)?)?;
    temp.as_file().sync_all()?;
    if overwrite {
        temp.persist(&target).map_err(|error| error.error)?;
    } else {
        temp.persist_noclobber(&target)
            .map_err(|error| error.error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const BODY: &[u8] = b"MZ fake executable body";
    const URL: &str = "https://example.com/export/manifest.json";

    #[test]
    fn marker_absent_valid_truncated() -> io::Result<()> {
        assert_eq!(read(&mut Cursor::new(BODY))?, Embedded::Absent);
        assert_eq!(read(&mut Cursor::new(Vec::new()))?, Embedded::Absent);

        let mut extractor = BODY.to_vec();
        extractor.extend(trailer(URL)?);
        assert_eq!(
            read(&mut Cursor::new(&extractor))?,
            Embedded::Link(URL.into())
        );

        // Config truncated from the front: the stored length points into the body.
        let config = extractor.len() - BODY.len() - TAIL as usize;
        let mut cut = extractor.clone();
        cut.drain(BODY.len()..BODY.len() + config / 2);
        assert!(matches!(
            read(&mut Cursor::new(&cut))?,
            Embedded::Invalid(_)
        ));
        // Only the trailer and a few config bytes remain.
        let short = &extractor[extractor.len() - TAIL as usize - 3..];
        assert!(matches!(
            read(&mut Cursor::new(short))?,
            Embedded::Invalid(_)
        ));
        // Length beyond the bound.
        let mut huge = BODY.to_vec();
        huge.extend((MAX_CONFIG + 1).to_le_bytes());
        huge.extend(MARKER);
        assert!(matches!(
            read(&mut Cursor::new(&huge))?,
            Embedded::Invalid(_)
        ));
        // Valid structure but non-HTTPS link.
        let mut http = BODY.to_vec();
        http.extend(trailer("http://example.com/manifest.json")?);
        assert!(matches!(
            read(&mut Cursor::new(&http))?,
            Embedded::Invalid(_)
        ));
        Ok(())
    }

    #[test]
    fn create_copies_and_protects() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().join("source.exe");
        std::fs::write(&source, BODY)?;
        let output = temp.path().join("out.exe");
        create(&source, &output, URL, false)?;
        let written = std::fs::read(&output)?;
        assert_eq!(&written[..BODY.len()], BODY);
        assert_eq!(read(&mut File::open(&output)?)?, Embedded::Link(URL.into()));
        assert!(create(&source, &output, URL, false).is_err());
        create(&source, &output, URL, true)?;
        assert!(create(&source, &source, URL, true).is_err());
        assert_eq!(std::fs::read(&source)?, BODY);
        assert!(create(&output, &temp.path().join("again.exe"), URL, false).is_err());
        Ok(())
    }
}
