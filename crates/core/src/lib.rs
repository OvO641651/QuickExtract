pub mod organize;
pub mod move_batch;
pub mod codec;
pub mod compress;
pub mod split;
mod native_extract;
mod offset_reader;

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
use zip::{result::ZipError, ZipArchive};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Issue {
    pub source: String,
    pub code: String,
    pub message: String,
    pub stage: String,
}

#[derive(Debug)]
struct ExtractError(&'static str);
impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ExtractError {}

fn issue_message(code: &str) -> &'static str {
    match code {
        "PASSWORD_REQUIRED" => "归档需要密码",
        "WRONG_PASSWORD" => "密码错误",
        "DECRYPTION_FAILED" => "加密内容解密失败",
        "NESTED_PASSWORD_ERROR" => "嵌套归档需要不同密码或无法解密",
        "ARCHIVE_CORRUPTED" => "归档文件损坏或不完整",
        "UNSUPPORTED_FORMAT" => "不支持的归档格式",
        "ACCESS_DENIED" => "无权访问文件或目录",
        "INPUT_NOT_FOUND" => "输入位置不存在，请检查路径或磁盘连接",
        "OUTPUT_NOT_DIRECTORY" => "输出或临时位置不是目录，请重新选择目录",
        "INDEX_CONFLICT" => "输出位置的解压索引被占用或损坏，请更换目录或手动检查该文件",
        "LOW_INTEGRITY" => "进程完整性级别不足",
        "DISK_FULL" => "磁盘可用空间不足",
        "CACHE_DISK_FULL" => "缓存所在磁盘可用空间不足",
        "OUTPUT_DISK_FULL" => "输出所在磁盘可用空间不足",
        "PATH_TOO_LONG" => "文件路径过长",
        "FILE_IN_USE" => "文件正在被使用",
        "ENGINE_MISSING" => "解压引擎不可用",
        "RESOURCE_LIMIT" => "超过解压资源限制",
        _ => "解压失败，请检查文件和选项",
    }
}

fn error_code(error: &anyhow::Error) -> &'static str {
    for cause in error.chain() {
        if let Some(code) = cause.downcast_ref::<ExtractError>() {
            return code.0;
        }
        if let Some(zip) = cause.downcast_ref::<ZipError>() {
            match zip {
                ZipError::InvalidPassword => return "WRONG_PASSWORD",
                ZipError::UnsupportedArchive(reason) if *reason == ZipError::PASSWORD_REQUIRED => {
                    return "PASSWORD_REQUIRED"
                }
                ZipError::InvalidArchive(_) => return "ARCHIVE_CORRUPTED",
                ZipError::UnsupportedArchive(_) => return "UNSUPPORTED_FORMAT",
                _ => {}
            }
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            match io.raw_os_error() {
                Some(112 | 28) => return "DISK_FULL",
                Some(206 | 36) => return "PATH_TOO_LONG",
                Some(32 | 33) => return "FILE_IN_USE",
                Some(5 | 13) => return "ACCESS_DENIED",
                _ => {}
            }
            if io.kind() == std::io::ErrorKind::PermissionDenied {
                return "ACCESS_DENIED";
            }
        }
    }
    "UNKNOWN_ERROR"
}

fn zip_error(error: ZipError, encrypted: bool, password: bool) -> anyhow::Error {
    match error {
        ZipError::InvalidPassword => ExtractError("WRONG_PASSWORD").into(),
        ZipError::UnsupportedArchive(reason) if reason == ZipError::PASSWORD_REQUIRED => {
            ExtractError("PASSWORD_REQUIRED").into()
        }
        // A CRC/read failure of encrypted content is ambiguous: do not assert a wrong password.
        ZipError::InvalidArchive(_) if encrypted && password => {
            ExtractError("DECRYPTION_FAILED").into()
        }
        other => other.into(),
    }
}

fn seven_zip_error(text: &str, password: bool) -> &'static str {
    let text = text.to_ascii_lowercase();
    let lines: Vec<_> = text.lines().map(str::trim).collect();
    if lines.iter().any(|line| line.contains("there is not enough space on the disk")
        || line.contains("no space left on device")
        || line.contains("not enough space on disk")) {
        return "CACHE_DISK_FULL";
    }
    if lines
        .iter()
        .any(|line| *line == "wrong password" || *line == "incorrect password")
    {
        return if password {
            "WRONG_PASSWORD"
        } else {
            "PASSWORD_REQUIRED"
        };
    }
    if lines.iter().any(|line| {
        *line == "wrong password?"
            || *line == "incorrect password?"
            || (line.starts_with("cannot open encrypted archive.")
                && line.contains("wrong password?"))
            || (line.starts_with("error: data error in encrypted file.")
                && line.contains("wrong password?"))
    }) {
        return if password {
            "DECRYPTION_FAILED"
        } else {
            "PASSWORD_REQUIRED"
        };
    }
    if !password
        && (text.contains("enter password")
            || text.contains("password is required")
            || text.contains("password required")
            || text.contains("enter password (will not be echoed)")
            || text.contains("password:")
            || text.contains("encrypted file"))
    {
        return "PASSWORD_REQUIRED";
    }
    if lines.iter().any(|line| {
        line.starts_with("error:")
            || line.contains("unexpected end of archive")
            || line == &"headers error"
            || line == &"crc failed"
            || line == &"data error"
            || line.starts_with("can not open file as archive")
    }) {
        return "ARCHIVE_CORRUPTED";
    }
    "UNKNOWN_ERROR"
}

const RESULT_MARKER: &str = ".quickextract-result";
const GENERATED_INDEX: &str = ".quickextract-generated-v1";
const GENERATED_INDEX_HEADER: &str = "quickextract-generated-v1";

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
    /// Per-archive passwords ordered from outermost (depth zero) to innermost.
    /// Missing positions fall back to the legacy password; an empty entry means no password.
    #[serde(default)]
    pub layer_passwords: Vec<String>,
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
    /// Create a dedicated `解压结果` folder beneath the requested output root.
    #[serde(default)]
    pub create_result_folder: bool,
    /// Write archive contents directly into the selected output instead of a per-archive branch.
    #[serde(default)]
    pub direct_output: bool,
    /// If set, unpack temporary files on this volume before committing to output.
    #[serde(default)]
    pub temp_dir: Option<PathBuf>,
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
    pub error_code: Option<String>,
    pub issues: Vec<Issue>,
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
    // A genuine archive at offset zero wins over signatures inside its payload.
    // In particular, stored ZIP members can contain an intact encrypted 7z
    // header within the first 64 KiB; selecting that inner signature skips a
    // password slot and misreports the later layer as a password failure.
    if let Some((kind, 0)) = prefix_archive_kind(&head) {
        return Ok(Some(kind));
    }
    // Validate the ZIP central directory before accepting a prefixed 7z/RAR
    // signature. This also retains support for genuine self-extracting ZIPs.
    if ZipArchive::new(File::open(path)?).is_ok() {
        return Ok(Some(ArchiveKind::Zip));
    }
    Ok(prefix_archive_kind(&head).map(|(kind, _)| kind))
}

fn output_io_error(action: &str, path: &Path, error: std::io::Error) -> anyhow::Error {
    let raw = error.raw_os_error().or_else(|| {
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<std::io::Error>())
            .and_then(std::io::Error::raw_os_error)
    });
    let code = raw
        .map(|code| format!("，系统码 {code}"))
        .unwrap_or_default();
    let detail = if error.kind() == std::io::ErrorKind::PermissionDenied {
        format!(
            "{action} {}: 工作进程无法写入，请更换可写输出目录{code}",
            path.display()
        )
    } else {
        format!("{action} {}: {error}{code}", path.display())
    };
    anyhow::Error::new(error).context(detail)
}

