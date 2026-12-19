//! QuickExtract numbered-001: physical byte splitting, not native ZIP/7z volumes.
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

const MIN_PART: u64 = 1024 * 1024;
const MAX_PARTS: usize = 9999;
const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
const SCHEME: &str = "numbered-001";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Manifest {
    schema_version: u32,
    scheme: String,
    set_id: String,
    pub(crate) archive_name: String,
    pub(crate) archive_format: String,
    part_bytes: u64,
    total_bytes: u64,
    pub(crate) part_count: usize,
    pub(crate) parts: Vec<Part>,
    archive_sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Part {
    pub(crate) name: String,
    pub(crate) index: usize,
    bytes: u64,
    sha256: String,
}

fn valid_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.ends_with('.') || name.ends_with(' ')
        || name.chars().any(|c| c.is_control() || "/\\:<>\"|?*".contains(c))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0')
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_digest(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn number_name(name: &str, index: usize) -> String {
    format!("{name}.{index:03}")
}

fn manifest_name(name: &str) -> String {
    format!("{name}.qesplit.json")
}

fn ordinary_file(path: &Path) -> Result<()> {
    if !fs::symlink_metadata(path).with_context(|| format!("cannot inspect {}", path.display()))?.file_type().is_file() {
        bail!("expected regular non-symlink file: {}", path.display());
    }
    Ok(())
}

fn format_for(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut head = [0u8; 6];
    let count = file.read(&mut head)?;
    Ok(if count >= 6 && head == [0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c] {
        "7z"
    } else if count >= 4 && (head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06") || head.starts_with(b"PK\x07\x08")) {
        "zip"
    } else {
        "unknown"
    }.to_owned())
}

fn validate(manifest: &Manifest, path: &Path) -> Result<()> {
    if manifest.schema_version != 1 || manifest.scheme != SCHEME || !valid_name(&manifest.archive_name)
        || !matches!(manifest.archive_format.as_str(), "zip" | "7z" | "unknown")
        || manifest.part_bytes < MIN_PART || manifest.part_bytes > i64::MAX as u64
        || manifest.total_bytes == 0 || manifest.total_bytes > i64::MAX as u64
        || manifest.part_count == 0 || manifest.part_count > MAX_PARTS
        || manifest.parts.len() != manifest.part_count
        || manifest.set_id.len() != 32 || !manifest.set_id.bytes().all(|b| b.is_ascii_hexdigit())
        || !is_digest(&manifest.archive_sha256)
        || path.file_name().and_then(|n| n.to_str()) != Some(manifest_name(&manifest.archive_name).as_str())
    {
        bail!("SPLIT_MANIFEST_INVALID: invalid header");
    }
    let expected_count = manifest.total_bytes.checked_add(manifest.part_bytes - 1)
        .ok_or_else(|| anyhow!("SPLIT_MANIFEST_INVALID: total overflow"))? / manifest.part_bytes;
    if expected_count != manifest.part_count as u64 {
        bail!("SPLIT_MANIFEST_INVALID: inconsistent part count");
    }
    let mut sum = 0u64;
    let mut seen = HashSet::new();
    for (offset, part) in manifest.parts.iter().enumerate() {
        let expected = (offset + 1) as u64;
        let bytes = if offset + 1 == manifest.part_count {
            manifest.total_bytes - manifest.part_bytes * offset as u64
        } else {
            manifest.part_bytes
        };
        if part.index as u64 != expected || !seen.insert(part.index)
            || part.name != number_name(&manifest.archive_name, part.index)
            || part.bytes != bytes || !is_digest(&part.sha256)
        {
            bail!("SPLIT_MANIFEST_INVALID: invalid part {expected}");
        }
        sum = sum.checked_add(part.bytes).ok_or_else(|| anyhow!("SPLIT_MANIFEST_INVALID: byte overflow"))?;
    }
    if sum != manifest.total_bytes {
        bail!("SPLIT_MANIFEST_INVALID: total mismatch");
    }
    Ok(())
}

/// Locate a nearby manifest without interpreting untrusted manifest contents.
/// A missing manifest is never treated as permission to concatenate blindly.
pub fn manifest_for(input: &Path) -> Option<PathBuf> {
    let name = input.file_name()?.to_str()?;
    let parent = input.parent()?;
    if name.ends_with(".qesplit.json") {
        ordinary_file(input).ok()?;
        return fs::canonicalize(input).ok();
    }
    ordinary_file(input).ok()?;
    let (base, suffix) = name.rsplit_once('.')?;
    if !valid_name(base) || !(3..=4).contains(&suffix.len())
        || !suffix.bytes().all(|b| b.is_ascii_digit()) || suffix.parse::<usize>().ok()? == 0
    {
        return None;
    }
    let manifest = parent.join(manifest_name(base));
    ordinary_file(&manifest).ok()?;
    fs::canonicalize(manifest).ok()
}

fn load_manifest(path: &Path) -> Result<Manifest> {
    ordinary_file(path)?;
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_MANIFEST {
        bail!("SPLIT_MANIFEST_INVALID: manifest too large");
    }
    let manifest: Manifest = serde_json::from_reader(file)
        .context("SPLIT_MANIFEST_INVALID: cannot parse manifest")?;
    validate(&manifest, path)?;
    Ok(manifest)
}

/// Read a supplied manifest; the logical name is checked independently of its staged filename.
pub(crate) fn load_logical_manifest(physical: &Path, logical: &Path) -> Result<Manifest> {
    ordinary_file(physical)?;
    let file = File::open(physical)?;
    if file.metadata()?.len() > MAX_MANIFEST { bail!("SPLIT_MANIFEST_INVALID: manifest too large"); }
    let manifest: Manifest = serde_json::from_reader(file)
        .context("SPLIT_MANIFEST_INVALID: cannot parse manifest")?;
    validate(&manifest, logical)?;
    Ok(manifest)
}

/// Validate an explicit selection against the manifest, without discovering any other files.
/// This is safe for staged members of a nested archive in different directories.
pub(crate) fn verify_selected_part(manifest: &Manifest, index: usize, path: &Path) -> Result<()> {
    let part = manifest.parts.get(index.checked_sub(1).ok_or_else(|| anyhow!("PART_MISSING: invalid index"))?)
        .ok_or_else(|| anyhow!("PART_MISSING: missing part {index}"))?;
    ordinary_file(path)?;
    let mut source = BufReader::new(File::open(path)?);
    if source.get_ref().metadata()?.len() != part.bytes { bail!("PART_CORRUPTED: wrong volume length: {}", part.name); }
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 { break; }
        digest.update(&buffer[..read]);
    }
    if hex_digest(&digest.finalize()) != part.sha256 { bail!("PART_MIXED: volume differs from manifest: {}", part.name); }
    Ok(())
}

/// Enumerate the protected source group in manifest order (manifest first).
/// Contents are deliberately verified by `restore`, not by this path-only helper.
pub fn source_paths(manifest: &Path) -> Result<Vec<PathBuf>> {
    ordinary_file(manifest)?;
    let canonical = fs::canonicalize(manifest)?;
    let data = load_manifest(&canonical)?;
    let parent = canonical.parent().ok_or_else(|| anyhow!("missing source directory"))?;
    let mut paths = Vec::with_capacity(data.parts.len() + 1);
    paths.push(canonical.clone());
    for part in &data.parts {
        let path = parent.join(&part.name);
        ordinary_file(&path).with_context(|| format!("PART_MISSING: {}", part.name))?;
        let resolved = fs::canonicalize(path)?;
        if resolved.parent() != Some(parent) { bail!("SPLIT_MANIFEST_INVALID: volume escapes group directory"); }
        paths.push(resolved);
    }
    Ok(paths)
}

/// Create numbered physical volumes alongside `archive`, keeping the source intact.
/// Returns all volumes followed by the JSON manifest; never replaces existing output.
pub fn write_parts(archive: &Path, part_bytes: u64) -> Result<Vec<PathBuf>> {
    if part_bytes < MIN_PART || part_bytes > i64::MAX as u64 {
        bail!("RESOURCE_LIMIT: partBytes must be at least 1 MiB and within platform limits");
    }
    ordinary_file(archive)?;
    let parent = archive.parent().ok_or_else(|| anyhow!("archive has no parent"))?;
    let name = archive.file_name().and_then(|n| n.to_str())
        .filter(|n| valid_name(n)).ok_or_else(|| anyhow!("invalid archive filename"))?;
    let total = archive.metadata()?.len();
    if total == 0 || total > i64::MAX as u64 {
        bail!("RESOURCE_LIMIT: empty or oversized archive");
    }
    let count = (total - 1) / part_bytes + 1;
    if count > MAX_PARTS as u64 {
        bail!("RESOURCE_LIMIT: too many volumes");
    }
    let mut names: Vec<String> = (1..=count as usize).map(|i| number_name(name, i)).collect();
    names.push(manifest_name(name));
    // Existing same-group names are never overwritten, even if malformed or unlisted.
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let candidate = entry.file_name().to_string_lossy().into_owned();
        if names.iter().any(|n| n == &candidate) {
            bail!("OUTPUT_CONFLICT: {}", entry.path().display());
        }
    }
    let mut id = [0u8; 16];
    getrandom::fill(&mut id)?;
    let stage = tempfile::Builder::new().prefix(".qesplit-").tempdir_in(parent)?;
    let mut source = BufReader::new(File::open(archive)?);
    let mut entire = Sha256::new();
    let mut parts = Vec::new();
    for index in 1..=count as usize {
        let part_name = number_name(name, index);
        let staged = stage.path().join(&part_name);
        let mut output = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(&staged)?);
        let mut part_hash = Sha256::new();
        let mut left = (total - part_bytes * (index as u64 - 1)).min(part_bytes);
        let bytes = left;
        let mut buffer = [0u8; 64 * 1024];
        while left > 0 {
            let chunk_size = left.min(buffer.len() as u64) as usize;
            let read = source.read(&mut buffer[..chunk_size])?;
            if read == 0 { bail!("ARCHIVE_CORRUPTED: source shortened while splitting"); }
            output.write_all(&buffer[..read])?;
            part_hash.update(&buffer[..read]);
            entire.update(&buffer[..read]);
            left -= read as u64;
        }
        output.flush()?;
        output.get_ref().sync_all()?;
        parts.push(Part { name: part_name, index, bytes, sha256: hex_digest(&part_hash.finalize()) });
    }
    if source.read(&mut [0u8; 1])? != 0 {
        bail!("ARCHIVE_CORRUPTED: source grew while splitting");
    }
    let manifest = Manifest {
        schema_version: 1, scheme: SCHEME.to_owned(), set_id: hex_digest(&id),
        archive_name: name.to_owned(), archive_format: format_for(archive)?, part_bytes,
        total_bytes: total, part_count: count as usize, parts, archive_sha256: hex_digest(&entire.finalize()),
    };
    let staged_manifest = stage.path().join(manifest_name(name));
    let mut f = OpenOptions::new().write(true).create_new(true).open(&staged_manifest)?;
    serde_json::to_writer_pretty(&mut f, &manifest)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    drop(f);
    // A hard link publishes each already-flushed staged file without replacing an existing path.
    // Roll back only our own successfully published links if any later publication fails.
    let mut published = Vec::new();
    for file_name in names {
        let destination = parent.join(&file_name);
        if let Err(error) = fs::hard_link(stage.path().join(&file_name), &destination) {
            for our_file in published.iter().rev() { let _ = fs::remove_file(our_file); }
            return Err(error).with_context(|| format!("OUTPUT_CONFLICT: publishing {}", destination.display()));
        }
        published.push(destination);
    }
    Ok(published)
}

