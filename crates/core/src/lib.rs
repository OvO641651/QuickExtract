use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Write},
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
    pub engine: String,
    pub result_root: String,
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

fn detect_archive(path: &Path) -> Option<ArchiveKind> {
    let mut head = Vec::new();
    File::open(path)
        .ok()?
        .take(64)
        .read_to_end(&mut head)
        .ok()?;
    if let Some(kind) = archive_kind_from_head(&head) {
        return Some(kind);
    }
    // A known media header is never sent to the ZIP central-directory parser.
    if is_media_header(&head, &Media::All) {
        return None;
    }
    // Keep support for self-extracting ZIP files whose PK record is not at byte 0.
    File::open(path)
        .ok()
        .and_then(|file| ZipArchive::new(file).ok())
        .map(|_| ArchiveKind::Zip)
}

fn checked_directory(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !parent.is_dir() {
            checked_directory(parent)?;
        }
    }
    fs::create_dir_all(path)?;
    for component in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = fs::symlink_metadata(component)?;
        if is_link(&metadata) {
            return Err(anyhow!("output directory contains a link or reparse point"));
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
    let kind = if probe { detect_archive(staged) } else { None };
    if !probe {
        report.threshold_skipped += 1;
    }
    if kind.is_some() {
        if out.exists() && !out.is_dir() && !req.overwrite {
            report.skipped += 1;
            return Ok(());
        }
        if out.exists() && !out.is_dir() && req.overwrite {
            fs::remove_file(out)?;
        }
        extract_archive(staged, out, req, depth + 1, report)?;
    } else {
        if !req.keep_other && !media_ok(staged, &req.media)? {
            report.skipped += 1;
            return Ok(());
        }
        if out.exists() && !req.overwrite {
            report.skipped += 1;
            return Ok(());
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent)?;
        }
        if out.exists() {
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
            fs::create_dir_all(dest.join(rel))?;
            continue;
        }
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
        let out = dest.join(&rel);
        process_extracted_file(&staged, &out, req, depth, report)?;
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
    command.arg(src);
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
        let detail = tail
            .iter()
            .rev()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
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
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.into_path())
        .filter(|path| path.is_file())
        .collect();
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
        let out = dest.join(rel);
        process_extracted_file(&staged, &out, req, depth, report)?;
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
    let kind =
        detect_archive(src).ok_or_else(|| anyhow!("not a supported archive: {}", src.display()))?;
    match kind {
        ArchiveKind::Zip => extract_zip_archive(src, dest, req, depth, report),
        ArchiveKind::SevenZip | ArchiveKind::Rar => {
            extract_7zip_archive(src, dest, req, depth, report)
        }
    }
}

pub fn extract(req: &Request) -> Result<Report> {
    if !req.input.is_file() && !req.input.is_dir() {
        return Err(anyhow!("input does not exist"));
    }
    let input_canonical = resolved_path(&req.input)?;
    let output_absolute = resolved_path(&req.output)?;
    if output_absolute.is_file() {
        return Err(anyhow!("output must be a directory"));
    }
    let equal_paths = input_canonical == output_absolute;
    let output_inside_input = output_absolute.starts_with(&input_canonical);
    fs::create_dir_all(&output_absolute)?;
    let result_root = if equal_paths {
        let root = choose_equal_result_root(&output_absolute);
        fs::create_dir_all(&root)?;
        fs::write(root.join(RESULT_MARKER), b"")?;
        root
    } else {
        output_absolute.clone()
    };
    let input_is_dir = input_canonical.is_dir();
    let skip_result_root = if equal_paths {
        Some(result_root.clone())
    } else {
        None
    };
    let sources: Vec<PathBuf> = if input_is_dir {
        WalkDir::new(&input_canonical)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if !entry.file_type().is_dir() {
                    return true;
                }
                if let Some(root) = skip_result_root.as_ref() {
                    if entry.path().starts_with(root) {
                        return false;
                    }
                }
                !is_result_marker_dir(entry.path())
            })
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.into_path())
            .filter(|path| path.is_file() && detect_archive(path).is_some())
            .collect()
    } else {
        if detect_archive(&input_canonical).is_none() {
            return Err(anyhow!("input is not a supported archive"));
        }
        vec![input_canonical.clone()]
    };
    let mut report = Report {
        engine: "rust-zip".into(),
        result_root: result_root.to_string_lossy().into_owned(),
        source_count: sources.len() as u64,
        ..Default::default()
    };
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
            if !dest.join(RESULT_MARKER).is_file() {
                fs::write(dest.join(RESULT_MARKER), b"")?;
            }
        }
        let before = fs::metadata(&src)?;
        let before_len = before.len();
        let before_time = before.modified().ok();
        let skipped_before = report.skipped;
        let outputs_before = report.outputs.len();
        extract_archive(&src, &dest, req, 0, &mut report)?;
        let unchanged = fs::metadata(&src)
            .map(|metadata| metadata.len() == before_len && metadata.modified().ok() == before_time)
            .unwrap_or(false);
        if req.delete_source
            && report.skipped == skipped_before
            && report.outputs.len() > outputs_before
            && unchanged
        {
            fs::remove_file(src)?;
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
        }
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
