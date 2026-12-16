pub mod organize;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};
use walkdir::WalkDir;
use zip::ZipArchive;

const RESULT_MARKER: &str = ".quickextract-result";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    pub max_bytes: u64,
    pub max_entries: u64,
    pub max_depth: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 10 * 1024 * 1024 * 1024,
            max_entries: 100_000,
            max_depth: 8,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Media {
    #[default]
    All,
    Image,
    Video,
}
fn default_true() -> bool {
    true
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub input: PathBuf,
    pub output: PathBuf,
    pub password: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub media: Media,
    #[serde(default = "default_true")]
    pub keep_other: bool,
    #[serde(default)]
    pub delete_source: bool,
    #[serde(default)]
    pub engine: Option<String>,
    /// Optional lower bound for trying to unpack an extracted inner file.
    /// Zero/absent preserves the original recursive behavior.
    #[serde(default)]
    pub nested_min_bytes: u64,
    #[serde(default)]
    pub compact_dirs: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Report {
    pub entries: u64,
    pub bytes: u64,
    pub outputs: Vec<String>,
    pub archive_count: u64,
    pub source_count: u64,
    pub skipped: u64,
    pub threshold_skipped: u64,
    pub filtered: u64,
    pub engine: String,
    pub result_root: String,
    pub outcome: String,
    pub message: String,
    pub failures: u64,
    pub password_verified: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    SevenZip,
    Rar,
}

fn safe_rel(p: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => {
                let s = s.to_string_lossy();
                if s.is_empty()
                    || s == "."
                    || s == ".."
                    || s.contains(':')
                    || s.ends_with(' ')
                    || s.ends_with('.')
                {
                    return Err(anyhow!("unsafe archive path"));
                }
                if ["CON", "PRN", "AUX", "NUL"]
                    .iter()
                    .any(|x| s.eq_ignore_ascii_case(x))
                {
                    return Err(anyhow!("reserved filename"));
                }
                out.push(s.as_ref())
            }
            Component::CurDir => {}
            _ => return Err(anyhow!("absolute or parent archive path")),
        }
    }
    if out.as_os_str().is_empty() {
        Err(anyhow!("empty archive path"))
    } else {
        Ok(out)
    }
}

fn is_media_header(bytes: &[u8], media: &Media) -> bool {
    let image = [
        b"GIF89a".as_slice(),
        b"GIF87a",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"II*\0",
        b"MM\0*",
        b"BM",
    ]
    .iter()
    .any(|magic| bytes.starts_with(magic))
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"));
    let video = (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"AVI "))
        || (bytes.get(4..8) == Some(b"ftyp")
            && matches!(
                bytes.get(8..12),
                Some(b"isom" | b"mp41" | b"mp42" | b"qt  " | b"avc1")
            ))
        || bytes.starts_with(b"\x1a\x45\xdf\xa3")
        || bytes.starts_with(b"FLV");
    match media {
        Media::All => image || video,
        Media::Image => image,
        Media::Video => video,
    }
}

fn media_ok(path: &Path, media: &Media) -> Result<bool> {
    let mut bytes = Vec::new();
    File::open(path)?.take(64).read_to_end(&mut bytes)?;
    Ok(is_media_header(&bytes, media))
}

#[cfg(test)]
fn archive_kind_from_head(head: &[u8]) -> Option<ArchiveKind> {
    if head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"PK\x07\x08")
    {
        Some(ArchiveKind::Zip)
    } else if head.starts_with(b"7z\xbc\xaf'\x1c") {
        Some(ArchiveKind::SevenZip)
    } else if head.starts_with(b"Rar!\x1a\x07\x00") || head.starts_with(b"Rar!\x1a\x07\x01\x00") {
        Some(ArchiveKind::Rar)
    } else {
        None
    }
}

/// Only scan a bounded prefix; 7z's 32-byte signature header carries its own CRC.
fn prefix_archive_kind(bytes: &[u8]) -> Option<(ArchiveKind, usize)> {
    for offset in 0..bytes.len().min(65536) {
        let tail = &bytes[offset..];
        if tail.starts_with(b"7z\xbc\xaf'\x1c") && tail.len() >= 32 {
            let stored = u32::from_le_bytes(tail[8..12].try_into().ok()?);
            if tail[6] == 0 && crc32fast::hash(&tail[12..32]) == stored {
                return Some((ArchiveKind::SevenZip, offset));
            }
        }
        if tail.starts_with(b"Rar!\x1a\x07\x01\x00") && tail.len() >= 16 {
            return Some((ArchiveKind::Rar, offset));
        }
        if tail.starts_with(b"Rar!\x1a\x07\x00") && tail.len() >= 7 {
            return Some((ArchiveKind::Rar, offset));
        }
    }
    None
}