/// Exercise the output volume as the worker's actual identity, without modifying
/// any pre-existing entry. A missing output is tested at its nearest existing parent.
/// The returned capacity is the space available to this process, not total volume size.
#[derive(Debug, Clone, Serialize)]
pub struct ProbeStep {
    pub name: String,
    /// None means this step was skipped after an earlier failure.
    pub ok: Option<bool>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutputProbe {
    pub ok: bool,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub available_bytes: Option<u64>,
    pub steps: Vec<ProbeStep>,
}

fn record_probe<T>(steps: &mut [ProbeStep], index: usize, result: Result<T>) -> Result<T> {
    match &result {
        Ok(_) => {
            steps[index].ok = Some(true);
            steps[index].detail = "成功".into();
        }
        Err(error) => {
            steps[index].ok = Some(false);
            steps[index].detail = format!("{error:#}");
        }
    }
    result
}

/// Independent plain-file and subdirectory checks use exclusively owned random
/// temporary entries; no existing entry is opened for writing or removed.
pub fn probe_output_diagnostic(output: &Path) -> OutputProbe {
    let mut steps: Vec<ProbeStep> = [
        "path",
        "file",
        "directory",
        "read_write",
        "rename",
        "space",
        "cleanup",
    ]
    .iter()
    .map(|name| ProbeStep {
        name: (*name).into(),
        ok: None,
        detail: "未执行".into(),
    })
    .collect();
    let mut plain_file = None;
    let mut sandbox = None;
    let result: Result<u64> = (|| {
        let existing = record_probe(
            &mut steps,
            0,
            (|| {
                let absolute = if output.is_absolute() {
                    output.to_path_buf()
                } else {
                    std::env::current_dir()
                        .map_err(|e| output_io_error("确定输出路径", output, e))?
                        .join(output)
                };
                let mut existing = absolute.as_path();
                loop {
                    match fs::symlink_metadata(existing) {
                        Ok(meta) => {
                            if is_link(&meta) {
                                return Err(anyhow!(
                                    "检查输出路径 {}: 禁止链接或重解析点",
                                    existing.display()
                                ));
                            }
                            if !meta.is_dir() {
                                return Err(ExtractError("OUTPUT_NOT_DIRECTORY").into());
                            }
                            break;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            existing = existing.parent().ok_or_else(|| {
                                anyhow!("检查输出路径 {}: 无法定位现有父目录", absolute.display())
                            })?;
                        }
                        Err(error) => return Err(output_io_error("检查输出路径", existing, error)),
                    }
                }
                for ancestor in existing.ancestors().filter(|p| !p.as_os_str().is_empty()) {
                    let meta = fs::symlink_metadata(ancestor)
                        .map_err(|error| output_io_error("检查输出路径", ancestor, error))?;
                    if is_link(&meta) {
                        return Err(anyhow!(
                            "检查输出路径 {}: 禁止链接或重解析点",
                            ancestor.display()
                        ));
                    }
                }
                Ok(existing.to_path_buf())
            })(),
        )?;
        // tempfile retries collisions; a failure on one chosen random name is
        // never treated as proof that the whole output volume is inaccessible.
        let file_result = record_probe(
            &mut steps,
            1,
            (|| {
                let mut file = tempfile::Builder::new()
                    .prefix(".qe-p-")
                    .tempfile_in(&existing)
                    .map_err(|e| output_io_error("创建普通探测文件", &existing, e))?;
                file.write_all(b"probe")
                    .and_then(|_| file.as_file().sync_all())
                    .map_err(|e| output_io_error("写入普通探测文件", file.path(), e))?;
                let content = fs::read(file.path())
                    .map_err(|e| output_io_error("读取普通探测文件", file.path(), e))?;
                if content != b"probe" {
                    return Err(anyhow!(
                        "校验普通探测文件 {}: 数据不一致",
                        file.path().display()
                    ));
                }
                Ok(file)
            })(),
        );
        let directory_result = record_probe(
            &mut steps,
            2,
            tempfile::Builder::new()
                .prefix(".qe-p-")
                .tempdir_in(&existing)
                .map_err(|e| output_io_error("创建探测子目录", &existing, e)),
        );
        let first_failure = file_result
            .as_ref()
            .err()
            .or_else(|| directory_result.as_ref().err())
            .map(|e| anyhow::Error::new(ExtractError(error_code(e))));
        plain_file = file_result.ok();
        sandbox = directory_result.ok();
        if let Some(error) = first_failure {
            // Capacity can still be queried even when creation is denied.
            let _ = record_probe(
                &mut steps,
                5,
                available_space(&existing)
                    .map_err(|e| output_io_error("查询可用空间", &existing, e)),
            );
            return Err(error);
        }
        let first = sandbox.as_ref().unwrap().path().join("write");
        let second = sandbox.as_ref().unwrap().path().join("renamed");
        let payload = b"quickextract disk probe";
        record_probe(
            &mut steps,
            3,
            (|| {
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&first)
                    .map_err(|e| output_io_error("创建探测文件", &first, e))?;
                file.write_all(payload)
                    .and_then(|_| file.sync_all())
                    .map_err(|e| output_io_error("写入探测文件", &first, e))?;
                drop(file);
                let read =
                    fs::read(&first).map_err(|e| output_io_error("读取探测文件", &first, e))?;
                if read != payload {
                    return Err(anyhow!("校验探测文件 {}: 读写数据不一致", first.display()));
                }
                Ok(())
            })(),
        )?;
        record_probe(
            &mut steps,
            4,
            fs::rename(&first, &second).map_err(|e| output_io_error("重命名探测文件", &second, e)),
        )?;
        record_probe(
            &mut steps,
            5,
            available_space(&existing).map_err(|e| output_io_error("查询可用空间", &existing, e)),
        )
    })();
    // Only the tempfile handles we created are cleaned. Their Drop also safely
    // retries cleanup if close fails; never recursively delete a caller path.
    let created_entries = plain_file.is_some() || sandbox.is_some();
    let file_cleanup = plain_file.map(|file| {
        file.close()
            .map_err(|e| output_io_error("删除普通探测文件", output, e))
    });
    let dir_cleanup = sandbox.map(|dir| {
        dir.close()
            .map_err(|e| output_io_error("删除探测子目录", output, e))
    });
    let cleanup = file_cleanup
        .unwrap_or(Ok(()))
        .and(dir_cleanup.unwrap_or(Ok(())));
    if created_entries {
        let _ = record_probe(
            &mut steps,
            6,
            cleanup
                .as_ref()
                .map(|_| ())
                .map_err(|e| anyhow::Error::new(ExtractError(error_code(e)))),
        );
    }
    let failure = result.as_ref().err().or_else(|| cleanup.as_ref().err());
    OutputProbe {
        ok: failure.is_none(),
        error: failure.map(|e| format!("{e:#}")),
        error_code: failure.map(|e| error_code(e).to_string()),
        available_bytes: result.ok(),
        steps,
    }
}

pub fn probe_output(output: &Path) -> Result<u64> {
    let diagnostic = probe_output_diagnostic(output);
    if diagnostic.ok {
        return diagnostic
            .available_bytes
            .ok_or_else(|| anyhow!("输出探测未完成"));
    }
    let code = diagnostic.error_code.as_deref().unwrap_or("UNKNOWN_ERROR");
    let code = match code {
        "ACCESS_DENIED" => "ACCESS_DENIED",
        "DISK_FULL" => "DISK_FULL",
        "PATH_TOO_LONG" => "PATH_TOO_LONG",
        "FILE_IN_USE" => "FILE_IN_USE",
        "OUTPUT_NOT_DIRECTORY" => "OUTPUT_NOT_DIRECTORY",
        _ => "UNKNOWN_ERROR",
    };
    Err(ExtractError(code).into())
}

#[cfg(windows)]
fn extended_absolute_path(path: &Path) -> std::io::Result<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Prefix;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    match absolute.components().next() {
        Some(Component::Prefix(component)) => match component.kind() {
            Prefix::Verbatim(_)
            | Prefix::VerbatimUNC(_, _)
            | Prefix::DeviceNS(_)
            | Prefix::VerbatimDisk(_) => Ok(absolute),
            Prefix::Disk(_) => {
                let mut wide: Vec<u16> = r"\\?\".encode_utf16().collect();
                wide.extend(absolute.as_os_str().encode_wide());
                Ok(PathBuf::from(OsString::from_wide(&wide)))
            }
            Prefix::UNC(_, _) => {
                let mut wide: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
                wide.extend(absolute.as_os_str().encode_wide().skip(2));
                Ok(PathBuf::from(OsString::from_wide(&wide)))
            }
        },
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "需要绝对路径",
        )),
    }
}

#[cfg(windows)]
fn available_space(path: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            path: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let extended = extended_absolute_path(path)?;
    let wide: Vec<u16> = extended
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(available)
}

#[cfg(not(windows))]
fn available_space(path: &Path) -> std::io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let mut data = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), data.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let data = unsafe { data.assume_init() };
    Ok((data.f_bavail as u64).saturating_mul(data.f_frsize as u64))
}

/// Reserve space independently on staging and destination volumes. Missing or invalid
/// environment values preserve the original zero-reserve behavior.
fn reserve_bytes(cache: bool) -> u64 {
    let key = if cache { "QE_CACHE_RESERVE_BYTES" } else { "QE_OUTPUT_RESERVE_BYTES" };
    std::env::var(key).ok().filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|value| value.parse().ok()).unwrap_or(0)
}

fn check_space_available(available: u64, required: u64, reserve: u64, cache: bool) -> Result<()> {
    if available < required.saturating_add(reserve) || required.checked_add(reserve).is_none() {
        return Err(ExtractError(if cache { "CACHE_DISK_FULL" } else { "OUTPUT_DISK_FULL" }).into());
    }
    Ok(())
}

fn write_error(error: std::io::Error, cache: bool) -> anyhow::Error {
    if matches!(error.raw_os_error(), Some(112 | 28)) {
        ExtractError(if cache { "CACHE_DISK_FULL" } else { "OUTPUT_DISK_FULL" }).into()
    } else {
        error.into()
    }
}

