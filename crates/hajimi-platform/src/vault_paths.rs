//! Shared opt-in evidence. An orphan, malformed entry or inspection error is
//! never proof that it is safe to use Windows Credential Manager.
use hajimi_core::{planner::ExecutionPlan, ActionSpec};
use std::{fs, io, os::windows::fs::MetadataExt, path::Path};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

pub const VAULT_FILE: &str = "credentials.hjvault";
pub const VAULT_MARKER: &str = "credentials.hjvault.enabled";
pub const WRITE_LOCK: &str = ".hajimi-vault-write.lock";
pub const RESERVED: [&str; 3] = [VAULT_FILE, VAULT_MARKER, WRITE_LOCK];

pub fn needs_credentials(plan: &ExecutionPlan) -> bool {
    plan.chains.iter().flat_map(|c| &c.steps).any(|s| {
        matches!(
            s.action,
            ActionSpec::Encrypt { .. }
                | ActionSpec::Decrypt { .. }
                | ActionSpec::Upload { .. }
                | ActionSpec::SendMail { .. }
        )
    })
}

pub fn is_reserved_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            let leaf = name
                .split(':')
                .next()
                .unwrap_or_default()
                .trim_end_matches([' ', '.']);
            RESERVED.iter().any(|n| n.eq_ignore_ascii_case(leaf))
        })
}

pub fn has_evidence(root: &Path) -> io::Result<bool> {
    if !root.is_absolute() || crate::is_unsafe_external_path(root) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Do not follow a redirected data directory merely to decide routing.
    for path in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 => {
                return Err(io::ErrorKind::InvalidInput.into())
            }
            // A regular file named "data" is not a portable directory.
            Ok(m) if path == root && m.is_file() => return Ok(false),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    for name in [VAULT_MARKER, VAULT_FILE] {
        match fs::symlink_metadata(root.join(name)) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}