fn detect_archive(path: &Path) -> Result<Option<ArchiveKind>> {
    let file =
        File::open(path).with_context(|| format!("open archive candidate {}", path.display()))?;
    let mut head = Vec::new();
    file.take(65536 + 32)
        .read_to_end(&mut head)
        .with_context(|| format!("read archive candidate {}", path.display()))?;
    if let Some((kind, _)) = prefix_archive_kind(&head) {
        return Ok(Some(kind));
    }
    // A ZIP may be self-extracting: validate its central directory, including
    // any offset-prefixed ZIP, rather than trusting a stray PK byte sequence.
    Ok(ZipArchive::new(File::open(path)?)
        .ok()
        .map(|_| ArchiveKind::Zip))
}

fn output_io_error(action: &str, path: &Path, error: std::io::Error) -> anyhow::Error {
    if error.raw_os_error() == Some(5) {
        anyhow!(
            "{action} {}: {error}。没有写入权限，请选择其他可写的输出目录。",
            path.display()
        )
    } else {
        anyhow!("{action} {}: {error}", path.display())
    }
}

fn create_result_marker(root: &Path) -> Result<()> {
    let marker = root.join(RESULT_MARKER);
    // create_new avoids truncating a marker already in use by another run.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(&marker)
                .map_err(|error| output_io_error("检查结果标记", &marker, error))?;
            if metadata.is_file() && !is_link(&metadata) {
                Ok(())
            } else {
                Err(anyhow!("结果标记不是普通文件: {}", marker.display()))
            }
        }
        Err(error) => Err(output_io_error("创建结果标记", &marker, error)),
    }
}

fn checked_directory(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !parent.is_dir() {
            checked_directory(parent)?;
        }
    }
    fs::create_dir_all(path).map_err(|error| output_io_error("创建输出目录", path, error))?;
    for component in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = fs::symlink_metadata(component)
            .map_err(|error| output_io_error("检查输出目录", component, error))?;
        if is_link(&metadata) {
            return Err(anyhow!(
                "输出目录包含链接或重解析点: {}",
                component.display()
            ));
        }
    }
    Ok(())
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn resolved_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    while !existing.exists() {
        missing.push(
            existing
                .file_name()
                .ok_or_else(|| anyhow!("invalid path"))?
                .to_os_string(),
        );
        existing = existing.parent().ok_or_else(|| anyhow!("invalid path"))?;
    }
    let mut resolved = fs::canonicalize(existing)?;
    for part in missing.iter().rev() {
        resolved.push(part);
    }
    let original = resolved.to_string_lossy();
    if let Some(stripped) = original.strip_prefix(r"\\?\") {
        Ok(PathBuf::from(stripped))
    } else {
        Ok(resolved)
    }
}

fn is_result_marker_dir(path: &Path) -> bool {
    path.is_dir() && path.join(RESULT_MARKER).is_file()
}

fn choose_equal_result_root(output_root: &Path) -> PathBuf {
    for index in 0..1000u32 {
        let name = if index == 0 {
            "解压结果".to_string()
        } else {
            format!("解压结果_{}", index + 1)
        };
        let candidate = output_root.join(name);
        if !candidate.exists()
            || (candidate.is_dir()
                && (candidate.join(RESULT_MARKER).is_file()
                    || fs::read_dir(&candidate)
                        .map(|mut entries| entries.next().is_none())
                        .unwrap_or(false)))
        {
            return candidate;
        }
    }
    output_root.join("解压结果")
}

fn branch_destination(base: &Path, rel: &Path) -> Result<PathBuf> {
    let desired = base.join(rel);
    if !desired.exists() || desired.is_dir() {
        return Ok(desired);
    }
    let parent = desired.parent().unwrap_or(base);
    let name = desired
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| anyhow!("invalid destination name"))?;
    for index in 0..1000u32 {
        let suffix = if index == 0 {
            "_解压结果".to_string()
        } else {
            format!("_解压结果_{}", index + 1)
        };
        let candidate = parent.join(format!("{name}{suffix}"));
        if !candidate.exists() || candidate.is_dir() {
            return Ok(candidate);
        }
    }
    Err(anyhow!(
        "cannot allocate unique output directory for {name}"
    ))
}

