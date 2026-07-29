//! Durable file replacement helpers for project JSON and metadata.

use serde::Serialize;
use std::fs;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;

/// Serialize a value before atomically replacing its destination with pretty JSON.
///
/// The temporary file is created beside the destination so the final rename stays
/// on the same filesystem. A failed serialization or persist leaves the previous
/// destination untouched.
pub fn atomic_write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("Failed to serialize JSON: {error}"))?;
    atomic_write(path, &json)
}

/// Atomically replace `path` after flushing the complete new contents to disk.
pub fn atomic_write(path: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Destination has no parent directory: {}", path.display()))?;

    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;

    let mut temporary = NamedTempFile::new_in(parent).map_err(|error| {
        format!(
            "Failed to create temporary file in {}: {error}",
            parent.display()
        )
    })?;

    temporary.write_all(contents).map_err(|error| {
        format!(
            "Failed to write temporary file for {}: {error}",
            path.display()
        )
    })?;
    temporary.flush().map_err(|error| {
        format!(
            "Failed to flush temporary file for {}: {error}",
            path.display()
        )
    })?;
    temporary.as_file().sync_all().map_err(|error| {
        format!(
            "Failed to sync temporary file for {}: {error}",
            path.display()
        )
    })?;

    let persisted = temporary.persist(path).map_err(|error| {
        format!(
            "Failed to atomically replace {}: {}",
            path.display(),
            error.error
        )
    })?;
    persisted
        .sync_all()
        .map_err(|error| format!("Failed to sync {}: {error}", path.display()))?;

    sync_parent_directory(parent)?;
    Ok(())
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> Result<(), String> {
    fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("Failed to sync directory {}: {error}", parent.display()))
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{atomic_write, atomic_write_json};
    use serde::ser::{Error as _, Serializer};
    use serde::Serialize;

    #[test]
    fn replaces_existing_json_without_leaving_temporary_files() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("project.json");
        std::fs::write(&path, br#"{"version":"old"}"#).expect("seed project");

        atomic_write_json(&path, &serde_json::json!({ "version": "new" }))
            .expect("replace project");

        let stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read replaced project"))
                .expect("parse replaced project");
        assert_eq!(stored["version"], "new");

        let files = std::fs::read_dir(directory.path())
            .expect("list temp directory")
            .count();
        assert_eq!(files, 1, "temporary file should be removed after persist");
    }

    #[test]
    fn preserves_existing_file_when_serialization_fails() {
        let directory = tempfile::tempdir().expect("create temp directory");
        let path = directory.path().join("project.json");
        let original = br#"{"version":"stable"}"#;
        atomic_write(&path, original).expect("seed project");

        let result = atomic_write_json(&path, &FailingSerialize);

        assert!(result.is_err());
        assert_eq!(
            std::fs::read(&path).expect("read original project"),
            original
        );
    }

    struct FailingSerialize;

    impl Serialize for FailingSerialize {
        fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
        where
            S: Serializer,
        {
            Err(S::Error::custom("intentional serialization failure"))
        }
    }
}
