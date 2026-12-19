use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    env,
    io::SeekFrom,
    path::{Component, Path as FsPath, PathBuf},
    process::Stdio,
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    fs,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{oneshot, Semaphore},
};
use tower_http::services::ServeDir;
const MAX_UPLOAD: usize = 2 * 1024 * 1024 * 1024;
const MAX_FILES: usize = 256;
const MAX_ACTIVE: usize = 4;
static TASK_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn allocate_task_workspace(scratch: &FsPath) -> std::io::Result<(String, TaskWorkspace)> {
    // create_dir is atomic; never adopt or delete an existing peer's workspace.
    for _ in 0..32 {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let sequence = TASK_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}-{stamp:x}-{sequence:x}", std::process::id());
        let dir = scratch.join(format!("t{:x}-{stamp:x}-{sequence:x}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((id, TaskWorkspace::new(dir))),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "cannot allocate private workspace"))
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}
#[derive(Clone, Serialize)]
struct Task {
    id: String,
    status: Status,
    error: Option<String>,
    error_code: Option<String>,
    report: Option<Value>,
    #[serde(skip)]
    directory: PathBuf,
    #[serde(skip)]
    compressed: bool,
}
struct Running {
    cancel: oneshot::Sender<()>,
}

// Only a workspace created by this request can be removed. In particular, never
// sweep the shared scratch directory (which other API instances can use).
struct TaskWorkspace {
    path: PathBuf,
    owned: bool,
}
impl TaskWorkspace {
    fn new(path: PathBuf) -> Self {
        Self { path, owned: true }
    }

    async fn cleanup(&mut self) -> std::io::Result<()> {
        let result = cleanup_path(&self.path).await;
        if result.is_ok() {
            self.owned = false;
        }
        result
    }

    async fn keep_result(&mut self, compression: bool) -> std::io::Result<()> {
        // Transfer ownership of the download directory before any fallible await:
        // a cleanup error or cancellation must never trigger Drop's full deletion.
        self.owned = false;
        let mut first_error = None;
        for name in if compression { &["i", "t", "organized"][..] } else { &["i", "o", "t", "organized"][..] } {
            if let Err(error) = cleanup_path(&self.path.join(name)).await {
                if first_error.is_none() { first_error = Some(error); }
            }
        }
        if let Some(error) = first_error { Err(error) } else { Ok(()) }
    }
}
impl Drop for TaskWorkspace {
    fn drop(&mut self) {
        if self.owned {
            let path = self.path.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    if let Err(error) = cleanup_path(&path).await {
                        eprintln!("Task workspace cleanup failed: {error}");
                    }
                });
            }
        }
    }
}

async fn cleanup_path(path: &FsPath) -> std::io::Result<()> {
    for attempt in 0..3 {
        match fs::symlink_metadata(path).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
            Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "task workspace is not a directory"));
            }
            Ok(_) => {}
        }
        match fs::remove_dir_all(path).await {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if attempt == 2 => return Err(e),
            Err(_) => tokio::time::sleep(Duration::from_millis(150 * (attempt + 1))).await,
        }
    }
    unreachable!()
}

async fn terminate_worker(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = child.wait().await;
}