fn find_7zip() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("QUICKEXTRACT_7ZIP") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            candidates.push(directory.join("7zip").join("7z.exe"));
            candidates.push(directory.join("7z.exe"));
            candidates.push(
                directory
                    .join("..")
                    .join("..")
                    .join("third_party")
                    .join("7zip")
                    .join("7z.exe"),
            );
        }
    }
    if let Ok(directory) = std::env::current_dir() {
        candidates.push(directory.join("third_party").join("7zip").join("7z.exe"));
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(variable) {
            candidates.push(PathBuf::from(root).join("7-Zip").join("7z.exe"));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
}

fn process_extracted_file(
    staged: &Path,
    out: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
) -> Result<()> {
    let size = fs::metadata(staged)?.len();
    let probe = req.nested_min_bytes == 0 || size >= req.nested_min_bytes;
    let kind = if probe { detect_archive(staged)? } else { None };
    if !probe {
        report.threshold_skipped += 1;
    }
    if kind.is_some() {
        if out.exists() && !out.is_dir() && !req.overwrite {
            report.skipped += 1;
            return Ok(());
        }
        if out.exists() && !out.is_dir() && req.overwrite {
            let metadata = fs::symlink_metadata(out)?;
            if is_link(&metadata) || !metadata.is_file() {
                return Err(anyhow!("unsafe existing destination: {}", out.display()));
            }
            fs::remove_file(out)?;
        }
        extract_archive(staged, out, req, depth + 1, report)?;
    } else {
        if !req.keep_other && !media_ok(staged, &req.media)? {
            report.filtered += 1;
            report.skipped += 1;
            return Ok(());
        }
        if out.exists() && !req.overwrite {
            report.skipped += 1;
            return Ok(());
        }
        if let Some(parent) = out.parent() {
            checked_directory(parent)?;
        }
        if out.exists() {
            let metadata = fs::symlink_metadata(out)?;
            if is_link(&metadata) || !metadata.is_file() {
                return Err(anyhow!("unsafe existing destination: {}", out.display()));
            }
            fs::remove_file(out)?;
        }
        fs::rename(staged, out)?;
        report.entries += 1;
        report.outputs.push(out.to_string_lossy().into_owned());
    }
    Ok(())
}

fn extract_zip_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
) -> Result<()> {
    if depth >= req.limits.max_depth {
        return Err(anyhow!("maximum archive depth exceeded"));
    }
    checked_directory(dest)?;
    let mut archive = ZipArchive::new(File::open(src)?)?;
    report.archive_count += 1;
    let stage = tempfile::Builder::new()
        .prefix(".quickextract-")
        .tempdir_in(dest)?;
    let mut staged_files = Vec::new();
    for index in 0..archive.len() {
        if report.entries >= req.limits.max_entries {
            return Err(anyhow!("maximum entries exceeded"));
        }
        let mut entry = match &req.password {
            Some(password) if !password.is_empty() => archive
                .by_index_decrypt(index, password.as_bytes())
                .map_err(|error| anyhow!("decrypt entry: {error}"))?,
            _ => archive.by_index(index)?,
        };
        let rel = safe_rel(Path::new(entry.name()))?;
        if entry.is_dir() {
            checked_directory(&dest.join(rel))?;
            continue;
        }
        let encrypted = entry.encrypted();
        let staged = stage.path().join(format!("{index}.part"));
        let mut writer = File::create(&staged)?;
        let mut buffer = [0u8; 65536];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            report.bytes = report
                .bytes
                .checked_add(read as u64)
                .ok_or_else(|| anyhow!("byte limit overflow"))?;
            if report.bytes > req.limits.max_bytes {
                return Err(anyhow!("maximum output bytes exceeded"));
            }
            writer.write_all(&buffer[..read])?;
        }
        drop(writer);
        if encrypted {
            report.password_verified = true;
        }
        staged_files.push((staged, rel));
    }
    deliver_staged_files(&staged_files, dest, req, depth, report)
}

fn deliver_staged_files(
    files: &[(PathBuf, PathBuf)],
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
) -> Result<()> {
    for (staged, rel) in files {
        let out = dest.join(rel);
        if let Some(parent) = out.parent() {
            checked_directory(parent)?;
        }
        process_extracted_file(staged, &out, req, depth, report)?;
    }
    Ok(())
}