fn check_space(path: &Path, required: u64, cache: bool) -> Result<()> {
    let available = available_space(path).map_err(|error| output_io_error("查询可用空间", path, error))?;
    check_space_available(available, required, reserve_bytes(cache), cache)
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
    // Check every existing ancestor *before* creating anything; never traverse
    // an existing link just to discover it after writing through that link.
    for component in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        match fs::symlink_metadata(component) {
            Ok(metadata) if is_link(&metadata) => {
                return Err(anyhow!(
                    "检查输出目录 {}: 禁止链接或重解析点",
                    component.display()
                ));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(anyhow!("检查输出目录 {}: 不是目录", component.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(output_io_error("检查输出目录", component, error)),
        }
    }
    fs::create_dir_all(path).map_err(|error| output_io_error("创建输出目录", path, error))?;
    for component in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = fs::symlink_metadata(component)
            .map_err(|error| output_io_error("检查输出目录", component, error))?;
        if is_link(&metadata) {
            return Err(anyhow!(
                "检查输出目录 {}: 禁止链接或重解析点",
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

#[cfg(windows)]
fn public_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(drive) = value.strip_prefix(r"\\?\") {
        drive.to_string()
    } else {
        value.into_owned()
    }
}

#[cfg(not(windows))]
fn public_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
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
    // canonicalize returns a verbatim path on Windows. Never strip its prefix:
    // \\?\UNC\server\share is not equivalent to UNC\server\share.
    Ok(resolved)
}

fn is_result_marker_dir(path: &Path) -> bool {
    path.is_dir() && path.join(RESULT_MARKER).is_file()
}

fn choose_equal_result_root(output_root: &Path) -> Result<PathBuf> {
    for index in 0..1000u32 {
        let name = if index == 0 {
            "解压结果".to_string()
        } else {
            format!("解压结果_{}", index + 1)
        };
        let candidate = output_root.join(name);
        match fs::symlink_metadata(&candidate) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Ok(metadata) if metadata.is_dir() && !is_link(&metadata)
                && candidate.join(RESULT_MARKER).is_file() => return Ok(candidate),
            Ok(_) => {},
            Err(error) => return Err(output_io_error("检查结果目录", &candidate, error)),
        }
    }
    Err(anyhow!("cannot allocate result directory"))
}

#[derive(Serialize, Deserialize)]
struct GeneratedArchive {
    path: String,
    size: u64,
    crc32: u32,
}

fn generated_index_path(output: &Path) -> PathBuf {
    output.join(GENERATED_INDEX)
}

fn load_generated_index(output: &Path) -> Result<Vec<GeneratedArchive>> {
    let index = generated_index_path(output);
    let metadata = match fs::symlink_metadata(&index) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(metadata) => metadata,
        Err(error) => return Err(output_io_error("检查归档索引", &index, error)),
    };
    if !metadata.is_file() || is_link(&metadata) {
        return Err(ExtractError("INDEX_CONFLICT").into());
    }
    let bytes = fs::read(&index)?;
    let Some(json) = bytes.strip_prefix(format!("{GENERATED_INDEX_HEADER}\n").as_bytes()) else {
        return Err(ExtractError("INDEX_CONFLICT").into());
    };
    let records: Vec<GeneratedArchive> = serde_json::from_slice(json)
        .map_err(|_| ExtractError("INDEX_CONFLICT"))?;
    for record in &records {
        let relative = safe_rel(Path::new(&record.path))
            .map_err(|_| ExtractError("INDEX_CONFLICT"))?;
        if relative == Path::new(GENERATED_INDEX) || record.path.contains('\\') {
            return Err(ExtractError("INDEX_CONFLICT").into());
        }
    }
    Ok(records)
}

fn save_generated_index(output: &Path, records: &[GeneratedArchive]) -> Result<()> {
    let index = generated_index_path(output);
    checked_directory(output)?;
    let existing = fs::symlink_metadata(&index);
    match existing {
        Ok(metadata) if !metadata.is_file() || is_link(&metadata) => {
            return Err(ExtractError("INDEX_CONFLICT").into());
        }
        Ok(_) => { load_generated_index(output)?; }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => return Err(output_io_error("检查归档索引", &index, error)),
    }
    let mut temp = tempfile::Builder::new().prefix(".qe-index-").tempfile_in(output)?;
    temp.write_all(GENERATED_INDEX_HEADER.as_bytes())?;
    temp.write_all(b"\n")?;
    serde_json::to_writer(&mut temp, records)?;
    temp.as_file().sync_all()?;
    if index.exists() {
        temp.persist(&index).map_err(|e| output_io_error("更新归档索引", &index, e.error))?;
    } else {
        temp.persist_noclobber(&index).map_err(|e| output_io_error("创建归档索引", &index, e.error))?;
    }
    Ok(())
}

fn generated_archive_matches(path: &Path, record: &GeneratedArchive) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file() && !is_link(&metadata) && metadata.len() == record.size)
        && checksum(path).is_ok_and(|signature| signature == (record.size, record.crc32))
}

fn branch_destination(base: &Path, rel: &Path) -> Result<PathBuf> {
    let desired = base.join(rel);
    // Existing user-owned directories must never be reused and marked as results.
    // A previously marked result branch is safe to reuse for skip/overwrite reruns.
    for index in 0..1000u32 {
        let candidate = if index == 0 {
            desired.clone()
        } else {
            let parent = desired.parent().unwrap_or(base);
            let stem = desired.file_name().ok_or_else(|| anyhow!("invalid destination name"))?;
            let mut name = stem.to_os_string();
            name.push(if index == 1 { "_解压结果".to_string() } else { format!("_解压结果_{index}") });
            parent.join(name)
        };
        match fs::symlink_metadata(&candidate) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Ok(metadata) if metadata.is_dir() && !is_link(&metadata)
                && candidate.join(RESULT_MARKER).is_file() => return Ok(candidate),
            Ok(_) => {},
            Err(error) => return Err(output_io_error("检查归档分支", &candidate, error)),
        }
    }
    Err(anyhow!("cannot allocate unique output directory"))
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

fn staging_dir(req: &Request, default: &Path, prefix: &str) -> Result<tempfile::TempDir> {
    let base = req.temp_dir.as_deref().unwrap_or(default);
    checked_directory(base)?;
    let short_prefix = if prefix.contains("compact") {
        ".qe-c-"
    } else {
        ".qe-s-"
    };
    tempfile::Builder::new()
        .prefix(short_prefix)
        .tempdir_in(base)
        .map_err(|error| output_io_error("创建独立临时目录", base, error))
}

#[cfg(windows)]
fn move_same_volume(source: &Path, target: &Path, overwrite: bool) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(source: *const u16, target: *const u16, flags: u32) -> i32;
    }
    let source = extended_absolute_path(source)?;
    let target = extended_absolute_path(target)?;
    let source_wide: Vec<u16> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let target_wide: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // MOVEFILE_REPLACE_EXISTING only; never COPY_ALLOWED (which is non-atomic).
    let flags = if overwrite { 1 } else { 0 };
    if unsafe { MoveFileExW(source_wide.as_ptr(), target_wide.as_ptr(), flags) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn move_same_volume(source: &Path, target: &Path, overwrite: bool) -> std::io::Result<()> {
    if !overwrite && target.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "target exists",
        ));
    }
    fs::rename(source, target)
}

fn checksum(path: &Path) -> Result<(u64, u32)> {
    let mut file =
        File::open(path).map_err(|error| output_io_error("读取待提交文件", path, error))?;
    let mut hash = crc32fast::Hasher::new();
    let mut len = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|error| output_io_error("校验待提交文件", path, error))?;
        if n == 0 {
            break;
        }
        len = len
            .checked_add(n as u64)
            .ok_or_else(|| anyhow!("校验文件 {}: 长度溢出", path.display()))?;
        hash.update(&buffer[..n]);
    }
    Ok((len, hash.finalize()))
}

/// Commit using a sibling temporary file: cross-volume copying cannot leave a
/// partial visible target, and the staged source is never removed before success.
fn commit_file(staged: &Path, out: &Path, overwrite: bool, protected: &[PathBuf]) -> Result<()> {
    // Never replace an input archive, even if overwrite was requested. Resolve aliases
    // before touching the destination so a same-directory direct extraction is safe.
    let resolved = resolved_path(out)?;
    if protected.iter().any(|source| *source == resolved) {
        return Err(anyhow!("refusing to replace an input archive"));
    }
    if out.file_name().is_some_and(|name| name == GENERATED_INDEX || name == RESULT_MARKER) {
        return Err(anyhow!("refusing to replace an extraction control file"));
    }
    if let Some(parent) = out.parent() {
        checked_directory(parent)?;
    }
    let existing = match fs::symlink_metadata(out) {
        Ok(meta) => {
            if is_link(&meta) || !meta.is_file() {
                return Err(anyhow!(
                    "检查目标文件 {}: 禁止链接或非普通文件",
                    out.display()
                ));
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(output_io_error("检查目标文件", out, error)),
    };
    if existing && !overwrite {
        return Err(anyhow!("提交目标文件 {}: 文件已存在", out.display()));
    }
    if let Some(parent) = out.parent() {
        check_space(parent, 0, false)?;
    }
    match move_same_volume(staged, out, overwrite) {
        Ok(()) => return Ok(()),
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(17) => {} // ERROR_NOT_SAME_DEVICE
        #[cfg(not(windows))]
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {}
        Err(error) => return Err(output_io_error("移动已解压文件", out, error)),
    }
    let parent = out
        .parent()
        .ok_or_else(|| anyhow!("提交目标文件 {}: 没有父目录", out.display()))?;
    let source_len = fs::metadata(staged)
        .map_err(|error| output_io_error("检查待提交文件", staged, error))?
        .len();
    let available =
        available_space(parent).map_err(|error| output_io_error("查询可用空间", parent, error))?;
    check_space_available(available, source_len, reserve_bytes(false), false)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".quickextract-commit-")
        .tempfile_in(parent)
        .map_err(|error| output_io_error("创建提交临时文件", parent, error))?;
    let mut source =
        File::open(staged).map_err(|error| output_io_error("打开待提交文件", staged, error))?;
    let mut hash = crc32fast::Hasher::new();
    let mut copied = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = source
            .read(&mut buffer)
            .map_err(|error| output_io_error("读取待提交文件", staged, error))?;
        if n == 0 {
            break;
        }
        if copied % (16 * 1024 * 1024) < n as u64 {
            check_space(parent, n as u64, false)?;
        }
        temporary
            .write_all(&buffer[..n])
            .map_err(|error| write_error(error, false).context("复制提交文件"))?;
        hash.update(&buffer[..n]);
        copied += n as u64;
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| output_io_error("同步提交文件", out, error))?;
    if copied != source_len || checksum(temporary.path())? != (copied, hash.finalize()) {
        return Err(anyhow!("校验复制文件 {}: 内容不一致", out.display()));
    }
    if overwrite {
        temporary
            .persist(out)
            .map(|_| ())
            .map_err(|error| output_io_error("提交新文件", out, error.error))
    } else {
        temporary
            .persist_noclobber(out)
            .map(|_| ())
            .map_err(|error| output_io_error("提交新文件", out, error.error))
    }
}

fn process_extracted_file(
    staged: &Path,
    out: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
    protected: &[PathBuf],
) -> Result<()> {
    let resolved = resolved_path(out)?;
    if out.file_name().is_some_and(|name| name == GENERATED_INDEX || name == RESULT_MARKER) {
        return Err(anyhow!("refusing to replace an extraction control file"));
    }
    if protected.iter().any(|source| *source == resolved) {
        if !req.overwrite && fs::symlink_metadata(out).is_ok_and(|meta| meta.is_file() && !is_link(&meta)) {
            report.skipped += 1;
            return Ok(());
        }
        return Err(anyhow!("refusing to replace an input archive"));
    }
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
        if out.exists() && !out.is_dir() {
            return Err(anyhow!(
                "解压到 {}: 目标已是文件，不能作为目录",
                out.display()
            ));
        }
        // Keep the original error: a nested password failure must identify
        // WRONG_PASSWORD/PASSWORD_REQUIRED rather than hide the actual cause.
        extract_archive(staged, out, req, depth + 1, report, protected)?;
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
        commit_file(staged, out, req.overwrite, protected)?;
        report.entries += 1;
        report.outputs.push(public_path(out));
    }
    Ok(())
}