// If an HTTP submit future is dropped while sending the worker its request,
// terminate and reap the worker before deleting its private workspace.
struct WorkerStartup {
    child: Option<tokio::process::Child>,
    workspace: Option<TaskWorkspace>,
}
impl Drop for WorkerStartup {
    fn drop(&mut self) {
        if let (Some(mut child), Some(mut workspace)) = (self.child.take(), self.workspace.take()) {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    terminate_worker(&mut child).await;
                    if let Err(error) = workspace.cleanup().await {
                        eprintln!("Task workspace cleanup failed: {error}");
                    }
                });
            }
        }
    }
}
#[derive(Clone)]
struct App {
    scratch: PathBuf,
    worker: PathBuf,
    tasks: Arc<Mutex<HashMap<String, Task>>>,
    children: Arc<Mutex<HashMap<String, Running>>>,
    slots: Arc<Semaphore>,
}
fn default_true() -> bool {
    true
}
#[derive(Deserialize)]
struct Config {
    password: Option<String>,
    #[serde(default)]
    layer_passwords: Vec<String>,
    #[serde(default)]
    compress: Option<Value>,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    limits: Limits,
    #[serde(default)]
    media: String,
    #[serde(default = "default_true")]
    keep_other: bool,
    #[serde(default)]
    nested_min_bytes: u64,
    #[serde(default)]
    compact_dirs: bool,
    #[serde(default = "default_true")]
    volume_enabled: bool,
    #[serde(default = "default_true")]
    volume_cross_dirs: bool,
    #[serde(default)]
    create_result_folder: bool,
    #[serde(default)]
    direct_output: bool,
    #[serde(default)]
    output_mode: Option<String>,
    #[serde(default)]
    organize: Option<Organize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Organize {
    mode: OrganizeMode,
    #[serde(default)]
    keep_top: bool,
    conflict: ConflictMode,
    #[serde(default)]
    clean_empty: bool,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum OrganizeMode {
    Smart,
    Flat,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ConflictMode {
    Skip,
    Rename,
}
#[derive(Serialize)]
struct ListedFile {
    index: usize,
    path: String,
    size: u64,
}
#[derive(Deserialize, Serialize, Default)]
struct Limits {
    max_bytes: u64,
    max_entries: u64,
    max_depth: u32,
}
fn bad(code: StatusCode, msg: impl ToString) -> Response {
    (code, Json(json!({"error":msg.to_string()}))).into_response()
}
async fn same_origin(headers: HeaderMap, req: axum::http::Request<Body>, next: Next) -> Response {
    if headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("cross-site") {
        return bad(StatusCode::FORBIDDEN, "cross-origin request rejected");
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let expected = format!("http://{host}");
        if origin != expected {
            return bad(StatusCode::FORBIDDEN, "cross-origin request rejected");
        }
    }
    next.run(req).await
}
fn safe_issue_code(code: &str) -> bool {
    matches!(
        code,
        "PASSWORD_REQUIRED"
            | "WRONG_PASSWORD"
            | "DECRYPTION_FAILED"
            | "NESTED_PASSWORD_ERROR"
            | "ARCHIVE_CORRUPTED"
            | "UNSUPPORTED_FORMAT"
            | "VOLUME_UNSUPPORTED"
            | "VOLUME_FIRST_MISSING"
            | "VOLUME_MISSING"
            | "VOLUME_AMBIGUOUS"
            | "VOLUME_INCOMPLETE"
            | "VOLUME_CHECKSUM_FAILED"
            | "VOLUME_ACCESS_DENIED"
            | "PART_MIXED"
            | "SPLIT_MANIFEST_INVALID"
            | "ACCESS_DENIED"
            | "INPUT_NOT_FOUND"
            | "OUTPUT_NOT_DIRECTORY"
            | "INDEX_CONFLICT"
            | "LOW_INTEGRITY"
            | "DISK_FULL"
            | "PATH_TOO_LONG"
            | "FILE_IN_USE"
            | "ENGINE_MISSING"
            | "RESOURCE_LIMIT"
            | "UNKNOWN_ERROR"
    )
}
fn safe_issue_message(code: &str) -> &'static str {
    match code {
        "PASSWORD_REQUIRED" => "归档需要密码",
        "WRONG_PASSWORD" => "密码错误",
        "DECRYPTION_FAILED" => "加密内容解密失败，请检查密码大小写及空格；也可能是文件损坏",
        "NESTED_PASSWORD_ERROR" => "嵌套归档需要不同密码或无法解密",
        "ARCHIVE_CORRUPTED" => "归档文件损坏或不完整",
        "UNSUPPORTED_FORMAT" => "不支持的归档格式",
        "VOLUME_UNSUPPORTED" => "不支持该原生分卷或加密格式",
        "VOLUME_FIRST_MISSING" => "分卷缺少首卷",
        "VOLUME_MISSING" | "VOLUME_INCOMPLETE" => "分卷不完整",
        "VOLUME_AMBIGUOUS" | "PART_MIXED" => "分卷候选不明确，拒绝混合",
        "VOLUME_CHECKSUM_FAILED" => "分卷校验失败",
        "VOLUME_ACCESS_DENIED" => "无法读取分卷",
        "SPLIT_MANIFEST_INVALID" => "分卷清单无效",
        "ACCESS_DENIED" => "无权访问文件或目录",
        "INPUT_NOT_FOUND" => "输入位置不存在，请检查路径或磁盘连接",
        "OUTPUT_NOT_DIRECTORY" => "输出或临时位置不是目录，请重新选择目录",
        "INDEX_CONFLICT" => "输出位置的解压索引被占用或损坏，请更换目录或手动检查该文件",
        "LOW_INTEGRITY" => "进程处于低完整性级别，请选择独立的可写输出目录",
        "DISK_FULL" => "磁盘可用空间不足",
        "PATH_TOO_LONG" => "文件路径过长",
        "FILE_IN_USE" => "文件正在被使用",
        "ENGINE_MISSING" => "解压引擎不可用",
        "RESOURCE_LIMIT" => "超过解压资源限制",
        _ => "解压失败，请检查文件和选项",
    }
}
fn sanitize_report(raw: &Value) -> Value {
    let number = |key: &str| raw.get(key).and_then(Value::as_u64).unwrap_or(0);
    let outcome = match raw.get("outcome").and_then(Value::as_str).unwrap_or("") {
        "failed" => "failed",
        "partial" => "partial",
        "completed" => "completed",
        "filtered" => "filtered",
        "skipped" => "skipped",
        "no_archives" => "no_archives",
        _ => "failed",
    };
    let issues: Vec<Value> = raw
        .get("issues")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|issue| {
            let source = issue.get("source")?.as_str()?.replace('\\', "/");
            let code = issue.get("code")?.as_str()?;
            if source.starts_with('/')
                || source
                    .split('/')
                    .any(|segment| segment.is_empty() || segment == "." || segment == "..")
                || !valid_rel(&source)
                || !safe_issue_code(code)
            {
                return None;
            }
            let stage = match issue.get("stage").and_then(Value::as_str) {
                Some("probe") => "probe",
                Some("prepare") => "prepare",
                _ => "extract",
            };
            let message = if stage == "probe" && code == "ACCESS_DENIED" {
                "输出位置无法写入，请选择独立的可写输出目录"
            } else {
                safe_issue_message(code)
            };
            Some(json!({"source":source,"code":code,"message":message,"stage":stage}))
        })
        .collect();
    let code = issues
        .first()
        .and_then(|item| item.get("code"))
        .and_then(Value::as_str);
    let failures = number("failures");
    let message = if code == Some("INPUT_NOT_FOUND") {
        safe_issue_message("INPUT_NOT_FOUND").to_string()
    } else if code == Some("LOW_INTEGRITY") {
        safe_issue_message("LOW_INTEGRITY").to_string()
    } else if code == Some("ACCESS_DENIED")
        && issues
            .first()
            .and_then(|issue| issue.get("stage"))
            .and_then(Value::as_str)
            == Some("probe")
    {
        "输出位置无法写入，请选择独立的可写输出目录".to_string()
    } else if failures > 0 {
        format!(
            "{}：{} 个归档失败，{} 个文件已输出",
            if outcome == "failed" {
                "解压失败"
            } else {
                "部分完成"
            },
            failures,
            number("entries")
        )
    } else {
        match outcome {
            "completed" => "解压完成",
            "skipped" => "文件已存在，没有新文件",
            "filtered" => "没有符合条件的文件",
            "no_archives" => "没有可解压的归档",
            _ => "解压失败",
        }
        .to_string()
    };
    let engine = match raw.get("engine").and_then(Value::as_str) {
        Some("rust-zip+7zip") => "rust-zip+7zip",
        _ => "rust-zip",
    };
    json!({"engine":engine,"entries":number("entries"),"bytes":number("bytes"),"archive_count":number("archive_count"),
        "source_count":number("source_count"),"skipped":number("skipped"),"threshold_skipped":number("threshold_skipped"),
        "filtered":number("filtered"),"failures":failures,"error_code":code,"issues":issues,
        "result_root":".","outcome":outcome,"message":message,"outputs":[],
        "volume_groups":sanitize_volume_groups(raw.get("volume_groups")),
        "password_verified":raw.get("password_verified").and_then(Value::as_bool).unwrap_or(false)})
}
fn sanitize_volume_groups(raw: Option<&Value>) -> Vec<Value> {
    raw.and_then(Value::as_array).into_iter().flatten().filter_map(|group| {
        let name = group.get("name")?.as_str()?.replace('\\', "/");
        if !valid_rel(&name) { return None; }
        let method = match group.get("method").and_then(Value::as_str)? {
            "rar" => "rar",
            "splitzip" => "splitzip",
            "zip" => "zip",
            "sevenzip" => "sevenzip",
            "unknown" => "unknown",
            _ => return None,
        };
        let parts = group.get("parts")?.as_array()?;
        if parts.is_empty() || parts.len() > 256 { return None; }
        let safe: Option<Vec<String>> = parts.iter().map(|path| {
            let path = path.as_str()?.replace('\\', "/");
            valid_rel(&path).then_some(path)
        }).collect();
        let mut result = json!({"name":name,"method":method,"parts":safe?,"bytes":group.get("bytes")?.as_u64()?});
        if let Some(code) = group.get("code").and_then(Value::as_str).filter(|code| safe_issue_code(code)) {
            result["code"] = json!(code);
            result["message"] = json!(safe_issue_message(code));
        }
        Some(result)
    }).collect()
}
fn valid_rel(s: &str) -> bool {
    let p = PathBuf::from(s);
    !s.is_empty()
        && !p.is_absolute()
        && !s.contains('\\')
        && !s.contains(':')
        && !s.contains('\0')
        && s.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.ends_with(['.', ' ']) && !part.chars().any(char::is_control)
            && !["CON", "PRN", "AUX", "NUL", "CLOCK$", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"].contains(&part.split('.').next().unwrap_or("").to_ascii_uppercase().as_str()))
        && p.components().all(|c| matches!(c, Component::Normal(_)))
}
fn is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)] {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))] { metadata.file_type().is_symlink() }
}
fn prepare_compression(config: &Value, uploaded: &[String], input: &FsPath) -> Result<Value, &'static str> {
    let mut config = config.clone();
    let sources = config.get_mut("sources").and_then(Value::as_array_mut).ok_or("invalid compression sources")?;
    if sources.is_empty() || sources.len() > MAX_FILES { return Err("invalid compression sources"); }
    let mut ids = HashSet::new();
    for source in sources {
        let obj = source.as_object_mut().ok_or("invalid compression source")?;
        let id = obj.get("id").and_then(Value::as_str).ok_or("invalid compression source")?;
        if id.is_empty() || !ids.insert(id.to_owned()) { return Err("duplicate compression source"); }
        let rel = obj.get("path").and_then(Value::as_str).ok_or("invalid compression source path")?;
        if !valid_rel(rel) || !uploaded.iter().any(|file| file == rel || file.starts_with(&format!("{rel}/"))) {
            return Err("compression source is outside upload tree");
        }
        let path = input.join(rel);
        // The upload workspace is private; still inspect every existing component for links.
        for component in path.ancestors().take_while(|part| part.starts_with(input)) {
            let metadata = std::fs::symlink_metadata(component).map_err(|_| "invalid compression source path")?;
            if is_link(&metadata) { return Err("compression source contains link"); }
        }
        obj.insert("path".into(), json!(path));
    }
    Ok(config)
}