fn extract_7zip_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
) -> Result<()> {
    if depth >= req.limits.max_depth {
        return Err(anyhow!("maximum archive depth exceeded"));
    }
    checked_directory(dest)?;
    let engine = find_7zip().ok_or_else(|| {
        anyhow!("7z/RAR engine (7z.exe) is unavailable. Install 7-Zip or place it under 7zip/ next to the worker.")
    })?;
    let stage = tempfile::Builder::new()
        .prefix(".quickextract-7z-")
        .tempdir_in(dest)?;
    let extraction_root = stage.path().join("extract");
    fs::create_dir_all(&extraction_root)?;
    let mut command = Command::new(&engine);
    command.arg("x").arg("-y").arg("-sccUTF-8");
    let mut output_arg = OsString::from("-o");
    output_arg.push(extraction_root.as_os_str());
    command.arg(output_arg);
    if let Some(password) = req.password.as_ref().filter(|value| !value.is_empty()) {
        let mut password_arg = OsString::from("-p");
        password_arg.push(password);
        command.arg(password_arg);
    }
    // 7-Zip accepts some prefixed archives, but a temporary prefix-free copy
    // is reliable for 7z while avoiding any modification of the source.
    let mut header = vec![0u8; 65536 + 32];
    let read = File::open(src)?.read(&mut header)?;
    let prefix = prefix_archive_kind(&header[..read])
        .filter(|(kind, _)| *kind == ArchiveKind::SevenZip)
        .map(|(_, offset)| offset)
        .unwrap_or(0);
    let stripped = stage.path().join("input.7z");
    let engine_input = if prefix > 0 {
        let mut source = File::open(src)?;
        source.seek(SeekFrom::Start(prefix as u64))?;
        std::io::copy(&mut source, &mut File::create(&stripped)?)?;
        &stripped
    } else {
        src
    };
    command.arg(engine_input);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut command);
    let output = command
        .output()
        .map_err(|error| anyhow!("failed to start 7z engine: {error}"))?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}");
        let tail: Vec<&str> = combined
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let mut detail = tail
            .iter()
            .rev()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        if let Some(password) = req.password.as_ref().filter(|s| !s.is_empty()) {
            detail = detail.replace(password, "[redacted]");
        }
        return Err(anyhow!(
            "7z engine could not extract {} (exit {}): {}",
            src.display(),
            output.status.code().unwrap_or(-1),
            detail
        ));
    }
    report.archive_count += 1;
    report.engine = "rust-zip+7zip".into();
    let files: Vec<PathBuf> = WalkDir::new(&extraction_root)
        .follow_links(false)
        .into_iter()
        .map(|entry| entry.map(|entry| entry.into_path()))
        .collect::<std::result::Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|path| path.is_file())
        .collect();
    let mut staged_files = Vec::new();
    for staged in files {
        let size = fs::metadata(&staged)?.len();
        report.bytes = report
            .bytes
            .checked_add(size)
            .ok_or_else(|| anyhow!("byte limit overflow"))?;
        if report.bytes > req.limits.max_bytes {
            return Err(anyhow!("maximum output bytes exceeded"));
        }
        let relative = staged
            .strip_prefix(&extraction_root)
            .map_err(|_| anyhow!("invalid extracted path"))?;
        let rel = safe_rel(relative)?;
        staged_files.push((staged, rel));
    }
    if req.password.as_ref().is_some_and(|value| !value.is_empty()) {
        // `-p` succeeds on plain archives, too. The 7z listing includes
        // "Encrypted = +" only when an entry actually requires a password.
        let mut listing = Command::new(&engine);
        listing.arg("l").arg("-slt");
        if let Some(password) = req.password.as_ref().filter(|value| !value.is_empty()) {
            let mut password_arg = OsString::from("-p");
            password_arg.push(password);
            listing.arg(password_arg);
        }
        listing.arg(engine_input);
        listing
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        hide_window(&mut listing);
        if let Ok(detail) = listing.output() {
            if detail.status.success()
                && String::from_utf8_lossy(&detail.stdout)
                    .lines()
                    .any(|line| line.trim() == "Encrypted = +")
            {
                report.password_verified = true;
            }
        }
    }
    deliver_staged_files(&staged_files, dest, req, depth, report)
}