fn password_at_depth(req: &Request, depth: u32) -> Option<&str> {
    req.layer_passwords
        .get(depth as usize)
        .map(String::as_str)
        .or(req.password.as_deref())
        .filter(|secret| !secret.is_empty())
}

fn extract_zip_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
    protected: &[PathBuf],
) -> Result<()> {
    if depth >= req.limits.max_depth {
        return Err(ExtractError("RESOURCE_LIMIT").into());
    }
    checked_directory(dest)?;
    let mut archive = ZipArchive::new(File::open(src)?)?;
    report.archive_count += 1;
    let stage = staging_dir(req, dest, ".quickextract-")?;
    let declared = (0..archive.len()).try_fold(0u64, |sum, index| {
        let file = archive.by_index_raw(index)?;
        sum.checked_add(file.size()).ok_or_else(|| anyhow::Error::new(ExtractError("RESOURCE_LIMIT")))
    })?;
    check_space(stage.path(), declared, true)?;
    let mut staged_files = Vec::new();
    let extraction = (|| -> Result<()> {
        for index in 0..archive.len() {
            if report.entries.saturating_add(staged_files.len() as u64) >= req.limits.max_entries {
                return Err(ExtractError("RESOURCE_LIMIT").into());
            }
            let password = password_at_depth(req, depth);
            let mut entry = match password {
                Some(password) => archive
                    .by_index_decrypt(index, password.as_bytes())
                    .map_err(|error| zip_error(error, true, true))?,
                None => archive
                    .by_index(index)
                    .map_err(|error| zip_error(error, false, false))?,
            };
            let rel = safe_rel(Path::new(entry.name()))?;
            if entry.is_dir() {
                checked_directory(&dest.join(rel))?;
                continue;
            }
            let encrypted = entry.encrypted();
            let staged = stage.path().join(format!("{index}.part"));
            let mut writer = File::create(&staged).map_err(|error| write_error(error, true))?;
            // Each nested ZIP frame remains live while its child is unpacked.
            // A stack-allocated 64 KiB buffer at every layer overflows worker
            // threads well before the configured 20-level depth limit.
            let mut buffer = vec![0u8; 65536];
            loop {
                let read = entry.read(&mut buffer).map_err(|error| -> anyhow::Error {
                    if encrypted
                        && password.is_some()
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::InvalidData | std::io::ErrorKind::InvalidInput
                        )
                    {
                        ExtractError("DECRYPTION_FAILED").into()
                    } else if error.kind() == std::io::ErrorKind::InvalidData {
                        ExtractError("ARCHIVE_CORRUPTED").into()
                    } else {
                        error.into()
                    }
                })?;
                if read == 0 {
                    break;
                }
                report.bytes = report
                    .bytes
                    .checked_add(read as u64)
                    .ok_or(ExtractError("RESOURCE_LIMIT"))?;
                if report.bytes > req.limits.max_bytes {
                    return Err(ExtractError("RESOURCE_LIMIT").into());
                }
                if report.bytes % (16 * 1024 * 1024) < read as u64 {
                    check_space(stage.path(), read as u64, true)?;
                }
                writer.write_all(&buffer[..read]).map_err(|error| write_error(error, true))?;
            }
            drop(writer);
            if encrypted {
                report.password_verified = true;
            }
            staged_files.push((staged, rel));
        }
        Ok(())
    })();
    // Preserve ordinary extraction's existing partial-file behavior. Split groups
    // run in a private staging tree and are published only after all entries pass.
    deliver_staged_files(&staged_files, dest, req, depth, report, protected)?;
    extraction
}

fn deliver_staged_files(
    files: &[(PathBuf, PathBuf)],
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
    protected: &[PathBuf],
) -> Result<()> {
    for (staged, rel) in files {
        let out = dest.join(rel);
        if let Some(parent) = out.parent() {
            checked_directory(parent)?;
        }
        process_extracted_file(staged, &out, req, depth, report, protected)?;
    }
    Ok(())
}

fn extract_7zip_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
    protected: &[PathBuf],
) -> Result<()> {
    if depth >= req.limits.max_depth {
        return Err(ExtractError("RESOURCE_LIMIT").into());
    }
    checked_directory(dest)?;
    let password = password_at_depth(req, depth);
    // In-process 7z is mandatory for protected input: 7z.exe -pPASSWORD leaks
    // secrets through process listings and command-line telemetry.
    let native_7z = prefix_archive_kind(&{
        let mut header = vec![0u8; 65536 + 32];
        let read = File::open(src)?.read(&mut header)?;
        header.truncate(read);
        header
    }).is_some_and(|(kind, _)| kind == ArchiveKind::SevenZip);
    if native_7z {
        let stage = staging_dir(req, dest, ".quickextract-7z-")?;
        let mut header = vec![0u8; 65536 + 32];
        let read = File::open(src)?.read(&mut header)?;
        let prefix = prefix_archive_kind(&header[..read]).map(|(_, offset)| offset).unwrap_or(0);
        let unpacked = native_extract::unpack(
            src, prefix as u64, stage.path(), password,
            req.limits.max_bytes.saturating_sub(report.bytes),
            req.limits.max_entries.saturating_sub(report.entries),
        );
        match unpacked {
            Ok((files, size, verified)) => {
                report.archive_count += 1;
                report.bytes = report.bytes.checked_add(size).ok_or(ExtractError("RESOURCE_LIMIT"))?;
                report.password_verified |= verified;
                report.engine = "rust-zip+sevenz-rust2".into();
                return deliver_staged_files(&files, dest, req, depth, report, protected);
            }
            Err(error) if password.is_none() && error_code(&error) == "UNSUPPORTED_FORMAT" => {
                // Only an unsupported decoder may fall back to 7z.exe. Never retry
                // password or decryption failures through another engine.
            }
            Err(error) => return Err(error),
        }
    }
    let engine = find_7zip().ok_or(ExtractError("ENGINE_MISSING"))?;
    let stage = staging_dir(req, dest, ".quickextract-7z-")?;
    let extraction_root = stage.path().join("extract");
    fs::create_dir_all(&extraction_root)?;
    check_space(stage.path(), 0, true)?;
    let mut command = Command::new(&engine);
    command.arg("x").arg("-y").arg("-sccUTF-8");
    let mut output_arg = OsString::from("-o");
    output_arg.push(extraction_root.as_os_str());
    command.arg(output_arg);
    // Passwords must never be supplied with 7z.exe's -pPASSWORD argument.
    // Password-protected RAR uses the engine's interactive stdin prompt;
    // with no password, a null stdin prevents hanging on an unexpected prompt.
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
        let bytes = source.metadata()?.len().saturating_sub(prefix as u64);
        check_space(stage.path(), bytes, true)?;
        source.seek(SeekFrom::Start(prefix as u64))?;
        let mut target = File::create(&stripped).map_err(|error| write_error(error, true))?;
        std::io::copy(&mut source, &mut target).map_err(|error| write_error(error, true))?;
        &stripped
    } else {
        src
    };
    command.arg(engine_input);
    command
        .stdin(if password.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| anyhow::Error::new(error).context("failed to start 7z engine"))?;
    if let Some(secret) = password {
        let mut input = child.stdin.take().ok_or_else(|| anyhow!("7z engine stdin unavailable"))?;
        input.write_all(secret.as_bytes())?;
        input.write_all(b"\n")?;
    }
    let output = child.wait_with_output()?;
    let mut engine_failure = None;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{stdout}\n{stderr}");
        // Engine output is untrusted (may contain filenames/passwords): classify in memory only.
        // Password prompts can precede hundreds of lines of diagnostics.
        let detail = combined;
        engine_failure = Some(seven_zip_error(
            &detail,
            password.is_some(),
        ));
    }
    report.archive_count += 1;
    report.engine = "rust-zip+7zip".into();
    // On engine failure extracted stage files may be truncated; do not publish them.
    if let Some(code) = engine_failure {
        return Err(ExtractError(code).into());
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(&extraction_root).follow_links(false) {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| output_io_error("检查解压中间文件", path, error))?;
        if is_link(&metadata) {
            return Err(anyhow!(
                "检查解压中间文件 {}: 禁止链接或重解析点",
                path.display()
            ));
        }
        if metadata.is_file() {
            files.push(path.to_path_buf());
        }
    }
    let mut staged_files = Vec::new();
    for staged in files {
        if report.entries.saturating_add(staged_files.len() as u64) >= req.limits.max_entries {
            return Err(ExtractError("RESOURCE_LIMIT").into());
        }
        let size = fs::metadata(&staged)?.len();
        report.bytes = report
            .bytes
            .checked_add(size)
            .ok_or_else(|| anyhow!("byte limit overflow"))?;
        if report.bytes > req.limits.max_bytes {
            return Err(ExtractError("RESOURCE_LIMIT").into());
        }
        let relative = staged
            .strip_prefix(&extraction_root)
            .map_err(|_| anyhow!("invalid extracted path"))?;
        let rel = safe_rel(relative)?;
        staged_files.push((staged, rel));
    }
    deliver_staged_files(&staged_files, dest, req, depth, report, protected)?;
    Ok(())
}

fn extract_compact_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    report: &mut Report,
    protected: &[PathBuf],
) -> Result<()> {
    let base = dest
        .parent()
        .ok_or_else(|| anyhow!("missing result directory"))?;
    checked_directory(base)?;
    let stage = staging_dir(req, base, ".quickextract-compact-")?;
    let stage_dest = stage.path().join("result");
    let mut staged_report = Report {
        bytes: report.bytes,
        entries: report.entries,
        ..Default::default()
    };
    let extraction = extract_archive(src, &stage_dest, req, 0, &mut staged_report, protected);
    let files: Vec<PathBuf> = staged_report
        .outputs
        .iter()
        .map(|file| {
            Path::new(file)
                .strip_prefix(public_path(&stage_dest))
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
        commit_file(&source, &output, req.overwrite, protected)?;
        report.outputs.push(public_path(&output));
        report.entries += 1;
    }
    report.bytes = staged_report.bytes;
    report.archive_count += staged_report.archive_count;
    report.skipped += staged_report.skipped;
    report.filtered += staged_report.filtered;
    report.threshold_skipped += staged_report.threshold_skipped;
    report.password_verified |= staged_report.password_verified;
    if staged_report.engine == "rust-zip+7zip" || staged_report.engine == "rust-zip+sevenz-rust2" {
        report.engine = staged_report.engine;
    }
    extraction
}

fn extract_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    depth: u32,
    report: &mut Report,
    protected: &[PathBuf],
) -> Result<()> {
    let kind = detect_archive(src)?
        .ok_or_else(|| anyhow!("not a supported archive: {}", src.display()))?;
    match kind {
        ArchiveKind::Zip => extract_zip_archive(src, dest, req, depth, report, protected),
        ArchiveKind::SevenZip | ArchiveKind::Rar => {
            extract_7zip_archive(src, dest, req, depth, report, protected)
        }
    }
}

