//! Private, per-path generated-result evidence. Never writes in a user's output directory.
use crate::{is_link, sha256_file};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::{Path, PathBuf}};

#[derive(Serialize, Deserialize)]
struct Record {
    path: String,
    directory: bool,
    len: u64,
    content: Option<[u8; 32]>,
    identity: (u64, u64),
    parent: (u64, u64),
}

#[cfg(test)]
thread_local! { static TEST_INDEX: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) }; }

#[cfg(test)]
pub(crate) fn set_test_index(path: Option<PathBuf>) {
    TEST_INDEX.with(|value| *value.borrow_mut() = path);
}

pub(crate) fn claim_leaf(source: &Path, target: &Path) -> Result<bool> {
    let Some(dir) = index_dir() else { return Ok(!target.exists()); };
    let source = fs::canonicalize(source)?;
    let target = crate::resolved_path(target)?;
    let target_key = key(&dir, &target);
    let claim = target_key.with_extension("claim");
    if let Ok(metadata) = fs::symlink_metadata(&claim) {
        if !metadata.is_file() || is_link(&metadata) || metadata.len() > 4096 { return Ok(false); }
        let owner = fs::read_to_string(&claim)?;
        return Ok(owner == source.to_string_lossy());
    }
    if target.exists() { return Ok(false); }
    let mut temporary = tempfile::Builder::new().prefix(".qe-claim-").tempfile_in(&dir)?;
    temporary.write_all(source.to_string_lossy().as_bytes())?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(&claim) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists =>
            Ok(fs::read_to_string(&claim).is_ok_and(|owner| owner == source.to_string_lossy())),
        Err(error) => Err(error.error.into()),
    }
}

fn index_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_INDEX.with(|value| value.borrow().clone()) {
        return index_dir_checked(path);
    }
    index_dir_checked(PathBuf::from(std::env::var_os("QE_RESULT_INDEX")?))
}

fn index_dir_checked(path: PathBuf) -> Option<PathBuf> {
    if !path.is_absolute() || !path.is_dir() { return None; }
    let valid = path.ancestors().filter(|part| !part.as_os_str().is_empty()).all(|part|
        fs::symlink_metadata(part).is_ok_and(|meta| meta.is_dir() && !is_link(&meta)));
    valid.then_some(path)
}

#[cfg(windows)]
fn identity(path: &Path, directory: bool) -> Option<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    let file = fs::OpenOptions::new().read(true)
        .custom_flags(if directory { 0x0200_0000 } else { 0 })
        .open(path).ok()?;
    crate::volume_handle_identity(file.as_raw_handle())
}

#[cfg(not(windows))]
fn identity(path: &Path, _directory: bool) -> Option<(u64, u64)> {
    crate::volume_file_identity(path)
}

fn record_path(path: &Path) -> Result<Record> {
    let path = fs::canonicalize(path)?;
    let meta = fs::symlink_metadata(&path)?;
    if is_link(&meta) || !(meta.is_file() || meta.is_dir()) { return Err(anyhow!("unsafe result path")); }
    let parent = path.parent().ok_or_else(|| anyhow!("result has no parent"))?;
    let parent_meta = fs::symlink_metadata(parent)?;
    if !parent_meta.is_dir() || is_link(&parent_meta) { return Err(anyhow!("unsafe result parent")); }
    let parent_identity = identity(parent, true).ok_or_else(|| anyhow!("cannot identify parent"))?;
    let identity = identity(&path, meta.is_dir()).ok_or_else(|| anyhow!("cannot identify result"))?;
    Ok(Record { path: path.to_string_lossy().to_string(), directory: meta.is_dir(),
        len: meta.len(), content: meta.is_file().then(|| sha256_file(&path)).transpose()?,
        identity, parent: parent_identity })
}

fn key(dir: &Path, path: &Path) -> PathBuf {
    let hash = Sha256::digest(path.to_string_lossy().to_lowercase().as_bytes());
    let name = hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    dir.join(format!("{name}.json"))
}

