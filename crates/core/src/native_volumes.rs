//! Native multi-volume extraction, isolated from the byte-split manifest format.
use crate::{check_space, find_7zip, hide_window, is_link, safe_rel, ExtractError};
use anyhow::Result;
use std::{collections::HashSet, fs::{self, File, OpenOptions}, io::Read, path::{Path, PathBuf}, process::{Child, Command, Stdio}};
use walkdir::WalkDir;

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn safe_member(path: &Path) -> Result<PathBuf> {
    let rel = safe_rel(path).map_err(|_| ExtractError("VOLUME_UNSUPPORTED"))?;
    for component in rel.components() {
        let name = component.as_os_str().to_str().ok_or(ExtractError("VOLUME_UNSUPPORTED"))?;
        if name.chars().any(|c| c.is_control() || "<>\"|?*".contains(c)) {
            return Err(ExtractError("VOLUME_UNSUPPORTED").into());
        }
        let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
            || stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9') {
            return Err(ExtractError("VOLUME_UNSUPPORTED").into());
        }
    }
    Ok(rel)
}

fn volume_name(path: &Path) -> Result<String> {
    let name = path.file_name().and_then(|name| name.to_str()).ok_or(ExtractError("VOLUME_UNSUPPORTED"))?;
    let rel = safe_member(Path::new(name))?;
    if rel.components().count() != 1 { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
    let normalized = crate::volume::logical_name(name);
    safe_member(Path::new(&normalized))?;
    Ok(normalized)
}

fn first_volume(names: &[String]) -> Result<usize> {
    if names.len() < 2 { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
    let first = names[0].to_ascii_lowercase();
    let last = names.last().unwrap().to_ascii_lowercase();
    if let Some(prefix) = first.strip_suffix(".rar") {
        if let Some((base, part)) = prefix.rsplit_once(".part") {
            if part.starts_with('0') && part.len() > 8 { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
            if part.parse::<usize>().ok() == Some(1) && names.iter().enumerate().all(|(i, n)| {
                n.to_ascii_lowercase() == format!("{base}.part{:0width$}.rar", i + 1, width = part.len())
            }) { return Ok(0); }
        }
    }
    if last.ends_with(".rar") && names.iter().enumerate().all(|(i, n)| {
        i + 1 == names.len() || n.to_ascii_lowercase() == format!("{}.r{:02}", &last[..last.len() - 4], i)
    }) { return Ok(names.len() - 1); }
    if first.ends_with(".rar") && names.iter().enumerate().all(|(i, n)| {
        i == 0 || n.to_ascii_lowercase() == format!("{}.r{:02}", &first[..first.len() - 4], i - 1)
    }) { return Ok(0); }
    if last.ends_with(".zip") && names.iter().enumerate().all(|(i, n)| {
        i + 1 == names.len() || n.to_ascii_lowercase() == format!("{}.z{:02}", &last[..last.len() - 4], i + 1)
    }) { return Ok(names.len() - 1); }
    Err(ExtractError("VOLUME_UNSUPPORTED").into())
}

#[derive(Debug)]
struct Listed {
    path: PathBuf,
    size: u64,
}

// Parse 7-Zip's technical listing. The first block describes the input archive;
// subsequent blocks describe members. Reject unrecognised or linked entries.
fn listing(text: &str, entries: u64, bytes: u64) -> Result<Vec<Listed>> {
    let normalized = text.replace("\r\n", "\n");
    if normalized.lines().any(|line| line.trim() == "Encrypted = +") {
        return Err(ExtractError("VOLUME_UNSUPPORTED").into());
    }
    let (_, members) = normalized.split_once("----------").ok_or(ExtractError("VOLUME_UNSUPPORTED"))?;
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for block in members.split("\n\n") {
        let mut path = None;
        let mut size = None;
        let mut folder = false;
        for line in block.lines().map(str::trim_end) {
            if let Some(value) = line.strip_prefix("Path = ") { path = Some(value); }
            if let Some(value) = line.strip_prefix("Size = ") { size = value.trim().parse::<u64>().ok(); }
            if line == "Folder = +" { folder = true; }
            if line == "Encrypted = +" { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
            if line.starts_with("Symbolic Link = ") || line.starts_with("Hard Link = ")
                || line.starts_with("Reparse Point = ") { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
            if let Some(value) = line.strip_prefix("Attributes = ") {
                if value.split_whitespace().any(|part| part.starts_with('L') || part.starts_with('l')) { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
            }
        }
        let Some(name) = path else { continue; };
        let rel = safe_member(Path::new(name))?;
        if !seen.insert(rel.to_string_lossy().to_ascii_lowercase()) { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
        if folder { continue; }
        let size = size.ok_or(ExtractError("VOLUME_UNSUPPORTED"))?;
        total = total.checked_add(size).ok_or(ExtractError("RESOURCE_LIMIT"))?;
        if total > bytes || result.len() as u64 >= entries { return Err(ExtractError("RESOURCE_LIMIT").into()); }
        result.push(Listed { path: rel, size });
    }
    if result.is_empty() { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
    Ok(result)
}

/// Extract a validated native multi-volume group into a caller-owned staging directory.
/// Source files are copied, never moved or combined; encrypted groups fail closed.
pub(crate) fn unpack(
    paths: &[PathBuf], names: &[PathBuf], stage: &Path, password: Option<&str>,
    remaining_bytes: u64, remaining_entries: u64,
) -> Result<(Vec<(PathBuf, PathBuf)>, u64, bool)> {
    if password.is_some_and(|secret| !secret.is_empty()) { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
    if paths.len() != names.len() || paths.len() > 256 { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
    let names: Vec<_> = names.iter().map(|name| volume_name(name)).collect::<Result<_>>()?;
    let start = first_volume(&names)?;
    let mut seen = HashSet::new();
    let input = stage.join("volumes");
    let output = stage.join("extracted");
    fs::create_dir(&input)?;
    fs::create_dir(&output)?;
    let mut total_inputs = 0u64;
    for (path, name) in paths.iter().zip(&names) {
        if !seen.insert(name.to_ascii_lowercase()) { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() || is_link(&meta) { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
        total_inputs = total_inputs.checked_add(meta.len()).ok_or(ExtractError("RESOURCE_LIMIT"))?;
    }
    check_space(stage, total_inputs, true)?;
    for (path, name) in paths.iter().zip(&names) {
        let mut source = File::open(path)?;
        let before = source.metadata()?;
        let mut target = OpenOptions::new().write(true).create_new(true).open(input.join(name))?;
        let written = std::io::copy(&mut source.by_ref().take(before.len().saturating_add(1)), &mut target)?;
        let after = source.metadata()?;
        if written != before.len() || after.len() != before.len() || after.modified().ok() != before.modified().ok() {
            return Err(ExtractError("VOLUME_INCOMPLETE").into());
        }
    }
    let engine = find_7zip().ok_or(ExtractError("ENGINE_MISSING"))?;
    let archive = input.join(&names[start]);
    let mut list = Command::new(&engine);
    list.arg("l").arg("-slt").arg("-sccUTF-8").arg(&archive)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    hide_window(&mut list);
    let mut child = OwnedChild(list.spawn()?);
    let mut listed = Vec::new();
    let read_result = child.0.stdout.take().ok_or(ExtractError("VOLUME_UNSUPPORTED"))?
        .take(16 * 1024 * 1024 + 1).read_to_end(&mut listed);
    if read_result.is_err() || listed.len() > 16 * 1024 * 1024 {
        return Err(ExtractError("VOLUME_UNSUPPORTED").into());
    }
    if !child.0.wait()?.success() { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
    let expected = listing(&String::from_utf8(listed).map_err(|_| ExtractError("VOLUME_UNSUPPORTED"))?, remaining_entries, remaining_bytes)?;
    let declared = expected.iter().try_fold(0u64, |total, entry| total.checked_add(entry.size)).ok_or(ExtractError("RESOURCE_LIMIT"))?;
    check_space(stage, declared, true)?;
    let mut command = Command::new(&engine);
    let mut out_arg = std::ffi::OsString::from("-o");
    out_arg.push(output.as_os_str());
    command.arg("x").arg("-y").arg("-sccUTF-8").arg(out_arg).arg(&archive)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    hide_window(&mut command);
    let mut child = OwnedChild(command.spawn()?);
    loop {
        match child.0.try_wait()? {
            Some(status) if status.success() => break,
            Some(_) => return Err(ExtractError("VOLUME_UNSUPPORTED").into()),
            None => {
                let mut written = 0u64;
                let mut count = 0u64;
                for entry in WalkDir::new(&output).follow_links(false) {
                    let entry = entry?;
                    let meta = fs::symlink_metadata(entry.path())?;
                    if is_link(&meta) || !(meta.is_dir() || meta.is_file()) {
                        return Err(ExtractError("VOLUME_UNSUPPORTED").into());
                    }
                    if meta.is_file() {
                        count += 1;
                        written = written.saturating_add(meta.len());
                    }
                    if count > remaining_entries || written > remaining_bytes {
                        return Err(ExtractError("RESOURCE_LIMIT").into());
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    let mut actual = std::collections::HashMap::new();
    for entry in WalkDir::new(&output).follow_links(false) {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if is_link(&meta) || !(meta.is_dir() || meta.is_file()) { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
        if meta.is_file() {
            let relative = safe_member(entry.path().strip_prefix(&output)?)?;
            let key = relative.to_string_lossy().to_ascii_lowercase();
            if actual.insert(key, (entry.path().to_owned(), meta.len())).is_some() { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
        }
    }
    if actual.len() != expected.len() { return Err(ExtractError("VOLUME_UNSUPPORTED").into()); }
    let mut result = Vec::with_capacity(expected.len());
    let mut total = 0u64;
    for listed in expected {
        let key = listed.path.to_string_lossy().to_ascii_lowercase();
        let (file, size) = actual.remove(&key).ok_or(ExtractError("VOLUME_UNSUPPORTED"))?;
        if size != listed.size { return Err(ExtractError("ARCHIVE_CORRUPTED").into()); }
        total = total.checked_add(size).ok_or(ExtractError("RESOURCE_LIMIT"))?;
        result.push((file, listed.path));
    }
    Ok((result, total, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_native_groups() {
        assert_eq!(first_volume(&["a.part1.rar".into(), "a.part2.rar".into()]).unwrap(), 0);
        assert_eq!(first_volume(&["a.part01.rar".into(), "a.part02.rar".into()]).unwrap(), 0);
        assert_eq!(first_volume(&["a.rar".into(), "a.r00".into()]).unwrap(), 0);
        assert_eq!(first_volume(&["a.r00".into(), "a.rar".into()]).unwrap(), 1);
        assert_eq!(first_volume(&["a.z01".into(), "a.z02".into(), "a.zip".into()]).unwrap(), 2);
        assert!(first_volume(&["a.part1.rar".into(), "a.part3.rar".into()]).is_err());
        assert!(first_volume(&["a.z01".into(), "a.z03".into(), "a.zip".into()]).is_err());
    }
    #[test]
    fn rejects_unsafe_listing() {
        assert!(listing("header\n----------\nPath = ../escape\nSize = 1\n", 3, 100).is_err());
        assert!(listing("header\n----------\nPath = safe.txt\nSize = 101\n", 3, 100).is_err());
        assert!(listing("header\n----------\nPath = safe.txt\nSize = 1\nSymbolic Link = other\n", 3, 100).is_err());
        assert!(listing("header\n----------\nPath = safe.txt\nSize = 1\nEncrypted = +\n", 3, 100).is_err());
        assert!(listing("header\n----------\nPath = CON.txt\nSize = 1\n", 3, 100).is_err());
        assert!(listing("header\n----------\nPath = nested/COM1.txt\nSize = 1\n", 3, 100).is_err());
    }
}