fn extract_split_group(
    manifest: &Path,
    dest: &Path,
    req: &Request,
    report: &mut Report,
    protected: &[PathBuf],
) -> Result<()> {
    // Restore and fully unpack into a private tree first. In particular, no
    // earlier ZIP entry is published when a later volume or entry fails.
    let stage = staging_dir(req, dest.parent().unwrap_or(dest), ".quickextract-split-")?;
    let restored_dir = stage.path().join("restored");
    fs::create_dir(&restored_dir)?;
    let parts = split::source_paths(manifest)?;
    let restore_len = parts.iter().try_fold(0u64, |sum, part| {
        sum.checked_add(fs::metadata(part)?.len()).ok_or_else(|| anyhow::Error::new(ExtractError("RESOURCE_LIMIT")))
    })?;
    check_space(&restored_dir, restore_len, true)?;
    let archive = split::restore(manifest, &restored_dir)?;
    let extracted_dir = stage.path().join("extracted");
    let mut staged_report = Report {
        bytes: report.bytes,
        entries: report.entries,
        ..Default::default()
    };
    extract_archive(&archive, &extracted_dir, req, 0, &mut staged_report, protected)?;
    let stage_canonical = resolved_path(&extracted_dir)?;
    let files: Vec<PathBuf> = staged_report.outputs.iter().map(|name| {
        resolved_path(Path::new(name))?.strip_prefix(&stage_canonical)
            .map(Path::to_path_buf).map_err(|_| anyhow!("invalid staged result path"))
    }).collect::<Result<_>>()?;
    let target_paths = if req.compact_dirs {
        organize::compact_paths(&files, false)
    } else {
        files.clone()
    };
    for (rel, output_rel) in files.iter().zip(target_paths.iter()) {
        let staged = extracted_dir.join(rel);
        let out = dest.join(output_rel);
        if out.exists() && !req.overwrite {
            report.skipped += 1;
            continue;
        }
        commit_file(&staged, &out, req.overwrite, protected)?;
        report.outputs.push(public_path(&out));
        report.entries += 1;
    }
    report.bytes = staged_report.bytes;
    report.archive_count += staged_report.archive_count;
    report.skipped += staged_report.skipped;
    report.filtered += staged_report.filtered;
    report.threshold_skipped += staged_report.threshold_skipped;
    report.password_verified |= staged_report.password_verified;
    if !staged_report.engine.is_empty() { report.engine = staged_report.engine; }
    Ok(())
}

fn bare_numbered_volume(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return false; };
    let Some((stem, suffix)) = name.rsplit_once('.') else { return false; };
    if !(3..=4).contains(&suffix.len()) || !suffix.bytes().all(|digit| digit.is_ascii_digit()) {
        return false;
    }
    let Ok(number) = suffix.parse::<u32>() else { return false; };
    // A complete archive may legitimately be named `source.123`. Only a
    // `.001` or another numbered file with a real `.001` sibling is
    // identifiable as an unmanifested physical-volume group.
    (number == 1 || number > 1 && path.with_file_name(format!("{stem}.{:0width$}", 1, width = suffix.len())).exists())
        && !ZipArchive::new(match File::open(path) { Ok(file) => file, Err(_) => return false }).is_ok()
}