fn compression_files(out: &FsPath, paths: &Value) -> Result<Vec<ListedFile>, &'static str> {
    let paths = paths.as_array().ok_or("invalid compression outputs")?;
    if paths.len() > 100_000 { return Err("too many compression outputs"); }
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for value in paths {
        let rel = value.as_str().ok_or("invalid compression output")?;
        if !valid_rel(rel) || !seen.insert(rel.to_owned()) { return Err("invalid compression output"); }
        let path = out.join(rel);
        for component in path.ancestors().take_while(|part| part.starts_with(out)) {
            let metadata = std::fs::symlink_metadata(component).map_err(|_| "invalid compression output")?;
            if is_link(&metadata) { return Err("result contains links"); }
        }
        let metadata = std::fs::symlink_metadata(&path).map_err(|_| "invalid compression output")?;
        if !metadata.is_file() { return Err("invalid compression output"); }
        files.push(ListedFile { index:files.len(), path:rel.to_owned(), size:metadata.len() });
    }
    Ok(files)
}

async fn submit(State(a): State<App>, mut mp: Multipart) -> Response {
    let permit = match a.slots.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => return bad(StatusCode::TOO_MANY_REQUESTS, "task capacity reached"),
    };
    // Create synchronously so a dropped request cannot leave an untracked directory
    // between an async create_dir completion and ownership registration.
    let (id, mut workspace) = match allocate_task_workspace(&a.scratch) {
        Ok(allocated) => allocated,
        Err(_) => return bad(StatusCode::INTERNAL_SERVER_ERROR, "cannot allocate task workspace"),
    };
    let dir = workspace.path.clone();
    let input = dir.join("i");
    let output = dir.join("o");
    let temp = dir.join("t");
    if fs::create_dir(&temp).await.is_err() || fs::create_dir(&input).await.is_err() {
        if workspace.cleanup().await.is_err() { return bad(StatusCode::INTERNAL_SERVER_ERROR, "task workspace cleanup failed"); }
        return bad(
            StatusCode::INTERNAL_SERVER_ERROR,
            "cannot prepare task workspace",
        );
    }
    let (mut config, mut paths): (Option<Config>, Option<Vec<String>>) = (None, None);
    let (mut files, mut bytes) = (0usize, 0usize);
    let mut uploaded = Vec::new();
    loop {
        let mut field = match mp.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(_) => {
                let _ = workspace.cleanup().await;
                return bad(StatusCode::BAD_REQUEST, "invalid multipart upload");
            }
        };
        let name = field.name().unwrap_or("").to_string();
        if name == "config" {
            if let Ok(t) = field.text().await {
                config = serde_json::from_str(&t).ok()
            }
        } else if name == "paths" {
            if let Ok(t) = field.text().await {
                paths = serde_json::from_str(&t).ok()
            }
        } else if name == "files" {
            files += 1;
            if files > MAX_FILES {
                let _ = workspace.cleanup().await;
                return bad(StatusCode::PAYLOAD_TOO_LARGE, "too many files");
            }
            let fallback = field.file_name().unwrap_or("").to_string();
            let rel = paths
                .as_ref()
                .and_then(|p| p.get(files - 1))
                .cloned()
                .unwrap_or(fallback);
            if !valid_rel(&rel) {
                let _ = workspace.cleanup().await;
                return bad(StatusCode::BAD_REQUEST, "unsafe relative path");
            }
            if uploaded.iter().any(|old: &String| old == &rel || old.starts_with(&format!("{rel}/")) || rel.starts_with(&format!("{old}/"))) {
                let _ = workspace.cleanup().await;
                return bad(StatusCode::BAD_REQUEST, "conflicting upload paths");
            }
            uploaded.push(rel.clone());
            let dest = input.join(&rel);
            if let Some(parent) = dest.parent() {
                if fs::create_dir_all(parent).await.is_err() {
                    let _ = workspace.cleanup().await;
                    return bad(StatusCode::BAD_REQUEST, "invalid path");
                }
            }
            let mut f = match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dest)
                .await
            {
                Ok(f) => f,
                Err(_) => {
                    let _ = workspace.cleanup().await;
                    return bad(StatusCode::BAD_REQUEST, "duplicate or invalid upload path");
                }
            };
            loop {
                match field.chunk().await {
                    Ok(Some(ch)) => {
                        bytes += ch.len();
                        if bytes > MAX_UPLOAD {
                            drop(f);
                            let _ = workspace.cleanup().await;
                            return bad(StatusCode::PAYLOAD_TOO_LARGE, "upload limit exceeded");
                        }
                        if f.write_all(&ch).await.is_err() {
                            drop(f);
                            let _ = workspace.cleanup().await;
                            return bad(StatusCode::INTERNAL_SERVER_ERROR, "write failed");
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        drop(f);
                        let _ = workspace.cleanup().await;
                        return bad(StatusCode::BAD_REQUEST, "invalid upload stream");
                    }
                }
            }
        }
    }
    let (Some(c), Some(p)) = (config, paths) else {
        let _ = workspace.cleanup().await;
        return bad(
            StatusCode::BAD_REQUEST,
            "config and paths JSON parts required",
        );
    };
    if files == 0
        || p.len() != files
        || (c.organize.is_none() && c.compress.is_none() && (c.limits.max_bytes == 0 || c.limits.max_entries == 0))
        || c.limits.max_depth > 64
    {
        let _ = workspace.cleanup().await;
        return bad(StatusCode::BAD_REQUEST, "invalid paths/files/limits");
    };
    if p != uploaded {
        let _ = workspace.cleanup().await;
        return bad(StatusCode::BAD_REQUEST, "paths do not match uploaded files");
    }
    if c.output_mode.as_deref().is_some_and(|mode| !matches!(mode, "archive_name" | "leaf_directory" | "direct")) {
        let _ = workspace.cleanup().await;
        return bad(StatusCode::BAD_REQUEST, "invalid output mode");
    }
    if c.compress.is_some() && c.organize.is_some() {
        let _ = workspace.cleanup().await;
        return bad(StatusCode::BAD_REQUEST, "incompatible task modes");
    }
    let compression = if let Some(raw) = c.compress.as_ref() {
        match prepare_compression(raw, &uploaded, &input) {
            Ok(value) => Some(value),
            Err(message) => {
                let _ = workspace.cleanup().await;
                return bad(StatusCode::BAD_REQUEST, message);
            }
        }
    } else { None };
    if let Some(organize) = c.organize {
        a.tasks.lock().unwrap().insert(
            id.clone(),
            Task {
                id: id.clone(),
                status: Status::Running,
                error: None,
                error_code: None,
                report: None,
                directory: dir.clone(),
                compressed: false,
            },
        );
        let state = a.clone();
        let task_id = id.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let work = dir.clone();
            let prepared =
                tokio::task::spawn_blocking(move || -> Result<Vec<ListedFile>, &'static str> {
                    let organized = organize_output(&input, &work, &organize)?;
                    let archive = work.join("result.zip");
                    if !pack_result(&organized, &archive) {
                        return Err("cannot prepare organized ZIP");
                    }
                    Ok(zip_entries(&archive)?
                        .into_iter()
                        .map(|(entry, _)| entry)
                        .collect())
                })
                .await;
            let succeeded = prepared.as_ref().is_ok_and(Result::is_ok);
            let cleaned = if succeeded {
                workspace.keep_result(false).await
            } else {
                workspace.cleanup().await
            };
            let mut tasks = state.tasks.lock().unwrap();
            if let Some(task) = tasks.get_mut(&task_id) {
                if let Err(error) = cleaned {
                    eprintln!("Task workspace cleanup failed: {error}");
                    task.status = Status::Failed;
                    task.error = Some("任务缓存清理失败".into());
                    task.error_code = Some("UNKNOWN_ERROR".into());
                } else if let Ok(Ok(files)) = prepared {
                    task.status = Status::Succeeded;
                    task.report = Some(
                        json!({"outputs":files.iter().map(|f| &f.path).collect::<Vec<_>>(),"source_count":files.len(),"scanned":files.len(),"result_root":".","outcome":"success","message":"整理完成"}),
                    );
                } else {
                    task.status = Status::Failed;
                    task.error = Some("整理文件失败".into());
                    task.error_code = Some("UNKNOWN_ERROR".into());
                }
            }
        });
        return (
            StatusCode::ACCEPTED,
            Json(json!({"id":id,"status":"running"})),
        )
            .into_response();
    }
    let is_compression = compression.is_some();
    if is_compression && fs::create_dir(&output).await.is_err() {
        let _ = workspace.cleanup().await;
        return bad(StatusCode::INTERNAL_SERVER_ERROR, "cannot prepare compression output");
    }
    let msg = if let Some(compress) = compression {
        json!({"op":"compress","id":id,"compress":compress,"output":output})
    } else {
        json!({"id":id,"input":input,"output":output,"temp_dir":temp,"password":c.password,"layer_passwords":c.layer_passwords,"overwrite":c.overwrite,"limits":c.limits,"media":c.media,"keep_other":c.keep_other,"nested_min_bytes":c.nested_min_bytes,"compact_dirs":c.compact_dirs,"volume_enabled":c.volume_enabled,"volume_cross_dirs":c.volume_cross_dirs,"create_result_folder":c.create_result_folder,"direct_output":c.direct_output,"output_mode":c.output_mode,"delete_source":false,"engine":"auto"})
    };
    let child = match Command::new(&a.worker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("TMPDIR", &temp)
        .env_remove("QE_RESULT_INDEX")
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(_) => {
            let _ = workspace.cleanup().await;
            return bad(StatusCode::SERVICE_UNAVAILABLE, "worker unavailable");
        }
    };
    let mut startup = WorkerStartup { child: Some(child), workspace: Some(workspace) };
    if let Some(mut stdin) = startup.child.as_mut().unwrap().stdin.take() {
        if stdin
            .write_all((msg.to_string() + "\n").as_bytes())
            .await
            .is_err()
        {
            terminate_worker(startup.child.as_mut().unwrap()).await;
            if startup.workspace.as_mut().unwrap().cleanup().await.is_err() {
                return bad(StatusCode::INTERNAL_SERVER_ERROR, "task workspace cleanup failed");
            }
            return bad(StatusCode::INTERNAL_SERVER_ERROR, "worker stdin failed");
        }
    }
    {
        a.tasks.lock().unwrap().insert(
            id.clone(),
            Task {
                id: id.clone(),
                status: Status::Running,
                error: None,
                error_code: None,
                report: None,
                directory: dir.clone(),
                compressed: is_compression,
            },
        );
    }
    let (cancel_tx, cancel_rx) = oneshot::channel();
    a.children
        .lock()
        .unwrap()
        .insert(id.clone(), Running { cancel: cancel_tx });
    let b = a.clone();
    let tid = id.clone();
    let task_dir = dir.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let child = startup.child.as_mut().unwrap();
        let result = tokio::select! {
            _ = cancel_rx => Err("cancelled".to_string()),
            res = tokio::time::timeout(Duration::from_secs(3600), async {
                let mut reader = BufReader::new(child.stdout.take().unwrap());
                let mut last = String::new();
                loop {
                    let mut line = String::new();
                    let n = reader.read_line(&mut line).await?;
                    if n == 0 { break; }
                    if !line.trim().is_empty() { last = line; }
                }
                let status = child.wait().await?;
                Ok::<_,std::io::Error>((status, last))
            }) => match res {
                Ok(v) => v.map_err(|_| "worker unavailable".to_string()),
                Err(_) => Err("worker timed out".to_string()),
            }
        };
        // On every error (including a read failure), the Worker must exit and be
        // reaped before touching its files; timeout() alone drops only the wait future.
        if result.is_err() { terminate_worker(child).await; }
        startup.child.take();
        b.children.lock().unwrap().remove(&tid);
        let (mut status, mut report, mut error, mut error_code) =
            (Status::Failed, None, None, None);
        match result {
            Ok((s, line)) => {
                let parsed = serde_json::from_str::<Value>(&line).ok();
                if s.success()
                    && parsed
                        .as_ref()
                        .and_then(|x| x.get("ok"))
                        .and_then(Value::as_bool)
                        .is_some()
                {
                    let worker = parsed.as_ref().unwrap();
                    let mut worker_report = worker
                        .get("report")
                        .cloned()
                        .unwrap_or_else(|| worker.clone());
                    // Reconstruct a strict allowlist: never forward raw engine strings or absolute paths.
                    worker_report = if is_compression {
                        let checked = compression_files(&task_dir.join("o"), &worker_report["outputs"]);
                        match checked {
                            Ok(files) if worker["ok"] == true => json!({
                                "outcome":"completed","message":"压缩完成","outputs":files.iter().map(|f| &f.path).collect::<Vec<_>>(),
                                "files_written":files.len(),"failures":0,"result_root":"."
                            }),
                            _ => {
                                let error_code = match worker["error_code"].as_str() {
                                    Some("OUTPUT_CONFLICT") => "OUTPUT_CONFLICT",
                                    Some("RESOURCE_LIMIT") => "RESOURCE_LIMIT",
                                    Some("ARCHIVE_CORRUPTED") => "ARCHIVE_CORRUPTED",
                                    Some("ACCESS_DENIED") => "ACCESS_DENIED",
                                    _ => "COMPRESSION_FAILED",
                                };
                                json!({"outcome":"failed","message":"压缩失败，请检查文件和选项","outputs":[],"failures":1,"result_root":".","error_code":error_code})
                            },
                        }
                    } else { sanitize_report(&worker_report) };
                    let failed = worker.get("ok").and_then(Value::as_bool) == Some(false) || (is_compression && worker_report["outcome"] == "failed");
                    error_code = worker_report
                        .get("error_code")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if failed {
                        error = worker_report
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        report = Some(worker_report);
                    } else {
                        let outputs = worker
                            .get("outputs")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        if is_compression || outputs == 0 {
                            status = Status::Succeeded;
                            report = Some(worker_report);
                        } else {
                            let out = task_dir.join("o");
                            let zip = task_dir.join("result.zip");
                            let packed = tokio::task::spawn_blocking(move || {
                                if !pack_result(&out, &zip) {
                                    return Err("failed to create result ZIP");
                                }
                                zip_entries(&zip).map(|entries| {
                                    entries
                                        .into_iter()
                                        .map(|(entry, _)| entry.path)
                                        .collect::<Vec<_>>()
                                })
                            })
                            .await;
                            if let Ok(Ok(files)) = packed {
                                status = Status::Succeeded;
                                if let Value::Object(ref mut obj) = worker_report {
                                    obj.insert("outputs".into(), json!(files));
                                }
                                report = Some(worker_report);
                            } else {
                                error = Some("生成下载文件失败".into());
                                error_code = Some("UNKNOWN_ERROR".into());
                                report = Some(worker_report);
                            }
                        }
                    }
                } else {
                    error = Some("解压失败，请检查文件和选项".into());
                    error_code = Some("UNKNOWN_ERROR".into());
                }
            }
            Err(e) => {
                if e == "cancelled" {
                    status = Status::Cancelled
                } else {
                    let _ = e;
                    error = Some("worker unavailable".into())
                }
            }
        }
        let workspace = startup.workspace.as_mut().unwrap();
        let cleaned = if matches!(status, Status::Succeeded) {
            workspace.keep_result(is_compression).await
        } else {
            workspace.cleanup().await
        };
        if let Err(cleanup_error) = cleaned {
            eprintln!("Task workspace cleanup failed: {cleanup_error}");
            status = Status::Failed;
            error = Some("任务缓存清理失败".into());
            error_code = Some("UNKNOWN_ERROR".into());
        }
        if let Some(t) = b.tasks.lock().unwrap().get_mut(&tid) {
            t.status = status;
            t.report = report;
            t.error = error;
            t.error_code = error_code;
        }
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({"id":id,"status":"running"})),
    )
        .into_response()
}
async fn get_task(State(a): State<App>, Path(id): Path<String>) -> Response {
    match a.tasks.lock().unwrap().get(&id).cloned() {
        Some(t) => Json(t).into_response(),
        None => bad(StatusCode::NOT_FOUND, "task not found"),
    }
}
async fn cancel(State(a): State<App>, Path(id): Path<String>) -> Response {
    let run = a.children.lock().unwrap().remove(&id);
    if let Some(r) = run {
        let _ = r.cancel.send(());
        if let Some(t) = a.tasks.lock().unwrap().get_mut(&id) {
            t.status = Status::Cancelled;
        }
        Json(json!({"id":id,"status":"cancelled"})).into_response()
    } else {
        bad(StatusCode::CONFLICT, "task is not running")
    }
}
fn organize_output(
    out: &FsPath,
    workspace: &FsPath,
    options: &Organize,
) -> Result<PathBuf, &'static str> {
    use std::fs;
    let target = workspace.join("organized");
    fs::create_dir(&target).map_err(|_| "cannot prepare organized output")?;
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(out).follow_links(false) {
        let entry = entry.map_err(|_| "cannot scan output")?;
        if entry.file_type().is_symlink() {
            return Err("result contains links");
        }
        if entry.file_type().is_file() {
            let rel = entry
                .path()
                .strip_prefix(out)
                .map_err(|_| "invalid output")?
                .to_path_buf();
            if !valid_rel(&rel.to_string_lossy().replace('\\', "/")) {
                return Err("invalid output");
            }
            files.push(rel);
        }
    }
    files.sort();
    let mut branches: HashMap<Vec<std::ffi::OsString>, HashSet<std::ffi::OsString>> =
        HashMap::new();
    for rel in &files {
        let parts: Vec<_> = rel
            .components()
            .map(|part| part.as_os_str().to_owned())
            .collect();
        for i in 0..parts.len() {
            branches
                .entry(parts[..i].to_vec())
                .or_default()
                .insert(parts[i].clone());
        }
    }
    let mut reserved = HashSet::new();
    for rel in files {
        let parts: Vec<_> = rel
            .components()
            .map(|part| part.as_os_str().to_owned())
            .collect();
        let mut name = PathBuf::new();
        match options.mode {
            OrganizeMode::Flat => name.push(parts.last().ok_or("invalid output")?),
            OrganizeMode::Smart => {
                for i in 0..parts.len() {
                    if i + 1 == parts.len()
                        || (options.keep_top && i == 0)
                        || branches
                            .get(&parts[..i].to_vec())
                            .is_some_and(|b| b.len() > 1)
                    {
                        name.push(&parts[i]);
                    }
                }
            }
        }
        let mut dest = target.join(&name);
        let key = |p: &FsPath| p.to_string_lossy().to_lowercase();
        if reserved.contains(&key(&dest)) {
            if matches!(options.conflict, ConflictMode::Skip) {
                continue;
            }
            let stem = name.file_stem().ok_or("invalid output")?.to_string_lossy();
            let ext = name
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            dest = (2..10000)
                .map(|i| target.join(name.with_file_name(format!("{stem} ({i}){ext}"))))
                .find(|candidate| !reserved.contains(&key(candidate)))
                .ok_or("too many output conflicts")?;
        }
        reserved.insert(key(&dest));
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|_| "cannot organize result")?;
        }
        let mut source = fs::File::open(out.join(&rel)).map_err(|_| "cannot read uploaded file")?;
        let mut destination = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|_| "cannot organize result")?;
        std::io::copy(&mut source, &mut destination).map_err(|_| "cannot organize result")?;
    }
    // Empty directories never appear in ZIP; clean_empty affects only the isolated copy.
    let _ = options.clean_empty;
    Ok(target)
}
fn pack_result(dir: &std::path::Path, zip_path: &std::path::Path) -> bool {
    use std::{
        fs::File,
        io::{Read, Write},
    };
    let file = match File::create(zip_path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut zip = zip::ZipWriter::new(file);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let walk = match walkdir::WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(v) => v,
        Err(_) => return false,
    };
    for e in walk {
        if e.file_type().is_symlink() {
            return false;
        }
        if !e.file_type().is_file() {
            continue;
        }
        let rel = match e.path().strip_prefix(dir) {
            Ok(p) => p.to_string_lossy().replace('\\', "/"),
            Err(_) => return false,
        };
        if zip.start_file(rel, options).is_err() {
            return false;
        }
        let mut f = match File::open(e.path()) {
            Ok(f) => f,
            Err(_) => return false,
        };
        let mut buf = [0u8; 65536];
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if zip.write_all(&buf[..n]).is_err() {
                        return false;
                    }
                }
                Err(_) => return false,
            }
        }
    }
    zip.finish().is_ok()
}
fn zip_entries(path: &FsPath) -> Result<Vec<(ListedFile, u64)>, &'static str> {
    let file = std::fs::File::open(path).map_err(|_| "result archive unavailable")?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "invalid result archive")?;
    let mut entries = Vec::new();
    for raw in 0..zip.len() {
        let item = zip.by_index(raw).map_err(|_| "invalid result archive")?;
        if item.is_dir() {
            continue;
        }
        let name = item.name();
        if !valid_rel(name) || item.compression() != zip::CompressionMethod::Stored {
            return Err("invalid result entry");
        }
        entries.push((
            ListedFile {
                index: entries.len(),
                path: name.to_owned(),
                size: item.size(),
            },
            item.data_start(),
        ));
        if entries.len() > 100_000 {
            return Err("too many result entries");
        }
    }
    Ok(entries)
}
async fn result_files(State(a): State<App>, Path(id): Path<String>) -> Response {
    let task = a.tasks.lock().unwrap().get(&id).cloned();
    let Some(task) = task else {
        return bad(StatusCode::NOT_FOUND, "task not found");
    };
    if !matches!(task.status, Status::Succeeded) {
        return bad(StatusCode::CONFLICT, "task result is not ready");
    }
    if task.compressed {
        let out = task.directory.join("o");
        return match task.report.as_ref().map(|report| compression_files(&out, &report["outputs"])) {
            Some(Ok(files)) => Json(json!({"files":files})).into_response(),
            _ => bad(StatusCode::NOT_FOUND, "result files unavailable"),
        };
    }
    let zip = task.directory.join("result.zip");
    match tokio::task::spawn_blocking(move || zip_entries(&zip)).await {
        Ok(Ok(entries)) => {
            Json(json!({"files":entries.into_iter().map(|(file, _)| file).collect::<Vec<_>>() }))
                .into_response()
        }
        _ => bad(StatusCode::NOT_FOUND, "result archive unavailable"),
    }
}
async fn result_file(State(a): State<App>, Path((id, index)): Path<(String, usize)>) -> Response {
    let task = a.tasks.lock().unwrap().get(&id).cloned();
    let Some(task) = task else {
        return bad(StatusCode::NOT_FOUND, "task not found");
    };
    if !matches!(task.status, Status::Succeeded) {
        return bad(StatusCode::CONFLICT, "task result is not ready");
    }
    if task.compressed {
        let out = task.directory.join("o");
        let files = match task.report.as_ref().map(|report| compression_files(&out, &report["outputs"])) {
            Some(Ok(files)) => files,
            _ => return bad(StatusCode::NOT_FOUND, "result files unavailable"),
        };
        let Some(entry) = files.into_iter().nth(index) else {
            return bad(StatusCode::NOT_FOUND, "file index not found");
        };
        let file = match fs::File::open(out.join(&entry.path)).await {
            Ok(file) => file,
            Err(_) => return bad(StatusCode::NOT_FOUND, "result file unavailable"),
        };
        return Response::builder()
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, entry.size.to_string())
            .header(header::CONTENT_DISPOSITION, "attachment; filename=\"result-file\"")
            .body(Body::from_stream(tokio_util::io::ReaderStream::new(file.take(entry.size))))
            .unwrap_or_else(|_| bad(StatusCode::INTERNAL_SERVER_ERROR, "response error"));
    }
    let zip = task.directory.join("result.zip");
    let lookup = zip.clone();
    let Some((entry, offset)) =
        (match tokio::task::spawn_blocking(move || zip_entries(&lookup)).await {
            Ok(Ok(entries)) => entries.into_iter().nth(index),
            _ => None,
        })
    else {
        return bad(StatusCode::NOT_FOUND, "file index not found");
    };
    let mut file = match fs::File::open(zip).await {
        Ok(file) => file,
        Err(_) => return bad(StatusCode::NOT_FOUND, "result archive unavailable"),
    };
    if file.seek(SeekFrom::Start(offset)).await.is_err() {
        return bad(
            StatusCode::INTERNAL_SERVER_ERROR,
            "result archive unavailable",
        );
    }
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, entry.size.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"result-file\"",
        )
        .body(Body::from_stream(tokio_util::io::ReaderStream::new(
            file.take(entry.size),
        )))
        .unwrap_or_else(|_| bad(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}
async fn result(State(a): State<App>, Path(id): Path<String>) -> Response {
    let Some(task) = a.tasks.lock().unwrap().get(&id).cloned() else {
        return bad(StatusCode::NOT_FOUND, "task not found");
    };
    if !matches!(task.status, Status::Succeeded) {
        return bad(StatusCode::CONFLICT, "task result is not ready");
    }
    if task.compressed {
        return bad(StatusCode::CONFLICT, "请使用文件列表逐个下载压缩结果");
    }
    if !task.directory.join("result.zip").is_file() {
        return bad(StatusCode::CONFLICT, "没有可下载的文件");
    }
    let f = match fs::File::open(task.directory.join("result.zip")).await {
        Ok(f) => f,
        Err(_) => return bad(StatusCode::NOT_FOUND, "result archive unavailable"),
    };
    Response::builder()
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"result.zip\"",
        )
        .body(Body::from_stream(tokio_util::io::ReaderStream::new(f)))
        .unwrap_or_else(|_| bad(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}
async fn worker_ready(worker: &FsPath, scratch: &FsPath) -> bool {
    let mut child = match Command::new(worker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let probe = json!({"id":"health","op":"probe_output","output":scratch});
    let verified = async {
        let mut stdin = child.stdin.take()?;
        stdin
            .write_all(format!("{probe}\n").as_bytes())
            .await
            .ok()?;
        drop(stdin);
        let mut line = String::new();
        let mut stdout = BufReader::new(child.stdout.take()?);
        stdout.read_line(&mut line).await.ok()?;
        let reply = serde_json::from_str::<Value>(&line).ok()?;
        Some(reply.get("id")?.as_str()? == "health" && reply.get("ok")?.as_bool()? == true)
    };
    let ready = matches!(
        tokio::time::timeout(Duration::from_secs(5), verified).await,
        Ok(Some(true))
    );
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    ready
}

async fn health(State(a): State<App>) -> Response {
    let ready =
        a.scratch.is_dir() && a.worker.is_file() && worker_ready(&a.worker, &a.scratch).await;
    let status = if ready { "ready" } else { "unavailable" };
    let code = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(json!({"service":"quickextract","status":status,"version":env!("CARGO_PKG_VERSION"),"worker_ready":ready}))).into_response()
}

#[cfg(windows)]
fn open_in_browser(target: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let wide = |text: &str| {
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let operation = wide("open");
    let target = wide(target);
    let empty = [0u16];
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            empty.as_ptr(),
            empty.as_ptr(),
            1,
        )
    };
    if (result as isize) <= 32 {
        use std::os::windows::process::CommandExt;
        let command_line = format!(
            "/C start \"\" \"{}\"",
            String::from_utf16_lossy(&target[..target.len() - 1])
        );
        let _ = std::process::Command::new("cmd.exe")
            .raw_arg(command_line)
            .spawn();
    }
}

#[cfg(not(windows))]
fn open_in_browser(_target: &str) {}

#[cfg(test)]
mod tests {
    use super::*;
    static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn task_fixture() -> (PathBuf, PathBuf, PathBuf) {
        let scratch = (0..32).find_map(|_| {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("qe-api-isolated-{}-{stamp:x}-{sequence:x}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => Some(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(error) => panic!("cannot create test fixture: {error}"),
            }
        }).expect("unique test fixture");
        let own = scratch.join("own");
        let peer = scratch.join("peer");
        std::fs::create_dir(&own).unwrap();
        std::fs::create_dir(&peer).unwrap();
        for part in ["i", "t", "o"] {
            std::fs::create_dir(own.join(part)).unwrap();
        }
        std::fs::write(peer.join("unrelated.txt"), b"peer-owned").unwrap();
        (scratch, own, peer)
    }

    #[test]
    fn concurrent_allocations_create_disjoint_private_workspaces() {
        let (scratch, own, peer) = task_fixture();
        let (first_id, mut first) = allocate_task_workspace(&scratch).unwrap();
        let (second_id, mut second) = allocate_task_workspace(&scratch).unwrap();
        assert_ne!(first_id, second_id);
        assert_ne!(first.path, second.path);
        assert!(first.path.is_dir() && second.path.is_dir());
        assert!(std::fs::read(peer.join("unrelated.txt")).is_ok());
        // The test creates only its own fixture; do not sweep a shared scratch root.
        first.owned = false;
        second.owned = false;
        assert!(own.is_dir());
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    #[tokio::test]
    async fn completed_extraction_keeps_zip_only_and_never_deletes_peer() {
        let (scratch, own, peer) = task_fixture();
        std::fs::write(own.join("result.zip"), b"download").unwrap();
        for part in ["i", "t", "o"] {
            std::fs::write(own.join(part).join("temporary"), b"private").unwrap();
        }
        let mut workspace = TaskWorkspace::new(own.clone());
        workspace.keep_result(false).await.unwrap();
        assert_eq!(std::fs::read(own.join("result.zip")).unwrap(), b"download");
        for part in ["i", "t", "o"] { assert!(!own.join(part).exists()); }
        assert_eq!(std::fs::read(peer.join("unrelated.txt")).unwrap(), b"peer-owned");
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    #[tokio::test]
    async fn completed_compression_keeps_separate_download_volumes() {
        let (scratch, own, peer) = task_fixture();
        std::fs::write(own.join("o").join("archive.001"), b"volume").unwrap();
        std::fs::write(own.join("t").join("temporary"), b"private").unwrap();
        let mut workspace = TaskWorkspace::new(own.clone());
        workspace.keep_result(true).await.unwrap();
        assert_eq!(std::fs::read(own.join("o/archive.001")).unwrap(), b"volume");
        assert!(!own.join("i").exists());
        assert!(!own.join("t").exists());
        assert_eq!(std::fs::read(peer.join("unrelated.txt")).unwrap(), b"peer-owned");
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    #[tokio::test]
    async fn failed_or_cancelled_task_cleans_own_directory_only() {
        let (scratch, own, peer) = task_fixture();
        std::fs::write(own.join("i").join("upload"), b"private").unwrap();
        let mut workspace = TaskWorkspace::new(own.clone());
        workspace.cleanup().await.unwrap();
        assert!(!own.exists());
        assert_eq!(std::fs::read(peer.join("unrelated.txt")).unwrap(), b"peer-owned");
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    #[test]
    fn compression_sources_must_belong_to_current_upload() {
        let dir = std::env::temp_dir().join(format!("qe-api-source-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("album")).unwrap();
        std::fs::write(dir.join("album/photo.jpg"), b"uploaded").unwrap();
        let uploaded = vec!["album/photo.jpg".to_owned()];
        let valid = prepare_compression(&json!({"sources":[{"id":"s1","path":"album"}],"projects":[]}), &uploaded, &dir).unwrap();
        assert_eq!(valid["sources"][0]["path"], json!(dir.join("album")));
        for path in ["../private", "/absolute", "C:/private", "absent", "album/other.jpg", "album\\photo.jpg"] {
            assert!(prepare_compression(&json!({"sources":[{"id":"s1","path":path}],"projects":[]}), &uploaded, &dir).is_err(), "accepted {path}");
        }
        assert!(prepare_compression(&json!({"sources":[{"id":"s1","path":"album"},{"id":"s1","path":"album"}]}), &uploaded, &dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn compression_outputs_only_list_valid_files_in_output_root() {
        let dir = std::env::temp_dir().join(format!("qe-api-output-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("archive.001"), b"volume").unwrap();
        assert_eq!(compression_files(&dir, &json!(["archive.001"])).unwrap()[0].size, 6);
        assert!(compression_files(&dir, &json!(["../private"])).is_err());
        assert!(compression_files(&dir, &json!(["archive.001", "archive.001"])).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn upload_volume_options_default_enabled_and_reject_local_paths() {
        let config: Config = serde_json::from_value(json!({})).unwrap();
        assert!(config.volume_enabled && config.volume_cross_dirs);
        assert!(!valid_rel("C:/private/a.part01.rar"));
        assert!(!valid_rel("../private/a.part01.rar"));
        let config: Config = serde_json::from_value(json!({"volume_enabled":false,"volume_cross_dirs":false})).unwrap();
        assert!(!config.volume_enabled && !config.volume_cross_dirs);
        let config: Config = serde_json::from_value(json!({"output_mode":"leaf_directory"})).unwrap();
        assert_eq!(config.output_mode.as_deref(), Some("leaf_directory"));
        // Unknown browser-supplied local paths are not fields of Config and are
        // never copied into the explicitly constructed Worker request.
        let allowed = json!({"output_mode":config.output_mode,"volume_enabled":config.volume_enabled});
        assert_eq!(allowed["output_mode"], "leaf_directory");
        assert!(allowed.get("volume_dirs").is_none());
    }
    #[test]
    fn report_allowlist_strips_server_paths_secrets_and_invalid_issue_sources() {
        let raw = json!({"entries":1,"outputs":["C:/private/output.txt"],"result_root":"C:/private", "engine":"secret", "password":"secret-password", "outcome":"partial", "failures":2,
            "volume_groups":[{"name":"archive.rar","method":"rar","bytes":7,"parts":["a/archive.part01.rar","b/archive.part02.rar"],"message":"C:/private/secret-password"},
                {"name":"C:/private/file.rar","method":"rar","bytes":7,"parts":["archive.part1.rar"]}],
            "issues":[{"source":"archive.zip","code":"DECRYPTION_FAILED","message":"secret-password C:/private","stage":"C:/private"},
                {"source":"../escape","code":"WRONG_PASSWORD","message":"secret-password"}], "error_code":"UNSAFE"});
        let safe = sanitize_report(&raw).to_string();
        assert!(!safe.contains("private"));
        assert!(!safe.contains("secret"));
        assert!(!safe.contains("escape"));
        assert!(!safe.contains("UNSAFE"));
        let safe: Value = serde_json::from_str(&safe).unwrap();
        assert_eq!(safe["error_code"], "DECRYPTION_FAILED");
        assert_eq!(safe["failures"], 2);
        assert_eq!(safe["issues"].as_array().unwrap().len(), 1);
        assert_eq!(safe["issues"][0]["stage"], "extract");
        assert_eq!(safe["volume_groups"].as_array().unwrap().len(), 1);
        assert_eq!(safe["volume_groups"][0]["parts"][1], "b/archive.part02.rar");
    }
}

#[tokio::main]
async fn main() {
    let root = env::current_dir().expect("cwd");
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(PathBuf::from))
        .unwrap_or_else(|| root.clone());
    let local_web = exe_dir.join("web");
    let release_web = exe_dir.join("release").join("Web");
    let web_root = if local_web.join("index.html").is_file() {
        local_web
    } else if release_web.join("web").join("index.html").is_file() {
        release_web.join("web")
    } else {
        root.join("apps/web/dist")
    };
    let runtime_dir = if exe_dir.join("web").is_dir() {
        exe_dir.clone()
    } else if release_web.join("web").is_dir() {
        release_web
    } else {
        exe_dir.clone()
    };
    let web = env::var_os("QUICKEXTRACT_WEB_DIST")
        .map(PathBuf::from)
        .unwrap_or(web_root);
    let scratch = env::var_os("QUICKEXTRACT_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| runtime_dir.join("scratch"));
    let bundled_worker = runtime_dir.join("quickextract-worker.exe");
    let worker = env::var_os("QUICKEXTRACT_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if bundled_worker.is_file() {
                bundled_worker
            } else {
                root.join("target/release/quickextract-worker.exe")
            }
        });
    fs::create_dir_all(&scratch).await.expect("scratch");
    // Never sweep scratch on startup: other running API instances may own entries here.
    if !web.join("index.html").is_file() {
        eprintln!("Web interface is unavailable");
        std::process::exit(1);
    }
    let scratch_probe = scratch.join(format!(".probe-{}", std::process::id()));
    if fs::write(&scratch_probe, b"ready").await.is_err() {
        eprintln!("Scratch directory is not writable");
        std::process::exit(1);
    }
    let _ = fs::remove_file(&scratch_probe).await;
    if !worker_ready(&worker, &scratch).await {
        eprintln!("Extraction worker is unavailable or output directory cannot be used");
        std::process::exit(1);
    }
    let port_env_set = env::var_os("QUICKEXTRACT_PORT").is_some();
    let port = env::var("QUICKEXTRACT_PORT").unwrap_or_else(|_| "18787".into());
    let should_open_browser = env::var_os("QUICKEXTRACT_NO_BROWSER").is_none()
        && (env::var_os("QUICKEXTRACT_OPEN_BROWSER").is_some() || !port_env_set);
    let app = App {
        scratch,
        worker,
        tasks: Arc::new(Mutex::new(HashMap::new())),
        children: Arc::new(Mutex::new(HashMap::new())),
        slots: Arc::new(Semaphore::new(MAX_ACTIVE)),
    };
    let api = Router::new()
        .route("/api/health", get(health))
        .route("/api/tasks", post(submit))
        .route("/api/tasks/:id", get(get_task))
        .route("/api/tasks/:id/cancel", post(cancel))
        .route("/api/tasks/:id/result", get(result))
        .route("/api/tasks/:id/files", get(result_files))
        .route("/api/tasks/:id/files/:index", get(result_file))
        .with_state(app)
        .layer(DefaultBodyLimit::max(MAX_UPLOAD + 4 * 1024 * 1024))
        .layer(middleware::from_fn(same_origin));
    let app = api.fallback_service(ServeDir::new(web));
    let bind = if port == "0" {
        "127.0.0.1:0".to_string()
    } else {
        format!("127.0.0.1:{port}")
    };
    let listener = match tokio::net::TcpListener::bind(&bind).await {
        Ok(listener) => listener,
        Err(error) if port != "0" => {
            eprintln!("Port {port} is unavailable ({error}); selecting an available local port");
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback fallback")
        }
        Err(error) => panic!("bind loopback: {error}"),
    };
    let url = format!("http://{}", listener.local_addr().unwrap());
    eprintln!("listening at {url}");
    // An instance-specific ready file is written only after all dependencies and the
    // listener are ready. Ownership stays with the caller; never overwrite a peer's file.
    if let Some(path) = env::var_os("QUICKEXTRACT_READY_FILE").map(PathBuf::from) {
        let ready = json!({"pid":std::process::id(),"url":url,"service":"quickextract","status":"ready","version":env!("CARGO_PKG_VERSION"),"worker_ready":true});
        if let Err(error) = fs::write(&path, ready.to_string()).await {
            eprintln!("Cannot report ready signal: {error}");
            std::process::exit(1);
        }
    }
    if should_open_browser {
        open_in_browser(&url);
    }
    axum::serve(listener, app).await.expect("server")
}