fn extract_compact_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    report: &mut Report,
) -> Result<()> {
    let base = dest
        .parent()
        .ok_or_else(|| anyhow!("missing result directory"))?;
    checked_directory(base)?;
    let stage = tempfile::Builder::new()
        .prefix(".quickextract-compact-")
        .tempdir_in(base)?;
    let stage_dest = stage.path().join("result");
    let mut staged_report = Report {
        bytes: report.bytes,
        entries: report.entries,
        ..Default::default()
    };
    extract_archive(src, &stage_dest, req, 0, &mut staged_report)?;
    let files: Vec<PathBuf> = staged_report
        .outputs
        .iter()
        .map(|file| {
            Path::new(file)
                .strip_prefix(&stage_dest)
                .map(Path::to_path_buf)
        })
        .collect::<std::result::Result<_, _>>()?;
    let targets = organize::compact_paths(&files, false);
    let mut reserved = std::collections::HashSet::new();
    let mut moves = Vec::new();
    for (source_rel, target_rel) in files.iter().zip(targets) {
        let target_rel = if reserved.insert(target_rel.clone()) {
            target_rel
        } else {
            source_rel.clone()
        };
        let source = stage_dest.join(source_rel);
        let output = dest.join(target_rel);
        if output.exists() && !req.overwrite {
            report.skipped += 1;
            continue;
        }
        if let Some(parent) = output.parent() {
            checked_directory(parent)?;
        }
        if output.exists() {
            let metadata = fs::symlink_metadata(&output)?;
            if !metadata.is_file() || is_link(&metadata) {
                return Err(anyhow!(
                    "destination is not a regular file: {}",
                    output.display()
                ));
            }
        }
        moves.push((source, output));
    }
    for (source, output) in moves {
        if output.exists() {
            fs::remove_file(&output)?;
        }
        fs::rename(&source, &output).with_context(|| {
            format!(
                "move compacted file {} to {}",
                source.display(),
                output.display()
            )
        })?;
        report.outputs.push(output.to_string_lossy().into_owned());
        report.entries += 1;
    }
    report.bytes = staged_report.bytes;
    report.archive_count += staged_report.archive_count;
    report.skipped += staged_report.skipped;
    report.filtered += staged_report.filtered;
    report.threshold_skipped += staged_report.threshold_skipped;
    report.password_verified |= staged_report.password_verified;
    if staged_report.engine == "rust-zip+7zip" {
        report.engine = staged_report.engine;
    }
    Ok(())
}

fn extract_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
) -> Result<()> {
    let kind = detect_archive(src)?
        .ok_or_else(|| anyhow!("not a supported archive: {}", src.display()))?;
    match kind {
        ArchiveKind::Zip => extract_zip_archive(src, dest, req, depth, report),
        ArchiveKind::SevenZip | ArchiveKind::Rar => {
            extract_7zip_archive(src, dest, req, depth, report)
        }
    }
}