/// Restore one validated volume group to an empty, caller-owned private staging directory.
/// No partially reconstructed archive survives an error.
pub fn restore(input: &Path, private_dir: &Path) -> Result<PathBuf> {
    ordinary_file(input)?;
    let manifest_path = manifest_for(input)
        .ok_or_else(|| anyhow!("SPLIT_MANIFEST_INVALID: accompanying manifest required"))?;
    let manifest = load_manifest(&manifest_path)?;
    let source_name = input.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let is_manifest = manifest_path.file_name().and_then(|n| n.to_str()) == Some(source_name);
    if !is_manifest && !manifest.parts.iter().any(|part| part.name == source_name) {
        bail!("SPLIT_MANIFEST_INVALID: selected volume not in manifest");
    }
    let parent = manifest_path.parent().ok_or_else(|| anyhow!("missing source directory"))?;
    let expected: HashSet<&str> = manifest.parts.iter().map(|part| part.name.as_str()).collect();
    let prefix = format!("{}.", manifest.archive_name);
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let filename = entry.file_name().to_string_lossy().into_owned();
        if let Some(suffix) = filename.strip_prefix(&prefix) {
            if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) && !expected.contains(filename.as_str()) {
                bail!("PART_DUPLICATE: unexpected numbered volume {filename}");
            }
        }
    }
    let selected: Vec<PathBuf> = manifest.parts.iter().map(|part| parent.join(&part.name)).collect();
    restore_selected_manifest(&manifest, &selected, private_dir)
}