fn extract_inner(req: &Request) -> Result<Report> {
    if !req.input.exists() {
        return Err(ExtractError("INPUT_NOT_FOUND").into());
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
    let output_inside_input = input_canonical.is_dir() && output_absolute.starts_with(&input_canonical);
    // Only an explicit choice creates an outer result folder. Never mark the
    // requested output root or adopt a pre-existing unmarked user folder.
    let result_root = if req.create_result_folder {
        choose_equal_result_root(&output_absolute)?
    } else {
        output_absolute.clone()
    };
    let input_is_dir = input_canonical.is_dir();
    let generated = if input_is_dir && output_inside_input && req.direct_output && result_root.is_dir() {
        load_generated_index(&result_root)?
    } else {
        Vec::new()
    };
    let skip_result_root = if output_inside_input && result_root != input_canonical && is_result_marker_dir(&result_root) {
        Some(result_root.clone())
    } else {
        None
    };
    let sources: Vec<PathBuf> = if input_is_dir {
        let mut found = Vec::new();
        let mut seen_manifests = std::collections::HashSet::new();
        for entry in WalkDir::new(&input_canonical)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if let Some(root) = skip_result_root.as_ref() {
                    if entry.path().starts_with(root) {
                        return false;
                    }
                }
                if entry.file_type().is_dir() {
                    let name = entry.file_name().to_string_lossy();
                    let legacy_stage = (name.starts_with(".qe-s-") || name.starts_with(".qe-c-"))
                        && name.len() == 12 && name.as_bytes()[6..].iter().all(u8::is_ascii_alphanumeric);
                    if name == ".quickextract-cache" || legacy_stage
                        || req.temp_dir.as_ref().is_some_and(|temp| entry.path() == temp) {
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
            if metadata.is_file() {
                if let Some(manifest) = split::manifest_for(path) {
                    if seen_manifests.insert(manifest.clone()) {
                        found.push(manifest);
                    }
                    continue;
                }
                if bare_numbered_volume(path) || detect_archive(path)?.is_none() {
                    continue;
                }
                if generated.iter().any(|record| {
                    path.strip_prefix(&result_root).ok().is_some_and(|rel| {
                        public_path(rel).replace('\\', "/") == record.path && generated_archive_matches(path, record)
                    })
                }) {
                    continue;
                }
                found.push(path.to_path_buf());
            }
        }
        found
    } else {
        if let Some(manifest) = split::manifest_for(&input_canonical) {
            vec![manifest]
        } else {
            if bare_numbered_volume(&input_canonical) || detect_archive(&input_canonical)?.is_none() {
                return Err(anyhow!("input is not a supported archive or a complete volume group"));
            }
            vec![input_canonical.clone()]
        }
    };
    let mut report = Report {
        engine: "rust-zip".into(),
        result_root: public_path(&result_root),
        source_count: sources.len() as u64,
        ..Default::default()
    };
    if !sources.is_empty() {
        let preparation = (|| -> Result<()> {
            probe_output(&req.output)?;
            if let Some(temp) = &req.temp_dir {
                probe_output(temp)?;
            }
            checked_directory(&output_absolute).with_context(|| {
                format!("prepare output directory {}", output_absolute.display())
            })?;
            if req.create_result_folder {
                // The selected folder is new or already ours; never mark a user folder.
                checked_directory(&result_root).with_context(|| {
                    format!("prepare result directory {}", result_root.display())
                })?;
                create_result_marker(&result_root)?;
            }
            Ok(())
        })();
        if let Err(error) = preparation {
            let code = error_code(&error);
            report.failures = report.source_count;
            report.error_code = Some(code.into());
            report.outcome = "failed".into();
            report.message = format!(
                "输出准备失败：{} 个归档未能解压；{}",
                report.failures,
                issue_message(code)
            );
            report.issues = sources
                .iter()
                .map(|src| {
                    let rel = if input_is_dir {
                        src.strip_prefix(&input_canonical).unwrap_or(src.as_path())
                    } else {
                        src.file_name().map(Path::new).unwrap_or(src.as_path())
                    };
                    Issue {
                        source: public_path(rel),
                        code: code.into(),
                        message: issue_message(code).into(),
                        stage: "probe".into(),
                    }
                })
                .collect();
            return Ok(report);
        }
    }
    let mut protected: Vec<PathBuf> = sources.iter().map(|source| resolved_path(source)).collect::<Result<_>>()?;
    for source in &sources {
        if split::manifest_for(source).is_some() {
            // Missing/tampered members fail as an issue for this group, never
            // fall back to extracting an individual numbered volume.
            if let Ok(members) = split::source_paths(source) {
                protected.extend(members);
            }
        }
    }
    let mut sources_to_delete = Vec::new();
    let mut generated_records = generated;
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
        let dest = if req.direct_output {
            result_root.clone()
        } else {
            let parent = rel.parent().unwrap_or(Path::new(""));
            let stem = rel.file_name().and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".qesplit.json"))
                .map(OsString::from)
                .or_else(|| rel.file_stem().map(|name| name.to_os_string()))
                .ok_or_else(|| anyhow!("invalid source name"))?;
            branch_destination(&result_root, &parent.join(stem))?
        };
        // A source at a destination path must never turn into an output directory.
        if protected.iter().any(|source| *source == resolved_path(&dest).unwrap_or_default()) {
            return Err(anyhow!("refusing to replace an input archive with a directory"));
        }
        if !req.direct_output {
            checked_directory(&dest)?;
            create_result_marker(&dest)?;
        }
        let before = fs::metadata(&src)?;
        let before_len = before.len();
        let before_time = before.modified().ok();
        let skipped_before = report.skipped;
        let outputs_before = report.outputs.len();
        let split_group = split::manifest_for(&src).is_some();
        let operation = if split_group {
            extract_split_group(&src, &dest, req, &mut report, &protected)
        } else if req.compact_dirs {
            extract_compact_archive(&src, &dest, req, &mut report, &protected)
        } else {
            extract_archive(&src, &dest, req, 0, &mut report, &protected)
        };
        // A later entry may fail after earlier files were safely published.
        // Still index any archive that actually landed, so reruns cannot mistake
        // such a partial result for a new source.
        // Record only real newly committed archive outputs, never a skipped or
        // previously existing file. A changed output no longer matches on rerun.
        if input_is_dir && output_inside_input && req.direct_output {
            let mut changed = false;
            for name in &report.outputs[outputs_before..] {
                let path = resolved_path(Path::new(name))?;
                if let Ok(rel) = path.strip_prefix(&result_root) {
                    if detect_archive(&path)?.is_some() {
                        let (size, crc32) = checksum(&path)?;
                        let key = public_path(rel).replace('\\', "/");
                        generated_records.retain(|item| item.path != key);
                        generated_records.push(GeneratedArchive { path: key, size, crc32 });
                        changed = true;
                    }
                }
            }
            if changed {
                if let Err(error) = save_generated_index(&result_root, &generated_records) {
                    report.failures += 1;
                    let code = error_code(&error);
                    report.issues.push(Issue {
                        source: public_path(&rel), code: code.into(),
                        message: issue_message(code).into(), stage: "extract".into(),
                    });
                    continue;
                }
            }
        }
        if let Err(error) = operation {
            let code = error_code(&error);
            report.failures += 1;
            report.issues.push(Issue {
                source: public_path(&rel),
                code: code.into(),
                message: issue_message(code).into(),
                stage: "extract".into(),
            });
            continue;
        }
        let unchanged = fs::metadata(&src)
            .map(|metadata| metadata.len() == before_len && metadata.modified().ok() == before_time)
            .unwrap_or(false);
        if req.delete_source
            && !split_group
            && report.skipped == skipped_before
            && report.outputs.len() > outputs_before
            && unchanged
        {
            sources_to_delete.push(src);
        }
    }
    report.error_code = report.issues.first().map(|issue| issue.code.clone());
    let (outcome, message) = if report.failures > 0 && report.outputs.is_empty() {
        (
            "failed",
            format!(
                "解压失败：{} 个归档失败，{} 个文件已输出",
                report.failures,
                report.outputs.len()
            ),
        )
    } else if report.failures > 0 {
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

/// Always return a safe, structured failure for extraction requests, including
/// errors before source discovery. Never expose input paths or raw engine diagnostics.
pub fn extract(req: &Request) -> Result<Report> {
    // The ZIP reader holds decompression frames across nested archives. Run
    // deep requests on a bounded, explicitly sized worker stack rather than
    // relying on the caller's often-1-MiB thread stack. This bound allows the
    // documented 20 layers without permitting unbounded stack allocation.
    let result = if req.limits.max_depth >= 12 {
        if req.limits.max_depth > 128 {
            Err(ExtractError("RESOURCE_LIMIT").into())
        } else {
            let owned = req.clone();
            match std::thread::Builder::new()
                .name("quickextract-deep-unpack".into())
                .stack_size(16 * 1024 * 1024)
                .spawn(move || extract_inner(&owned))
            {
                Ok(worker) => worker.join().map_err(|_| anyhow!("deep unpack worker panicked"))?,
                Err(error) => Err(error.into()),
            }
        }
    } else {
        extract_inner(req)
    };
    match result {
        Ok(report) => Ok(report),
        Err(error) => {
            let code = error_code(&error);
            let source = req
                .input
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(Report {
                engine: "rust-zip".into(),
                outcome: "failed".into(),
                message: issue_message(code).into(),
                failures: 1,
                source_count: if code == "INPUT_NOT_FOUND" { 0 } else { 1 },
                error_code: Some(code.into()),
                issues: vec![Issue {
                    source,
                    code: code.into(),
                    message: issue_message(code).into(),
                    stage: "prepare".into(),
                }],
                ..Default::default()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;
    use zip::unstable::write::FileOptionsExt;

    fn request(input: &Path, output: &Path) -> Request {
        Request {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            password: None,
            layer_passwords: Vec::new(),
            overwrite: false,
            limits: Limits::default(),
            media: Media::Image,
            keep_other: true,
            delete_source: false,
            engine: Some("auto".into()),
            nested_min_bytes: 0,
            compact_dirs: false,
            create_result_folder: false,
            direct_output: false,
            temp_dir: None,
        }
    }

    #[test]
    fn nested_archives_accept_distinct_passwords_and_legacy_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let inner = temp.path().join("inner.zip");
        let mut zip = zip::ZipWriter::new(File::create(&inner).unwrap());
        zip.start_file("note.txt", SimpleFileOptions::default().with_deprecated_encryption(b"inner-key")).unwrap();
        zip.write_all(b"inside").unwrap();
        zip.finish().unwrap();
        let outer = temp.path().join("outer.zip");
        let mut zip = zip::ZipWriter::new(File::create(&outer).unwrap());
        zip.start_file("child.zip", SimpleFileOptions::default().with_deprecated_encryption(b"outer-key")).unwrap();
        zip.write_all(&fs::read(&inner).unwrap()).unwrap();
        zip.finish().unwrap();
        let mut req = request(&outer, &temp.path().join("result"));
        req.layer_passwords = vec!["outer-key".into(), "inner-key".into()];
        let report = extract(&req).unwrap();
        assert_eq!(report.outcome, "completed", "{report:?}");
        assert!(report.password_verified);
        assert_eq!(fs::read(temp.path().join("result/outer/child.zip/note.txt")).unwrap(), b"inside");
        req.layer_passwords[1] = "incorrect".into();
        let wrong = extract(&Request { output: temp.path().join("wrong"), ..req.clone() }).unwrap();
        assert_eq!(wrong.outcome, "failed", "{wrong:?}");
        assert_eq!(wrong.error_code.as_deref(), Some("WRONG_PASSWORD"));
        assert!(!temp.path().join("wrong/outer/child.zip/note.txt").exists());
        let mut legacy = request(&inner, &temp.path().join("legacy"));
        legacy.password = Some("inner-key".into());
        assert_eq!(extract(&legacy).unwrap().outcome, "completed");
        legacy.output = temp.path().join("empty-slot");
        legacy.layer_passwords = vec![String::new()];
        assert_eq!(extract(&legacy).unwrap().error_code.as_deref(), Some("PASSWORD_REQUIRED"));
    }

    #[test]
    fn valid_outer_zip_wins_over_embedded_seven_zip_signature() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("payload.txt");
        fs::write(&data, b"inner").unwrap();
        let seven = temp.path().join("inner.7z");
        codec::create(&seven, "7z", "store", Some("secret"), true,
            &[(data, "payload.txt".into())]).unwrap();
        let zip = temp.path().join("outer.zip");
        codec::create(&zip, "zip", "store", None, false,
            &[(seven, "inner.7z".into())]).unwrap();
        assert_eq!(prefix_archive_kind(&fs::read(&zip).unwrap()).unwrap().0, ArchiveKind::SevenZip);
        assert_eq!(detect_archive(&zip).unwrap(), Some(ArchiveKind::Zip));
        let report = extract(&Request {
            layer_passwords: vec![String::new(), "secret".into()],
            ..request(&zip, &temp.path().join("result"))
        }).unwrap();
        assert_eq!(report.outcome, "completed", "{report:?}");
        assert_eq!(report.archive_count, 2);
    }

    #[test]
    fn mixed_five_layers_and_twenty_zip_layers_roundtrip() {
        for layers in [5usize, 20] {
            let temp = tempfile::tempdir().unwrap();
            let original = temp.path().join("照片 测试 文件.txt");
            fs::write(&original, b"hello").unwrap();
            let mut inner = original;
            let mut inner_name = "照片/测试 文件.txt".to_owned();
            let mut levels = Vec::new();
            for layer in (0..layers).rev() {
                let seven_zip = layers == 5 && matches!(layer, 1 | 4);
                let encrypted = layers == 5 && matches!(layer, 0 | 1 | 4);
                let extension = if seven_zip { "7z" } else { "zip" };
                let name = format!("材料{layer}.data.{extension}");
                let output = temp.path().join(format!("layer-{layer}.{extension}"));
                let password = encrypted.then(|| format!("test-{layer}"));
                codec::create(&output, extension, "store", password.as_deref(),
                    seven_zip && encrypted, &[(inner.clone(), inner_name)])
                    .unwrap();
                levels.push(password.unwrap_or_default());
                inner = output;
                inner_name = name;
            }
            let mut req = request(&inner, &temp.path().join("out"));
            req.limits.max_depth = layers as u32;
            req.layer_passwords = levels.into_iter().rev().collect();
            let done = extract(&req).unwrap();
            assert_eq!(done.outcome, "completed", "layers={layers}: {done:?}");
            assert_eq!(done.archive_count, layers as u64, "{done:?}");
            assert_eq!(done.outputs.len(), 1, "{done:?}");
            assert_eq!(fs::read(&done.outputs[0]).unwrap(), b"hello");
            if layers == 5 {
                req.output = temp.path().join("wrong");
                req.layer_passwords[4] = "wrong".into();
                let wrong = extract(&req).unwrap();
                assert_eq!(wrong.outcome, "failed", "{wrong:?}");
                assert_eq!(wrong.error_code.as_deref(), Some("DECRYPTION_FAILED"));
            }
            req.output = temp.path().join("limited");
            if layers == 5 { req.layer_passwords[4] = "test-4".into(); }
            req.limits.max_depth = (layers - 1) as u32;
            let limited = extract(&req).unwrap();
            assert_eq!(limited.outcome, "failed", "{limited:?}");
            assert_eq!(limited.error_code.as_deref(), Some("RESOURCE_LIMIT"));
        }
    }

    #[test]
    fn split_group_is_once_only_and_keeps_sources_on_missing_volume() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("input");
        fs::create_dir(&root).unwrap();
        let archive = root.join("split.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("payload.bin", SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        zip.write_all(&vec![42u8; 2 * 1024 * 1024 + 53]).unwrap();
        zip.finish().unwrap();
        let parts = split::write_parts(&archive, 1024 * 1024).unwrap();
        let original = fs::read(&archive).unwrap();
        fs::remove_file(&archive).unwrap();
        let mut req = request(&root, &temp.path().join("result"));
        req.delete_source = true;
        let report = extract(&req).unwrap();
        assert_eq!(report.outcome, "completed", "{report:?}");
        assert_eq!(report.source_count, 1);
        assert_eq!(report.archive_count, 1);
        assert_eq!(fs::read(temp.path().join("result/split.zip/payload.bin")).unwrap().len(), 2 * 1024 * 1024 + 53);
        assert!(parts.iter().all(|path| path.is_file()));
        let explicit = extract(&Request { input: parts[0].clone(), output: temp.path().join("single"), ..req.clone() }).unwrap();
        assert_eq!(explicit.source_count, 1);
        assert_eq!(explicit.outcome, "completed", "{explicit:?}");
        fs::remove_file(&parts[1]).unwrap();
        let failed = extract(&Request { output: temp.path().join("missing"), ..req }).unwrap();
        assert_eq!(failed.outcome, "failed", "{failed:?}");
        assert!(failed.outputs.is_empty());
        assert!(parts[0].is_file());
        assert_eq!(fs::read(&parts[0]).unwrap(), original[..1024 * 1024]);
    }

    #[test]
    fn probe_missing_output_uses_existing_parent_and_cleans_up() {
        let temp = tempfile::tempdir().unwrap();
        let desired = temp.path().join("not-yet-created/deeper");
        let bytes = probe_output(&desired).unwrap();
        assert!(bytes > 0);
        assert!(!desired.exists());
        assert!(fs::read_dir(temp.path()).unwrap().next().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_verbatim_paths_preserve_unc_and_both_move_arguments() {
        let unc = Path::new(r"\\server\share\directory");
        assert_eq!(
            extended_absolute_path(unc).unwrap(),
            Path::new(r"\\?\UNC\server\share\directory")
        );
        assert_eq!(
            extended_absolute_path(Path::new(r"\\?\UNC\server\share\directory")).unwrap(),
            Path::new(r"\\?\UNC\server\share\directory")
        );
        let temp = tempfile::tempdir().unwrap();
        let from = temp.path().join("from");
        let to = temp.path().join("to");
        fs::write(&from, b"move").unwrap();
        move_same_volume(&from, &to, false).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"move");
        assert!(extended_absolute_path(&to)
            .unwrap()
            .to_string_lossy()
            .starts_with(r"\\?\"));
    }

    #[cfg(windows)]
    #[test]
    fn probes_and_moves_paths_longer_than_260_and_500() {
        let temp = tempfile::tempdir().unwrap();
        let mut root = extended_absolute_path(temp.path()).unwrap();
        for (index, minimum) in [260, 500].into_iter().enumerate() {
            while root.as_os_str().len() < minimum + 40 {
                root.push("abcdefghijklmnopqrstuvwx");
                fs::create_dir_all(&root).unwrap();
            }
            let desired = root.join("not-created/output");
            let probe = probe_output_diagnostic(&desired);
            assert!(probe.ok, "{minimum}: {:?}", probe.steps);
            assert!(!desired.exists());
            let source = root.join(format!("from-{index}"));
            let destination = root.join(format!("destination-{index}"));
            fs::write(&source, b"long path payload").unwrap();
            move_same_volume(&source, &destination, false).unwrap();
            assert_eq!(fs::read(&destination).unwrap(), b"long path payload");
            assert!(available_space(&root).unwrap() > 0);
            assert_eq!(resolved_path(&destination).unwrap(), destination);
        }
    }

    #[test]
    fn probe_reports_individual_steps_without_touching_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("keep");
        fs::write(&original, b"untouched").unwrap();
        let result = probe_output_diagnostic(temp.path());
        assert!(result.ok, "{:?}", result.steps);
        assert_eq!(result.steps.len(), 7);
        assert!(result.steps.iter().all(|step| step.ok == Some(true)));
        assert_eq!(fs::read(original).unwrap(), b"untouched");
        let bad = probe_output_diagnostic(&temp.path().join("keep/child"));
        assert!(!bad.ok);
        assert_eq!(bad.steps[0].ok, Some(false));
        assert!(bad.steps[1..6].iter().all(|step| step.ok.is_none()));
        assert_eq!(fs::read(temp.path().join("keep")).unwrap(), b"untouched");
    }

    #[test]
    fn extraction_with_separate_temp_directory_preserves_existing_target() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("archive.zip");
        let output = temp.path().join("output");
        let scratch = temp.path().join("scratch");
        fs::create_dir(&scratch).unwrap();
        let mut zip = zip::ZipWriter::new(File::create(&source).unwrap());
        zip.start_file("note.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"new payload").unwrap();
        zip.finish().unwrap();
        fs::create_dir_all(&output).unwrap();
        let target = output.join("note.txt");
        fs::write(&target, b"original payload").unwrap();
        let mut req = request(&source, &output);
        req.direct_output = true;
        req.temp_dir = Some(scratch.clone());
        let skipped = extract(&req).unwrap();
        assert_eq!(skipped.skipped, 1);
        assert_eq!(fs::read(&target).unwrap(), b"original payload");
        req.overwrite = true;
        let done = extract(&req).unwrap();
        assert_eq!(done.outputs.len(), 1);
        assert_eq!(fs::read(&target).unwrap(), b"new payload");
        assert!(source.exists());
        assert!(fs::read_dir(&scratch).unwrap().next().is_none());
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

    fn write_test_archive(path: &Path, name: &str, content: &[u8]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn four_output_modes_keep_archive_names_and_user_directories_safe() {
        for same in [false, true] {
            for direct in [false, true] {
                for outer in [false, true] {
                    let root = tempfile::tempdir().unwrap();
                    let input = root.path().join("input");
                    fs::create_dir(&input).unwrap();
                    let archive = input.join("A.zip");
                    write_test_archive(&archive, "image.png", b"GIF89a-payload");
                    let output = if same { input.clone() } else { root.path().join("output") };
                    let mut req = request(&input, &output);
                    req.direct_output = direct;
                    req.create_result_folder = outer;
                    let report = extract(&req).unwrap();
                    assert_eq!(report.outcome, "completed", "same={same} direct={direct} outer={outer}: {report:?}");
                    let base = if outer { output.join("解压结果") } else { output.clone() };
                    let target = if direct { base.join("image.png") } else { base.join("A/image.png") };
                    assert_eq!(fs::read(&target).unwrap(), b"GIF89a-payload");
                    assert_eq!(archive_kind_from_head(&fs::read(&archive).unwrap()), Some(ArchiveKind::Zip));
                    if !outer { assert!(!output.join("解压结果").exists()); }
                    if same { assert!(!output.join(RESULT_MARKER).exists()); }
                    let again = extract(&req).unwrap();
                    assert_eq!(again.source_count, 1, "same={same} direct={direct} outer={outer}: {again:?}");
                    assert!(again.outputs.is_empty(), "{again:?}");
                }
            }
        }
    }

    #[test]
    fn direct_same_directory_index_excludes_only_matching_generated_archive() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let original = dir.join("A.zip");
        let mut inner = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut inner);
            zip.start_file("image.png", SimpleFileOptions::default()).unwrap();
            zip.write_all(b"GIF89a-payload").unwrap();
            zip.finish().unwrap();
        }
        write_test_archive(&original, "inner.zip", inner.get_ref());
        let mut req = request(dir, dir);
        req.direct_output = true;
        req.nested_min_bytes = 1024 * 1024;
        let first = extract(&req).unwrap();
        assert_eq!(first.outcome, "completed", "{first:?}");
        assert!(dir.join("inner.zip").is_file());
        assert!(dir.join(GENERATED_INDEX).is_file());
        let second = extract(&req).unwrap();
        assert_eq!(second.source_count, 1, "{second:?}");
        assert_eq!(second.skipped, 1);
        write_test_archive(&dir.join("inner.zip"), "changed.txt", b"changed");
        let replacement = fs::read(dir.join("inner.zip")).unwrap();
        let third = extract(&req).unwrap();
        assert_eq!(third.source_count, 2, "{third:?}");
        assert_eq!(third.outcome, "completed", "{third:?}");
        assert_eq!(third.skipped, 1, "{third:?}");
        assert_eq!(fs::read(dir.join("inner.zip")).unwrap(), replacement);
        assert_eq!(fs::read(dir.join("changed.txt")).unwrap(), b"changed");
        let explicit = extract(&request(&dir.join("inner.zip"), &dir.join("elsewhere"))).unwrap();
        assert_eq!(explicit.source_count, 1);
    }

    #[test]
    fn direct_overwrite_never_replaces_an_input_archive_or_deletes_source() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let source = dir.join("A.zip");
        write_test_archive(&source, "A.zip", b"not an archive");
        let original = fs::read(&source).unwrap();
        let mut req = request(dir, dir);
        req.direct_output = true;
        req.overwrite = true;
        req.delete_source = true;
        let report = extract(&req).unwrap();
        assert_eq!(report.outcome, "failed", "{report:?}");
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(report.outputs.len(), 0);
        assert!(!dir.join(GENERATED_INDEX).exists());
    }

    #[test]
    fn direct_index_name_conflict_does_not_modify_user_file_or_delete_source() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let source = dir.join("A.zip");
        write_test_archive(&source, "inner.zip", b"plain");
        let original = fs::read(&source).unwrap();
        fs::write(dir.join(GENERATED_INDEX), b"owned by user").unwrap();
        let mut req = request(dir, dir);
        req.direct_output = true;
        req.delete_source = true;
        let report = extract(&req).unwrap();
        assert_eq!(report.outcome, "failed", "{report:?}");
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read(dir.join(GENERATED_INDEX)).unwrap(), b"owned by user");
        assert!(!dir.join("inner.zip").exists());
    }

    #[test]
    fn existing_user_branch_is_not_adopted_or_marked() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("A.zip");
        let output = root.path().join("output");
        write_test_archive(&input, "image.png", b"GIF89a-test");
        fs::create_dir_all(output.join("A")).unwrap();
        fs::write(output.join("A/keep.txt"), b"untouched").unwrap();
        let report = extract(&request(&input, &output)).unwrap();
        assert_eq!(report.outcome, "completed", "{report:?}");
        assert!(!output.join("A/.quickextract-result").exists());
        assert_eq!(fs::read(output.join("A/keep.txt")).unwrap(), b"untouched");
        assert_eq!(fs::read(output.join("A_解压结果/image.png")).unwrap(), b"GIF89a-test");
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
        assert!(text.contains("工作进程无法写入，请更换可写输出目录"));
        assert!(text.contains("系统码 5"));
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
        assert!(output.join("disguised/nested/picture.mp4").is_file());
        assert!(!output.join("disguised/photo.jpg").exists());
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
            fs::read(output.join("outer/first.png")).unwrap(),
            b"first value"
        );
        config.overwrite = true;
        extract(&config).unwrap();
        assert_eq!(
            fs::read(output.join("outer/first.png")).unwrap(),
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
        assert!(output.join("source/note.txt").is_file());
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
        assert_eq!(report.result_root, public_path(&resolved_path(&input).unwrap()));
        assert!(report
            .result_root
            .starts_with(input.to_string_lossy().as_ref()));
        assert!(input.join("outer/image.png").is_file());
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
            fs::read(temp.path().join("output/clip/hello.txt")).unwrap(),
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
        config.layer_passwords = vec!["verify-me".into()];
        let report = extract(&config).unwrap();
        assert!(report.password_verified);
        assert_eq!(
            fs::read(temp.path().join("result/video/secret.txt")).unwrap(),
            b"secret payload"
        );
    }

    #[test]
    fn reservation_reports_distinct_cache_and_output_errors() {
        assert_eq!(error_code(&check_space_available(50, 40, 11, true).unwrap_err()), "CACHE_DISK_FULL");
        assert_eq!(error_code(&check_space_available(50, 40, 11, false).unwrap_err()), "OUTPUT_DISK_FULL");
        assert!(check_space_available(51, 40, 11, true).is_ok());
        assert_eq!(error_code(&check_space_available(u64::MAX, u64::MAX, 1, false).unwrap_err()), "OUTPUT_DISK_FULL");
    }

    #[test]
    fn managed_cache_is_skipped_but_user_task_folder_is_scanned() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("source");
        let output = temp.path().join("output");
        let user = input.join("task-资料");
        let cache = input.join(".quickextract-cache/task-123");
        fs::create_dir_all(&user).unwrap();
        fs::create_dir_all(&cache).unwrap();
        for path in [user.join("valid.zip"), cache.join("hidden.zip")] {
            let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
            zip.start_file("hello.txt", SimpleFileOptions::default()).unwrap();
            zip.write_all(b"hello").unwrap();
            zip.finish().unwrap();
        }
        let report = extract(&request(&input, &output)).unwrap();
        assert_eq!(report.source_count, 1);
        assert_eq!(report.outcome, "completed");
        assert!(output.join("task-资料/valid/hello.txt").is_file());
    }

    #[test]
    fn seven_zip_directory_headers_bind_each_stream_to_its_own_filename() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("sources");
        fs::create_dir_all(&directory).unwrap();
        let alpha = directory.join("alpha.jpg");
        let beta = directory.join("beta.jpg");
        let empty = directory.join("empty.jpg");
        fs::write(&alpha, b"alpha different bytes").unwrap();
        fs::write(&beta, b"beta bytes").unwrap();
        fs::write(&empty, b"").unwrap();
        let archive = temp.path().join("album.7z");
        codec::create(&archive, "7z", "store", Some("secret"), true,
            &[(directory.clone(), "album".into()),
              (directory.clone(), "album/nested".into()),
              (alpha, "album/alpha.jpg".into()),
              (beta, "album/nested/beta.jpg".into()),
              (empty, "album/nested/empty.jpg".into())]).unwrap();
        let mut check_order = sevenz_rust2::ArchiveReader::open(&archive, sevenz_rust2::Password::new("secret")).unwrap();
        assert!(check_order.archive().files[0].is_directory);
        let mut decoded_order = Vec::new();
        check_order.for_each_entries(|entry, _| {
            decoded_order.push((entry.name.clone(), entry.is_directory));
            Ok(true)
        }).unwrap();
        assert!(!decoded_order[0].1, "streamed files should precede no-stream directories");
        for compact in [false, true] {
            let output = temp.path().join(if compact { "compact" } else { "normal" });
            let mut req = request(&archive, &output);
            req.compact_dirs = compact;
            req.password = Some("secret".into());
            let report = extract(&req).unwrap();
            assert_eq!(report.outcome, "completed", "{report:?}");
            assert!(report.password_verified);
            let prefix = if compact { "album" } else { "album/album" };
            assert_eq!(fs::read(output.join(prefix).join("alpha.jpg")).unwrap(), b"alpha different bytes");
            assert_eq!(fs::read(output.join(prefix).join("nested/beta.jpg")).unwrap(), b"beta bytes");
            assert_eq!(fs::read(output.join(prefix).join("nested/empty.jpg")).unwrap(), b"");
        }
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
        assert!(output.join("outer/image.png").is_file());
        let second = extract(&config).unwrap();
        assert_eq!(second.outcome, "skipped");
        assert!(second.outputs.is_empty());
    }

    #[test]
    fn evidence_classification_rejects_ambiguous_password_and_filename_text() {
        assert_eq!(
            seven_zip_error(
                "Break signaled\nEnter password (will not be echoed):",
                false
            ),
            "PASSWORD_REQUIRED"
        );
        assert_eq!(
            seven_zip_error("Data Error in file.txt\nWrong password?", true),
            "DECRYPTION_FAILED"
        );
        assert_eq!(
            seven_zip_error(
                "Headers Error\nCannot open encrypted archive. Wrong password?",
                true
            ),
            "DECRYPTION_FAILED"
        );
        assert_eq!(
            seven_zip_error(
                "ERROR: Data Error in encrypted file. Wrong password? : picture.png",
                true
            ),
            "DECRYPTION_FAILED"
        );
        assert_eq!(seven_zip_error("Wrong password", true), "WRONG_PASSWORD");
        assert_eq!(
            seven_zip_error("Error in wrong password.txt\nData Error", true),
            "ARCHIVE_CORRUPTED"
        );
        assert_eq!(
            seven_zip_error("Unexpected end of archive", true),
            "ARCHIVE_CORRUPTED"
        );
    }

    #[test]
    fn all_failed_retains_safe_failure_report_and_partial_outputs() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir(&input).unwrap();
        for name in ["a.zip", "b.zip"] {
            let mut zip = zip::ZipWriter::new(File::create(input.join(name)).unwrap());
            zip.start_file("file.txt", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"payload").unwrap();
            zip.finish().unwrap();
        }
        let mut req = request(&input, &output);
        req.limits.max_entries = 0;
        let failed = extract(&req).unwrap();
        assert_eq!(failed.outcome, "failed");
        assert_eq!(failed.failures, 2);
        assert!(failed.outputs.is_empty());
        assert_eq!(failed.issues.len(), 2);
        assert_eq!(failed.issues[0].source, "a.zip");
        assert_eq!(failed.error_code.as_deref(), Some("RESOURCE_LIMIT"));
        assert!(failed.issues.iter().all(|issue| !issue
            .message
            .contains(temp.path().to_string_lossy().as_ref())));
        fs::remove_file(input.join("b.zip")).unwrap();
        req.limits.max_entries = 1;
        let recovered = extract(&req).unwrap();
        assert_eq!(recovered.outcome, "completed");
    }

    #[test]
    fn missing_input_has_no_invented_archive_and_safe_message() {
        let temp = tempfile::tempdir().unwrap();
        let req = request(&temp.path().join("missing"), &temp.path().join("output"));
        let report = extract(&req).unwrap();
        assert_eq!(report.outcome, "failed");
        assert_eq!(report.source_count, 0);
        assert_eq!(report.error_code.as_deref(), Some("INPUT_NOT_FOUND"));
        assert!(report.message.contains("输入位置不存在"));
        assert!(!report
            .message
            .contains(temp.path().to_string_lossy().as_ref()));
    }

    #[test]
    fn probe_failure_retains_discovered_source_count_and_safe_issue() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        fs::create_dir(&input).unwrap();
        for name in ["a.zip", "b.zip"] {
            let mut zip = zip::ZipWriter::new(File::create(input.join(name)).unwrap());
            zip.start_file("file.txt", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"payload").unwrap();
            zip.finish().unwrap();
        }
        let not_directory = temp.path().join("not-a-directory");
        fs::write(&not_directory, b"preserve").unwrap();
        let mut req = request(&input, &temp.path().join("result"));
        req.temp_dir = Some(not_directory.clone());
        let report = extract(&req).unwrap();
        assert_eq!(report.outcome, "failed");
        assert_eq!(report.source_count, 2);
        assert_eq!(report.failures, 2);
        assert_eq!(report.error_code.as_deref(), Some("OUTPUT_NOT_DIRECTORY"));
        assert!(report.issues.iter().all(|issue| issue.stage == "probe"
            && issue.code == "OUTPUT_NOT_DIRECTORY"
            && issue.message.contains("不是目录")
            && !issue
                .message
                .contains(temp.path().to_string_lossy().as_ref())));
        assert_eq!(fs::read(not_directory).unwrap(), b"preserve");
    }

    #[test]
    fn compact_mode_does_not_hide_failed_archive() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("nested.zip");
        let mut zip = zip::ZipWriter::new(File::create(&source).unwrap());
        zip.start_file("nested/item.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"payload").unwrap();
        zip.finish().unwrap();
        let mut req = request(&source, &temp.path().join("result"));
        req.compact_dirs = true;
        req.limits.max_entries = 0;
        let report = extract(&req).unwrap();
        assert_eq!(report.outcome, "failed");
        assert_eq!(report.error_code.as_deref(), Some("RESOURCE_LIMIT"));
        assert_eq!(report.failures, 1);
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
        let report = extract(&config).unwrap();
        assert_eq!(report.outcome, "failed");
        assert_eq!(report.failures, 1);
        assert_eq!(report.issues[0].source, "nested.123");
        assert!(archive.is_file());
    }
}