pub fn extract(req: &Request) -> Result<Report> {
    if !req.input.exists() {
        return Err(anyhow!("input does not exist: {}", req.input.display()));
    }
    if !req.input.is_file() && !req.input.is_dir() {
        return Err(anyhow!(
            "input is not a regular file or directory: {}",
            req.input.display()
        ));
    }
    let input_canonical = resolved_path(&req.input)?;
    let input_metadata = fs::symlink_metadata(&req.input)?;
    if is_link(&input_metadata) {
        return Err(anyhow!(
            "input is a link or reparse point: {}",
            req.input.display()
        ));
    }
    let output_absolute = resolved_path(&req.output)?;
    if output_absolute.is_file() {
        return Err(anyhow!("output must be a directory"));
    }
    let equal_paths = input_canonical == output_absolute;
    let output_inside_input = output_absolute.starts_with(&input_canonical);
    // Select the result path without writing: an empty input must not create
    // directories or markers, especially when input and output are identical.
    let result_root = if equal_paths {
        choose_equal_result_root(&output_absolute)
    } else {
        output_absolute.clone()
    };
    let input_is_dir = input_canonical.is_dir();
    let skip_result_root = if output_inside_input {
        Some(result_root.clone())
    } else {
        None
    };
    let sources: Vec<PathBuf> = if input_is_dir {
        let mut found = Vec::new();
        for entry in WalkDir::new(&input_canonical)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if let Some(root) = skip_result_root.as_ref() {
                    if entry.path().starts_with(root) {
                        return false;
                    }
                }
                !entry.file_type().is_dir() || !is_result_marker_dir(entry.path())
            })
        {
            let entry = entry.with_context(|| format!("scan {}", input_canonical.display()))?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(path)
                .with_context(|| format!("inspect source {}", path.display()))?;
            if is_link(&metadata) {
                continue;
            }
            if metadata.is_file() && detect_archive(path)?.is_some() {
                found.push(path.to_path_buf());
            }
        }
        found
    } else {
        if detect_archive(&input_canonical)?.is_none() {
            return Err(anyhow!("input is not a supported archive"));
        }
        vec![input_canonical.clone()]
    };
    if !sources.is_empty() {
        checked_directory(&output_absolute)
            .with_context(|| format!("prepare output directory {}", output_absolute.display()))?;
        if equal_paths {
            checked_directory(&result_root)
                .with_context(|| format!("prepare result directory {}", result_root.display()))?;
            create_result_marker(&result_root)?;
        }
    }
    let mut report = Report {
        engine: "rust-zip".into(),
        result_root: result_root.to_string_lossy().into_owned(),
        source_count: sources.len() as u64,
        ..Default::default()
    };
    let mut first_failure = None;
    let mut sources_to_delete = Vec::new();
    for src in sources {
        let rel = if input_is_dir {
            src.strip_prefix(&input_canonical)
                .map_err(|_| anyhow!("source path error"))?
                .to_path_buf()
        } else {
            src.file_name()
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("invalid source"))?
        };
        let dest = branch_destination(&result_root, &rel)?;
        if output_inside_input && !equal_paths {
            checked_directory(&dest)?;
            create_result_marker(&dest)?;
        }
        let before = fs::metadata(&src)?;
        let before_len = before.len();
        let before_time = before.modified().ok();
        let skipped_before = report.skipped;
        let outputs_before = report.outputs.len();
        let operation = if req.compact_dirs {
            extract_compact_archive(&src, &dest, req, &mut report)
        } else {
            extract_archive(&src, &dest, req, 0, &mut report)
        };
        if let Err(error) =
            operation.with_context(|| format!("extract {} into {}", src.display(), dest.display()))
        {
            report.failures += 1;
            if first_failure.is_none() {
                first_failure = Some(error);
            }
            continue;
        }
        let unchanged = fs::metadata(&src)
            .map(|metadata| metadata.len() == before_len && metadata.modified().ok() == before_time)
            .unwrap_or(false);
        if req.delete_source
            && report.skipped == skipped_before
            && report.outputs.len() > outputs_before
            && unchanged
        {
            sources_to_delete.push(src);
        }
    }
    if report.failures > 0 && report.outputs.is_empty() {
        return Err(first_failure.unwrap_or_else(|| anyhow!("all archives failed")));
    }
    let (outcome, message) = if report.failures > 0 {
        (
            "partial",
            format!(
                "部分完成：{} 个归档失败，{} 个文件已输出",
                report.failures,
                report.outputs.len()
            ),
        )
    } else if report.source_count == 0 {
        ("no_archives", "未找到可解压的归档文件".to_string())
    } else if report.outputs.is_empty() && report.filtered > 0 && report.filtered == report.skipped
    {
        ("filtered", "归档内容被筛选条件排除，没有新文件".to_string())
    } else if report.outputs.is_empty() && report.skipped > 0 {
        ("skipped", "文件已经存在或被筛选，没有新文件".to_string())
    } else if report.outputs.is_empty() {
        ("filtered", "归档没有可输出的文件".to_string())
    } else {
        (
            "completed",
            format!("解压完成：{} 个文件", report.outputs.len()),
        )
    };
    report.outcome = outcome.into();
    report.message = message;
    // A later output-path failure must never delete an earlier successful source.
    // Be conservative on partial completion: retain every source when any
    // extraction failed, regardless of which archive triggered the failure.
    if report.failures == 0 {
        for source in sources_to_delete {
            fs::remove_file(&source).with_context(|| {
                format!("delete successfully extracted source {}", source.display())
            })?;
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn request(input: &Path, output: &Path) -> Request {
        Request {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            password: None,
            overwrite: false,
            limits: Limits::default(),
            media: Media::Image,
            keep_other: true,
            delete_source: false,
            engine: Some("auto".into()),
            nested_min_bytes: 0,
            compact_dirs: false,
        }
    }

    #[test]
    fn empty_same_path_does_not_create_result_directory() {
        let temp = tempfile::tempdir().unwrap();
        let report = extract(&request(temp.path(), temp.path())).unwrap();
        assert_eq!(report.outcome, "no_archives");
        assert_eq!(report.source_count, 0);
        assert!(!temp.path().join("解压结果").exists());
        assert!(fs::read_dir(temp.path()).unwrap().next().is_none());
    }

    #[test]
    fn no_archives_does_not_create_separate_output() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("plain.txt"), b"not an archive").unwrap();
        let report = extract(&request(&input, &output)).unwrap();
        assert_eq!(report.outcome, "no_archives");
        assert!(!output.exists());
    }

    #[test]
    fn old_result_marker_excludes_archive_without_creating_new_result() {
        let temp = tempfile::tempdir().unwrap();
        let old_result = temp.path().join("解压结果");
        fs::create_dir(&old_result).unwrap();
        fs::write(old_result.join(RESULT_MARKER), b"preserve").unwrap();
        let file = File::create(old_result.join("old.zip")).unwrap();
        let mut archive = zip::ZipWriter::new(file);
        archive
            .start_file("image.png", SimpleFileOptions::default())
            .unwrap();
        archive.write_all(b"GIF89a-image").unwrap();
        archive.finish().unwrap();
        let report = extract(&request(temp.path(), temp.path())).unwrap();
        assert_eq!(report.outcome, "no_archives");
        assert!(!old_result.join("old.zip/image.png").exists());
        assert_eq!(
            fs::read(old_result.join(RESULT_MARKER)).unwrap(),
            b"preserve"
        );
    }

    #[test]
    fn output_access_denied_names_operation_and_path() {
        let path = Path::new("E:/example/output");
        let error = output_io_error("创建输出目录", path, std::io::Error::from_raw_os_error(5));
        let text = error.to_string();
        assert!(text.contains("创建输出目录"));
        assert!(text.contains("E:/example/output") || text.contains("E:\\example\\output"));
        assert!(text.contains("请选择其他可写的输出目录"));
    }

    #[test]
    fn existing_result_marker_is_not_truncated() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join(RESULT_MARKER);
        fs::write(&marker, b"preserve").unwrap();
        create_result_marker(temp.path()).unwrap();
        assert_eq!(fs::read(marker).unwrap(), b"preserve");
    }

    #[test]
    fn rejects_unsafe_paths() {
        assert!(safe_rel(Path::new("../x")).is_err());
        assert!(safe_rel(Path::new("C:/x")).is_err());
        assert!(safe_rel(Path::new("CON")).is_err());
    }

    #[test]
    fn recognizes_archive_signatures() {
        assert_eq!(
            archive_kind_from_head(b"PK\x03\x04"),
            Some(ArchiveKind::Zip)
        );
        assert_eq!(
            archive_kind_from_head(b"7z\xbc\xaf'\x1c"),
            Some(ArchiveKind::SevenZip)
        );
        assert_eq!(
            archive_kind_from_head(b"Rar!\x1a\x07\x01\x00"),
            Some(ArchiveKind::Rar)
        );
        assert_eq!(archive_kind_from_head(b"plain text"), None);
    }

    #[test]
    fn recognizes_media_by_content_not_extension() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let file = File::create(input.join("disguised.mp4")).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("photo.jpg", options).unwrap();
        zip.write_all(b"not an image").unwrap();
        zip.start_file("nested/picture.mp4", options).unwrap();
        zip.write_all(b"GIF89a-image-body").unwrap();
        zip.finish().unwrap();
        let mut config = request(&input, &output);
        config.keep_other = false;
        let report = extract(&config).unwrap();
        assert_eq!(report.outputs.len(), 1);
        assert!(output.join("disguised.mp4/nested/picture.mp4").is_file());
        assert!(!output.join("disguised.mp4/photo.jpg").exists());
    }

    #[test]
    fn skip_and_overwrite_conflicts() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let archive = input.join("outer.png");
        let write = |value: &[u8]| {
            let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
            zip.start_file("first.png", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(value).unwrap();
            zip.finish().unwrap();
        };
        write(b"first value");
        let mut config = request(&input, &output);
        extract(&config).unwrap();
        write(b"replacement");
        let report = extract(&config).unwrap();
        assert_eq!(report.skipped, 1);
        assert_eq!(
            fs::read(output.join("outer.png/first.png")).unwrap(),
            b"first value"
        );
        config.overwrite = true;
        extract(&config).unwrap();
        assert_eq!(
            fs::read(output.join("outer.png/first.png")).unwrap(),
            b"replacement"
        );
    }

    #[test]
    fn deletes_source_only_after_successful_output() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let archive = input.join("source.123");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("note.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"kept content").unwrap();
        zip.finish().unwrap();
        let mut config = request(&input, &output);
        config.delete_source = true;
        let report = extract(&config).unwrap();
        assert_eq!(report.outputs.len(), 1);
        assert!(output.join("source.123/note.txt").is_file());
        assert!(!archive.exists());
    }

    #[test]
    fn allows_output_inside_input_and_keeps_results_separate() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        fs::create_dir_all(&input).unwrap();
        let archive = input.join("outer.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("image.png", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"\x89PNG\r\n\x1a\nbody").unwrap();
        zip.finish().unwrap();
        let config = request(&input, &input);
        let report = extract(&config).unwrap();
        assert!(report.result_root.ends_with("解压结果"));
        assert!(report
            .result_root
            .starts_with(input.to_string_lossy().as_ref()));
        assert!(input.join("解压结果/outer.zip/image.png").is_file());
        assert!(archive.is_file());
        // Second run must not re-process the generated result directory.
        let second = extract(&config).unwrap();
        assert_eq!(second.source_count, 1);
        assert_eq!(second.outputs.len(), 0);
        assert_eq!(second.skipped, 1);
    }

    #[test]
    fn nested_min_bytes_skips_small_nested_archive() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let mut inner = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut inner);
            zip.start_file("picture.jpg", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"GIF89a-body").unwrap();
            zip.finish().unwrap();
        }
        let archive = input.join("outer.zip");
        {
            let mut outer = zip::ZipWriter::new(File::create(&archive).unwrap());
            outer
                .start_file("inner.zip", SimpleFileOptions::default())
                .unwrap();
            outer.write_all(inner.get_ref()).unwrap();
            outer.finish().unwrap();
        }
        let mut config = request(&input, &output);
        config.media = Media::Image;
        config.keep_other = false;
        config.nested_min_bytes = 1024 * 1024;
        let report = extract(&config).unwrap();
        assert_eq!(report.outputs.len(), 0);
        assert!(report.threshold_skipped >= 1);
        config.nested_min_bytes = 0;
        let report = extract(&config).unwrap();
        assert_eq!(report.outputs.len(), 1);
    }

    #[test]
    fn prefixed_seven_zip_with_media_header_extracts() {
        let Some(engine) = find_7zip() else {
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("hello.txt");
        fs::write(&source, b"archive payload").unwrap();
        let archive = temp.path().join("plain.7z");
        assert!(Command::new(engine)
            .arg("a")
            .arg("-t7z")
            .arg(&archive)
            .arg(&source)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());
        let mut header = vec![0u8; 36];
        header[4..8].copy_from_slice(b"ftyp");
        header[8..12].copy_from_slice(b"iso5");
        let disguised = temp.path().join("clip.zip");
        let mut writer = File::create(&disguised).unwrap();
        writer.write_all(&header).unwrap();
        writer.write_all(&fs::read(archive).unwrap()).unwrap();
        drop(writer);
        assert_eq!(
            detect_archive(&disguised).unwrap(),
            Some(ArchiveKind::SevenZip)
        );
        let report = extract(&request(&disguised, &temp.path().join("output"))).unwrap();
        assert_eq!(report.outcome, "completed");
        assert_eq!(report.outputs.len(), 1);
        assert_eq!(
            fs::read(temp.path().join("output/clip.zip/hello.txt")).unwrap(),
            b"archive payload"
        );
        assert!(!report.password_verified);
    }

    #[test]
    fn prefixed_encrypted_seven_zip_verifies_password() {
        let Some(engine) = find_7zip() else {
            return;
        };
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("secret.txt");
        fs::write(&source, b"secret payload").unwrap();
        let archive = temp.path().join("encrypted.7z");
        assert!(Command::new(engine)
            .arg("a")
            .arg("-t7z")
            .arg("-pverify-me")
            .arg(&archive)
            .arg(&source)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());
        let disguised = temp.path().join("video.zip");
        let mut writer = File::create(&disguised).unwrap();
        let mut header = [0u8; 36];
        header[4..8].copy_from_slice(b"ftyp");
        header[8..12].copy_from_slice(b"iso5");
        writer.write_all(&header).unwrap();
        writer.write_all(&fs::read(&archive).unwrap()).unwrap();
        drop(writer);
        let mut config = request(&disguised, &temp.path().join("result"));
        config.password = Some("verify-me".into());
        let report = extract(&config).unwrap();
        assert!(report.password_verified);
        assert_eq!(
            fs::read(temp.path().join("result/video.zip/secret.txt")).unwrap(),
            b"secret payload"
        );
    }

    #[test]
    fn compact_dirs_only_moves_fresh_results() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("outer.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("folder/deeper/image.png", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"GIF89a-data").unwrap();
        zip.finish().unwrap();
        let output = temp.path().join("output");
        let mut config = request(&archive, &output);
        config.compact_dirs = true;
        let report = extract(&config).unwrap();
        assert_eq!(report.outcome, "completed");
        assert!(output.join("outer.zip/image.png").is_file());
        let second = extract(&config).unwrap();
        assert_eq!(second.outcome, "skipped");
        assert!(second.outputs.is_empty());
    }

    #[test]
    fn failed_nested_extraction_does_not_delete_source() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let mut inner_bytes = std::io::Cursor::new(Vec::new());
        {
            let mut inner = zip::ZipWriter::new(&mut inner_bytes);
            inner
                .start_file("image.png", SimpleFileOptions::default())
                .unwrap();
            inner.write_all(b"\x89PNG\r\n\x1a\nbody").unwrap();
            inner.finish().unwrap();
        }
        let archive = input.join("nested.123");
        {
            let mut outer = zip::ZipWriter::new(File::create(&archive).unwrap());
            outer
                .start_file("inner.bin", SimpleFileOptions::default())
                .unwrap();
            outer.write_all(inner_bytes.get_ref()).unwrap();
            outer.finish().unwrap();
        }
        let mut config = request(&input, &output);
        config.delete_source = true;
        config.limits.max_depth = 1;
        assert!(extract(&config).is_err());
        assert!(archive.is_file());
    }
}