/// Restore supplied cross-directory volumes only after validating the supplied manifest.
/// No source path is constructed from manifest contents; callers must supply every part in order.
pub(crate) fn restore_paths(manifest_physical: &Path, manifest_logical: &Path, parts: &[PathBuf], private_dir: &Path) -> Result<PathBuf> {
    let manifest = load_logical_manifest(manifest_physical, manifest_logical)?;
    if parts.len() != manifest.part_count { bail!("PART_MISSING: expected {} supplied volumes", manifest.part_count); }
    restore_selected_manifest(&manifest, parts, private_dir)
}

fn restore_selected_manifest(manifest: &Manifest, selected: &[PathBuf], private_dir: &Path) -> Result<PathBuf> {
    if !fs::symlink_metadata(private_dir)?.file_type().is_dir() || fs::read_dir(private_dir)?.next().is_some() {
        bail!("OUTPUT_CONFLICT: private staging directory must be real and empty");
    }
    let output_path = private_dir.join(&manifest.archive_name);
    // Create first: if a concurrent writer claims this path, do not delete their file.
    let output_file = OpenOptions::new().write(true).create_new(true).open(&output_path)?;
    let result = (|| -> Result<()> {
        let mut output = BufWriter::new(output_file);
        let mut entire = Sha256::new();
        let mut magic = Vec::with_capacity(6);
        let mut total = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        for (part, path) in manifest.parts.iter().zip(selected) {
            ordinary_file(path).with_context(|| format!("PART_MISSING: {}", part.name))?;
            let mut source = BufReader::new(File::open(&path)?);
            if source.get_ref().metadata()?.len() != part.bytes {
                bail!("PART_CORRUPTED: wrong volume length: {}", part.name);
            }
            let mut digest = Sha256::new();
            let mut left = part.bytes;
            while left > 0 {
                let chunk_size = left.min(buffer.len() as u64) as usize;
                let n = source.read(&mut buffer[..chunk_size])?;
                if n == 0 { bail!("PART_CORRUPTED: volume truncated: {}", part.name); }
                if magic.len() < 6 { magic.extend_from_slice(&buffer[..n.min(6 - magic.len())]); }
                digest.update(&buffer[..n]);
                entire.update(&buffer[..n]);
                output.write_all(&buffer[..n])?;
                left -= n as u64;
                total += n as u64;
            }
            if source.read(&mut buffer[..1])? != 0 || hex_digest(&digest.finalize()) != part.sha256 {
                bail!("PART_MIXED: volume differs from manifest: {}", part.name);
            }
        }
        if total != manifest.total_bytes || hex_digest(&entire.finalize()) != manifest.archive_sha256 {
            bail!("ARCHIVE_CORRUPTED: archive digest mismatch");
        }
        let found_format = if magic.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) { "7z" }
            else if magic.starts_with(b"PK\x03\x04") || magic.starts_with(b"PK\x05\x06") || magic.starts_with(b"PK\x07\x08") { "zip" }
            else { "unknown" };
        if found_format != manifest.archive_format { bail!("ARCHIVE_CORRUPTED: archive format mismatch"); }
        output.flush()?;
        output.get_ref().sync_all()?;
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(&output_path); }
    result?;
    Ok(output_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("sample.data");
        let mut data = b"PK\x03\x04".to_vec();
        data.extend((0..(2 * 1024 * 1024 + 419_430)).map(|i| (i % 251) as u8));
        fs::write(&archive, &data).unwrap();
        (dir, archive, data)
    }

    #[test]
    fn split_and_restore_from_each_volume_or_manifest() {
        let (_dir, archive, data) = fixture();
        let volumes = write_parts(&archive, MIN_PART).unwrap();
        assert_eq!(volumes.len(), 4);
        assert_eq!(fs::read(&archive).unwrap(), data);
        for input in volumes {
            let target = tempfile::tempdir().unwrap();
            let restored = restore(&input, target.path()).unwrap();
            assert_eq!(fs::read(restored).unwrap(), data);
        }
        assert!(write_parts(&archive, MIN_PART).is_err());
    }

    #[test]
    fn rejects_missing_tampered_extra_and_unsafe_manifest_without_output() {
        for defect in ["missing", "tamper", "extra", "traversal"] {
            let (_dir, archive, _data) = fixture();
            let volumes = write_parts(&archive, MIN_PART).unwrap();
            let manifest_path = volumes.last().unwrap();
            match defect {
                "missing" => fs::remove_file(&volumes[1]).unwrap(),
                "tamper" => {
                    let mut file = OpenOptions::new().write(true).open(&volumes[1]).unwrap();
                    file.write_all(b"different!").unwrap();
                }
                "extra" => { fs::write(archive.with_file_name("sample.data.004"), b"extra").unwrap(); }
                _ => {
                    let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(manifest_path).unwrap()).unwrap();
                    manifest["parts"][0]["name"] = serde_json::json!("../outside");
                    fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
                }
            }
            let target = tempfile::tempdir().unwrap();
            assert!(restore(manifest_path, target.path()).is_err(), "{defect}");
            assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0, "{defect}");
        }
    }

    #[test]
    fn rejects_bad_limits_and_staging_conflicts() {
        let (_dir, archive, _) = fixture();
        assert!(write_parts(&archive, MIN_PART - 1).is_err());
        let volume = write_parts(&archive, MIN_PART).unwrap().remove(0);
        let staging = tempfile::tempdir().unwrap();
        fs::write(staging.path().join("keep"), b"user data").unwrap();
        assert!(restore(&volume, staging.path()).is_err());
        assert_eq!(fs::read(staging.path().join("keep")).unwrap(), b"user data");
    }
}
