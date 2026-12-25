//! Single-record local metadata store. The installation salt is not a credential.
//! No raw account IDs, emails, token material, RPC payloads or unmapped plan strings.
use super::{EndDate, Scope};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::{fs, time::SystemTime};

const VERSION: u8 = 1;
const SCHEMA: &str = "CodexUsageMonitor subscription metadata";
const MARKER: &[u8] = b"CodexUsageMonitor subscription erase v1\n";
const MAX_BYTES: u64 = 4096;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    schema: String,
    version: u8,
    salt: [u8; 32],
    owner: [u8; 32],
    plan: String,
    manual_end: Option<String>,
    checked_at_utc: u64,
}

fn tag(salt: &[u8; 32], scope: &Scope) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(salt).expect("fixed key length");
    mac.update(b"CodexUsageMonitor subscription cache v1");
    mac.update(&scope.0);
    mac.finalize().into_bytes().into()
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid subscription metadata")
}

fn load(path: &Path) -> io::Result<Option<Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() || meta.len() > MAX_BYTES {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid());
    }
    let record: Metadata = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if record.schema != SCHEMA
        || record.version != VERSION
        || super::known_plan(&record.plan).is_none()
        || record
            .manual_end
            .as_ref()
            .is_some_and(|s| EndDate::parse(s).is_none())
    {
        return Err(invalid());
    }
    Ok(Some(record))
}

// A marker is metadata-only. It records an erase request across restarts if the
// target file is locked. Never truncate/delete an unfamiliar file or directory.
fn marker_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".purge");
    PathBuf::from(name)
}

pub(super) fn pending(path: &Path) -> io::Result<bool> {
    let marker = marker_path(path);
    let meta = match fs::symlink_metadata(&marker) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() || meta.len() != MARKER.len() as u64 {
        return Err(invalid());
    }
    let mut buf = Vec::new();
    fs::File::open(marker)?
        .take(MARKER.len() as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf != MARKER {
        return Err(invalid());
    }
    Ok(true)
}

fn create_marker(path: &Path) -> io::Result<()> {
    // Atomic no-clobber publication also avoids partial markers on power loss.
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(invalid)?)?;
    tmp.write_all(MARKER)?;
    tmp.as_file().sync_all()?;
    match tmp.persist_noclobber(marker_path(path)) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists && pending(path)? => Ok(()),
        Err(e) => Err(e.error),
    }
}

pub(super) fn purge(path: &Path) -> io::Result<()> {
    purge_validated(path, || load(path).map(|row| row.is_some()))
}

fn purge_validated(path: &Path, valid: impl FnOnce() -> io::Result<bool>) -> io::Result<()> {
    let marker = pending(path)?;
    match valid() {
        Ok(true) => {
            // Even when marker creation fails (e.g. low disk space), attempt
            // removal of the positively identified metadata. Never delete on parse failure.
            if !marker {
                let _ = create_marker(path);
            }
            match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                r => r?,
            }
        }
        Err(e) => {
            // Windows sharing violations may deny even the ownership check.
            // Mark intent while the parent remains writable, but do NOT remove
            // the target until a future attempt can validate the envelope.
            if !marker && e.kind() != io::ErrorKind::InvalidData {
                let _ = create_marker(path);
            }
            return Err(e);
        }
        Ok(false) => {}
    }
    if pending(path)? {
        fs::remove_file(marker_path(path))?;
    }
    Ok(())
}

pub(super) fn apply(
    path: &Path,
    scope: &Scope,
    plan: &str,
    checked: SystemTime,
    edit: Option<Option<EndDate>>,
) -> io::Result<Option<EndDate>> {
    let old = load(path)?;
    let absent = old.is_none();
    let checked = checked
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| invalid())?
        .as_secs();
    let mut record = match old {
        Some(record) if record.owner == tag(&record.salt, scope) && record.plan == plan => record,
        _ => {
            let mut salt = [0; 32];
            getrandom::fill(&mut salt)
                .map_err(|_| io::Error::other("subscription cache entropy unavailable"))?;
            Metadata {
                schema: SCHEMA.to_owned(),
                version: VERSION,
                salt,
                owner: tag(&salt, scope),
                plan: plan.to_owned(),
                manual_end: None,
                checked_at_utc: 0,
            }
        }
    };
    let date = if plan == "ChatGPT Free" {
        None
    } else {
        edit.unwrap_or_else(|| record.manual_end.as_deref().and_then(EndDate::parse))
    };
    let end = date.map(|d| d.to_string());
    if checked.abs_diff(record.checked_at_utc) >= super::CACHE_INTERVAL.as_secs()
        || record.manual_end != end
        || record.checked_at_utc == 0
    {
        record.manual_end = end;
        record.checked_at_utc = checked;
        let parent = path.parent().ok_or_else(invalid)?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, &record).map_err(|_| invalid())?;
        file.flush()?;
        file.as_file().sync_all()?;
        if absent {
            file.persist_noclobber(path)
        } else {
            file.persist(path)
        }
        .map_err(|e| e.error)?;
    }
    Ok(date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn exclusive_read_denial_records_intent_without_touching_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        let account = Scope::from_identity("temporary", "fixture@example.invalid").unwrap();
        let date = EndDate::parse("2030-07-12").unwrap();
        let checked = UNIX_EPOCH + Duration::from_secs(3_600);
        assert_eq!(
            apply(&path, &account, "ChatGPT Plus", checked, Some(Some(date))).unwrap(),
            Some(date)
        );
        let original = fs::read(&path).unwrap();
        // An exclusive Windows handle can fail read before it also fails unlink.
        let result = purge_validated(&path, || {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(pending(&path).unwrap());
        // A newly started worker sees the durable marker before adopting metadata.
        purge(&path).unwrap();
        assert!(!path.exists());
        assert!(!pending(&path).unwrap());
        assert_eq!(
            apply(&path, &account, "ChatGPT Plus", checked, None).unwrap(),
            None
        );
    }

    #[test]
    fn marker_never_grants_ownership_of_an_unrelated_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        fs::write(&path, b"unrelated profile").unwrap();
        create_marker(&path).unwrap();
        assert!(purge(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unrelated profile");
        assert!(pending(&path).unwrap());
    }

    #[test]
    fn never_replaces_or_unlinks_a_foreign_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        let marker = marker_path(&path);
        fs::write(&marker, b"unrelated").unwrap();
        assert!(pending(&path).is_err());
        assert!(purge(&path).is_err());
        assert_eq!(fs::read(marker).unwrap(), b"unrelated");
    }

    #[cfg(windows)]
    #[test]
    fn exclusive_windows_lock_blocks_deletion_but_not_durable_erase_request() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        let account = Scope::from_identity("temporary", "windows-fixture@example.invalid").unwrap();
        let end = EndDate::parse("2030-07-12").unwrap();
        apply(&path, &account, "ChatGPT Plus", UNIX_EPOCH, Some(Some(end))).unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(purge(&path).is_err());
        assert!(pending(&path).unwrap());
        drop(locked);
        purge(&path).unwrap();
        assert!(!path.exists() && !pending(&path).unwrap());
    }
}