fn add(dir: &Path, path: &Path) -> Result<()> {
    let record = record_path(path)?;
    let target = key(dir, Path::new(&record.path));
    let mut temporary = tempfile::Builder::new().prefix(".qe-index-").tempfile_in(dir)?;
    serde_json::to_writer(&mut temporary, &record)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    let existing = fs::symlink_metadata(&target);
    match existing {
        Ok(meta) if !meta.is_file() || is_link(&meta) => return Err(anyhow!("index target is unsafe")),
        Ok(_) => { temporary.persist(&target).map_err(|error| error.error)?; }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match temporary.persist_noclobber(&target) {
                Ok(_) => {},
                Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => return add(dir, path),
                Err(error) => return Err(error.error.into()),
            }
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(crate) fn is_generated(path: &Path) -> bool {
    let Some(dir) = index_dir() else { return false; };
    let Ok(path) = fs::canonicalize(path) else { return false; };
    let index = key(&dir, &path);
    let Ok(meta) = fs::symlink_metadata(&index) else { return false; };
    if !meta.is_file() || is_link(&meta) || meta.len() > 4096 { return false; }
    let Ok(data) = fs::read(&index) else { return false; };
    let Ok(expected): Result<Record, _> = serde_json::from_slice(&data) else { return false; };
    record_path(&path).is_ok_and(|actual| actual.path == expected.path
        && actual.directory == expected.directory && actual.identity == expected.identity
        && actual.parent == expected.parent && actual.len == expected.len
        && actual.content == expected.content)
}

pub(crate) fn record(files: &[PathBuf]) -> Result<()> {
    let Some(dir) = index_dir() else { return Ok(()); };
    let mut parents = std::collections::HashSet::new();
    for path in files {
        if path.is_dir() || path.is_file() && crate::detect_archive(path)?.is_some() {
            add(&dir, path).with_context(|| format!("index generated result {}", path.display()))?;
        }
        if path.is_file() {
            if let Some(parent) = path.parent() { parents.insert(parent.to_path_buf()); }
        }
    }
    for parent in parents { add(&dir, &parent)?; }
    Ok(())
}

/// Record an existing legacy result after verifying its ordinary marker; never remove it.
pub fn migrate_legacy_result(dir: &Path, index: &Path) -> Result<()> {
    if !dir.is_dir() || !index.is_absolute() || !index.is_dir() { return Err(anyhow!("invalid index location")); }
    let marker = dir.join(".quickextract-result");
    let metadata = fs::symlink_metadata(&marker)?;
    if !metadata.is_file() || is_link(&metadata) || metadata.len() != 0 { return Err(anyhow!("invalid legacy marker")); }
    for ancestor in dir.ancestors().chain(index.ancestors()).filter(|path| !path.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(ancestor)?;
        if !meta.is_dir() || is_link(&meta) { return Err(anyhow!("unsafe legacy migration path")); }
    }
    let before = record_path(&marker)?;
    // The marker proves only the directory is legacy-managed. Index existing
    // archives by their current content so unchanged outputs are not processed
    // again; scan must still enter this directory for new or edited files.
    let mut archives = Vec::new();
    for entry in walkdir::WalkDir::new(dir).follow_links(false).max_depth(64) {
        let entry = entry?;
        if entry.file_type().is_dir() { continue; }
        let path = entry.path();
        let meta = fs::symlink_metadata(path)?;
        if is_link(&meta) || !meta.is_file() { return Err(anyhow!("unsafe legacy result entry")); }
        if path != marker && crate::detect_archive(path)?.is_some() { archives.push(path.to_path_buf()); }
    }
    add(index, dir)?;
    for archive in archives { add(index, &archive)?; }
    let after = record_path(&marker)?;
    if before.identity != after.identity || before.content != after.content || before.len != after.len {
        return Err(anyhow!("legacy marker changed during migration"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migrated_legacy_keeps_new_archives_visible() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("input");
        let output = dir.join("解压结果");
        let index = root.path().join("private");
        fs::create_dir_all(&output).unwrap();
        fs::create_dir(&index).unwrap();
        fs::write(output.join(".quickextract-result"), b"").unwrap();
        let archive = output.join("old.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        zip.start_file("old.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"old").unwrap();
        zip.finish().unwrap();
        migrate_legacy_result(&output, &index).unwrap();
        fs::remove_file(output.join(".quickextract-result")).unwrap();
        set_test_index(Some(index));
        assert!(is_generated(&archive));
        let new = output.join("added.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&new).unwrap());
        zip.start_file("new.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"new").unwrap();
        zip.finish().unwrap();
        assert!(!is_generated(&new));
        let request: crate::Request = serde_json::from_value(serde_json::json!({
            "input": dir, "output": root.path().join("destination"), "password": null,
            "volume_enabled": true, "volume_cross_dirs": true
        })).unwrap();
        let report = crate::extract(&request).unwrap();
        assert_eq!(report.source_count, 1, "{report:?}");
        assert_eq!(fs::read(root.path().join("destination/解压结果/added/new.txt")).unwrap(), b"new");
    }

    #[test]
    fn migrated_legacy_result_is_indexed_outside_output() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("output");
        let index = root.path().join("private");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&index).unwrap();
        fs::write(dir.join(".quickextract-result"), b"").unwrap();
        migrate_legacy_result(&dir, &index).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&index).unwrap().count(), 1);
    }
}
