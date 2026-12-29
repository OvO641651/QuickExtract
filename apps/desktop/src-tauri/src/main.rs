#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod vault;
mod move_paths;
mod cache_policy;
mod cache_store;
mod desktop_instance;
mod worker_job;

use quickextract_core::{move_batch, organize::{self, Options, Plan}};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager, State, WebviewUrl};
use tauri::{menu::{Menu, MenuItem}, tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent}};

#[derive(Clone)]
struct Task {
    snapshot: Arc<Mutex<Value>>,
    process: Arc<Mutex<Child>>,
    job: Arc<worker_job::WorkerJob>,
}

type Tasks = Mutex<HashMap<String, Task>>;

#[derive(Default)]
struct Organizer {
    preview: Arc<Mutex<Option<(String, Plan)>>>,
    operation: Arc<Mutex<()>>,
}
const MOVE_PREVIEW_TTL: Duration = Duration::from_secs(10 * 60);
struct MovePreview {
    token: String,
    plan: move_batch::Plan,
    rows: Vec<move_paths::BatchPathRow>,
    expires: Instant,
}
#[derive(Default)]
struct Mover {
    preview: Arc<Mutex<Option<MovePreview>>>,
    operation: Arc<Mutex<()>>,
    cancel: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
}
#[derive(Default)]
struct Activity {
    /// Reserved before spawning and released only after all cleanup finishes.
    busy: AtomicBool,
}
impl Activity {
    fn reserve(&self) -> Result<(), String> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| "已有解压或目录整理任务正在运行".into())
    }
    fn release(&self) {
        self.busy.store(false, Ordering::Release);
    }
}
#[derive(Default)]
struct DesktopState {
    exit_requested: AtomicBool,
    queue_running: AtomicBool,
    queue_cancel_requested: AtomicBool,
    tray_available: AtomicBool,
    last_output: Mutex<Option<PathBuf>>,
    tray: Mutex<Option<TrayItems>>,
}
struct TrayItems { status: MenuItem<tauri::Wry>, output: MenuItem<tauri::Wry> }

fn runtime_busy(app: &tauri::AppHandle) -> bool {
    app.state::<Arc<Activity>>().busy.load(Ordering::Acquire)
        || app.state::<DesktopState>().queue_running.load(Ordering::Acquire)
}

fn refresh_tray(app: &tauri::AppHandle) {
    let state = app.state::<DesktopState>();
    if let Ok(menu) = state.tray.lock() {
        if let Some(menu) = menu.as_ref() {
            let _ = menu.status.set_text(if runtime_busy(app) { "状态：任务运行中" } else { "状态：空闲" });
            let _ = menu.output.set_enabled(!runtime_busy(app) && state.last_output.lock().is_ok_and(|output| output.as_ref().is_some_and(|path| path.is_dir())));
        }
    };
}

fn log_tray_setup_error(app: &tauri::AppHandle, error: &tauri::Error) {
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let directory = app.path().app_local_data_dir()?;
        fs::create_dir_all(&directory)?;
        let path = directory.join("desktop-diagnostics.log");
        let mut log = fs::OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(log, "tray setup failed: {error}")?;
        Ok(())
    })();
    if let Err(log_error) = result {
        eprintln!("tray setup failed: {error}; diagnostic log unavailable: {log_error}");
    }
}

fn restore_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn request_quit(app: &tauri::AppHandle) {
    restore_main(app);
    let _ = app.emit("desktop-quit-requested", ());
}

fn exit_ready(requested: bool, active: bool, queue_running: bool) -> bool {
    requested && !active && !queue_running
}

fn try_finish_exit(app: &tauri::AppHandle) {
    refresh_tray(app);
    let state = app.state::<DesktopState>();
    if exit_ready(state.exit_requested.load(Ordering::Acquire),
        app.state::<Arc<Activity>>().busy.load(Ordering::Acquire),
        state.queue_running.load(Ordering::Acquire)) {
        app.exit(0);
    }
}

struct ActivityGuard(Arc<Activity>);
impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.0.release();
    }
}
struct VaultState {
    path: PathBuf,
    operation: Mutex<()>,
}
static PLAN_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn project_root_for_worker(directory: &Path) -> PathBuf {
    let parent = directory.parent();
    // Portable 0.6.2 builds place binaries in <root>/runtime/desktop.
    if directory.file_name().is_some_and(|name| name == "desktop")
        && parent.is_some_and(|p| p.file_name().is_some_and(|name| name == "runtime"))
    {
        return parent
            .and_then(Path::parent)
            .unwrap_or(directory)
            .to_path_buf();
    }
    // Older portable builds put the worker in <root>/release/QuickExtract.
    if directory
        .file_name()
        .is_some_and(|name| name == "QuickExtract")
        && parent.is_some_and(|p| p.file_name().is_some_and(|name| name == "release"))
    {
        return parent
            .and_then(Path::parent)
            .unwrap_or(directory)
            .to_path_buf();
    }
    // In development, the executable and worker can both be in <root>/target/debug.
    if directory
        .file_name()
        .is_some_and(|name| name == "debug" || name == "release")
        && parent.is_some_and(|p| p.file_name().is_some_and(|name| name == "target"))
    {
        return parent
            .and_then(Path::parent)
            .unwrap_or(directory)
            .to_path_buf();
    }
    // Direct root launches with a worker beside the executable.
    directory.to_path_buf()
}
fn project_directory() -> Result<PathBuf, String> {
    Ok(project_root_for_worker(&app_directory()?))
}
fn data_directory() -> Result<PathBuf, String> {
    Ok(project_directory()?.join("data"))
}
fn recovery_log() -> Result<PathBuf, String> {
    Ok(data_directory()?.join("organize-recovery.json"))
}

fn app_directory() -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let directory = executable
        .parent()
        .ok_or_else(|| "无法定位程序目录".to_string())?
        .to_path_buf();
    let portable = directory.join("runtime").join("desktop");
    if portable.join("quickextract-worker.exe").is_file() {
        return Ok(portable);
    }
    if directory.join("quickextract-worker.exe").is_file() {
        return Ok(directory);
    }
    let bundled = directory.join("release").join("QuickExtract");
    if bundled.join("quickextract-worker.exe").is_file() {
        return Ok(bundled);
    }
    Err("缺少解压工作进程，请完整解包发布目录。".into())
}

fn worker_path() -> Result<PathBuf, String> {
    Ok(app_directory()?.join("quickextract-worker.exe"))
}

fn cache_index(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app.path().app_local_data_dir().map_err(|e| e.to_string())?.join("cache-v1"))
}
fn result_index(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let path = app.path().app_local_data_dir().map_err(|e| e.to_string())?.join("results-v1");
    fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    Ok(path)
}
fn cache_legacy() -> Result<PathBuf, String> {
    Ok(project_directory()?.join(".work").join("t"))
}
#[tauri::command]
async fn cache_plan(config: Value) -> Result<Value, String> {
    let legacy = cache_legacy()?;
    tauri::async_runtime::spawn_blocking(move || cache_policy::plan(&config, &legacy))
        .await.map_err(|error| error.to_string())?
}
#[tauri::command]
async fn cache_list(app: tauri::AppHandle) -> Result<Value, String> {
    let index = cache_index(&app)?;
    let legacy = cache_legacy()?;
    tauri::async_runtime::spawn_blocking(move || cache_store::list(&index, &legacy))
        .await.map_err(|error| error.to_string())?
}
#[tauri::command]
async fn cache_clean(ids: Vec<String>, app: tauri::AppHandle, activity: State<'_, Arc<Activity>>) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let index = cache_index(&app)?;
    let legacy = cache_legacy()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        cache_store::clean(&index, &legacy, &ids)
    }).await.map_err(|error| error.to_string())?
}
#[tauri::command]
async fn cache_clean_legacy(id: String, confirmation: String, activity: State<'_, Arc<Activity>>) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let legacy = cache_legacy()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        cache_store::clean_legacy_confirmed(&legacy, &id, &confirmation)
    }).await.map_err(|error| error.to_string())?
}
#[tauri::command]
async fn cache_empty_scan(root: String, preview: State<'_, Arc<cache_store::EmptyPreview>>, activity: State<'_, Arc<Activity>>) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let preview = preview.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        cache_store::empty_scan(&preview, &root)
    }).await.map_err(|error| error.to_string())?
}
#[tauri::command]
async fn cache_empty_clean(ids: Vec<String>, preview: State<'_, Arc<cache_store::EmptyPreview>>, activity: State<'_, Arc<Activity>>) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let preview = preview.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        cache_store::empty_clean(&preview, &ids)
    }).await.map_err(|error| error.to_string())?
}
#[tauri::command]
async fn result_marker_scan(root: String,
    preview: State<'_, Arc<cache_store::MarkerPreview>>, activity: State<'_, Arc<Activity>>) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let preview = preview.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        cache_store::result_marker_scan(&preview, &root)
    }).await.map_err(|error| error.to_string())?
}
#[tauri::command]
async fn result_marker_clean(ids: Vec<String>, app: tauri::AppHandle,
    preview: State<'_, Arc<cache_store::MarkerPreview>>,
    activity: State<'_, Arc<Activity>>) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let preview = preview.inner().clone();
    let index = result_index(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        cache_store::result_marker_clean(&preview, &ids, &index)
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn cache_open(id: String, app: tauri::AppHandle) -> Result<(), String> {
    let index = cache_index(&app)?;
    let legacy = cache_legacy()?;
    tauri::async_runtime::spawn_blocking(move || cache_store::open(&index, &legacy, &id))
        .await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn probe_output(payload: Value) -> Result<Value, String> {
    let output = payload["output"]
        .as_str()
        .filter(|output| !output.trim().is_empty())
        .ok_or("请选择输出目录")?
        .to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let id = format!(
            "probe-{}-{}",
            std::process::id(),
            PLAN_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let mut child = Command::new(worker_path()?)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let request = json!({"id":id,"op":"probe_output","output":output});
        let write = child
            .stdin
            .take()
            .ok_or("解压工作进程无法接收请求")?
            .write_all(format!("{request}\n").as_bytes());
        if let Err(error) = write {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.to_string());
        }
        // Avoid waiting forever on a hung worker; read its reply while monitoring its exit.
        let stdout = child.stdout.take().ok_or("解压工作进程未返回结果")?;
        let reader = std::thread::spawn(move || {
            use std::io::Read;
            let mut bytes = Vec::new();
            stdout
                .take(1024 * 1024)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        });
        let began = Instant::now();
        loop {
            if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                break;
            }
            if began.elapsed() >= Duration::from_secs(20) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err("探测输出目录超时".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let bytes = reader
            .join()
            .map_err(|_| "读取探测结果失败")?
            .map_err(|e| e.to_string())?;
        let response: Value = serde_json::from_slice(&bytes).map_err(|_| "探测结果格式无效")?;
        if response["id"] != id || !response["ok"].is_boolean() {
            return Err("探测结果与请求不匹配".into());
        }
        // Preserve worker diagnostics and add deployment advice as a distinct field only
        // when a failed write probe ran under a low-integrity process token.
        let mut response = response;
        let low_integrity = response["steps"]
            .as_array()
            .is_some_and(|steps| steps.iter().any(|step| {
                step["name"] == "process_token"
                    && step["detail"].as_str().is_some_and(|detail| {
                        detail.contains("完整性=低完整性")
                    })
            }));
        if response["ok"] == false && low_integrity {
            response["deployment_advice"] = json!("低完整性进程写入受阻：请由用户手动部署完整便携包到独立的用户安装目录后正常启动；不要提权或修改系统安全策略。");
        }
        Ok(response)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn task_request(config: &Value, id: &str, temp_dir: Option<&Path>) -> Result<Value, String> {
    let output = config["output_dir"]
        .as_str()
        .filter(|path| !path.trim().is_empty() && Path::new(path).is_absolute())
        .ok_or("请选择有效的绝对输出目录")?;
    if let Some(compress) = config.get("compress") {
        let sources = compress["sources"].as_array().ok_or("压缩源无效")?;
        if sources.is_empty() || sources.iter().any(|source| {
            source["path"].as_str().is_none_or(|path| !Path::new(path).is_absolute())
        }) {
            return Err("请选择有效的绝对压缩源路径".into());
        }
        return Ok(json!({"op":"compress","id":id,"compress":compress,"output":output}));
    }
    let input = config["input_dir"]
        .as_str()
        .filter(|path| !path.trim().is_empty())
        .ok_or("请选择输入目录")?;
    let temp_dir = temp_dir.ok_or("未设置受管任务缓存目录")?;
    Ok(json!({
        "id":id,"input":input,"output":output,"password":config["password"],
        "layer_passwords":config["layer_passwords"],
        "temp_dir":temp_dir,
        "overwrite":config["overwrite"].as_bool().unwrap_or(false),
        "compact_dirs":config["compact_dirs"].as_bool().unwrap_or(false),
        "create_result_folder":config["create_result_folder"].as_bool().unwrap_or(false),
        "direct_output":config["direct_output"].as_bool().unwrap_or(false),
        "output_mode":config["output_mode"].as_str().filter(|value| matches!(*value, "archive_name" | "leaf_directory" | "direct")),
        "media":config["media"].as_str().unwrap_or("image"),
        "keep_other":config["keep_other"].as_bool().unwrap_or(false),
        "delete_source":config["delete_source"].as_bool().unwrap_or(false),
        "engine":config["engine"].as_str().unwrap_or("auto"),
        "nested_min_bytes":config["nested_min_bytes"].as_u64().unwrap_or(0),
        "volume_enabled":config["volume_enabled"].as_bool().unwrap_or(true),
        "volume_cross_dirs":config["volume_cross_dirs"].as_bool().unwrap_or(true),
        "volume_dirs":config["volume_dirs"].as_array().filter(|v| v.iter().all(Value::is_string)).cloned().unwrap_or_default(),
        "volume_files":config["volume_files"].as_array().filter(|v| v.iter().all(Value::is_string)).cloned().unwrap_or_default(),
        "volume_preferred":config["volume_preferred"].as_array().filter(|v| v.iter().all(Value::is_string)).cloned().unwrap_or_default(),
        "volume_queue_dirs":config["volume_queue_dirs"].as_array().filter(|v| v.iter().all(Value::is_string)).cloned().unwrap_or_default(),
        "volume_delete_confirmed":config["volume_delete_confirmed"].as_bool().unwrap_or(false),
        "limits": {
            "max_bytes":config["limits"]["max_bytes"].as_u64().unwrap_or(40 * 1024 * 1024 * 1024),
            "max_entries":config["limits"]["max_entries"].as_u64().unwrap_or(20_000),
            "max_depth":config["limits"]["max_depth"].as_u64().unwrap_or(12)
        }
    }))
}

#[tauri::command]
fn desktop_tray_available(app: tauri::AppHandle) -> bool {
    app.state::<DesktopState>().tray_available.load(Ordering::Acquire)
}

#[tauri::command]
fn desktop_queue_state(running: bool, app: tauri::AppHandle) {
    let state = app.state::<DesktopState>();
    state.queue_running.store(running, Ordering::Release);
    if running { state.queue_cancel_requested.store(false, Ordering::Release); }
    try_finish_exit(&app);
}

#[tauri::command]
fn desktop_queue_cancel_requested(app: tauri::AppHandle) -> bool {
    app.state::<DesktopState>().queue_cancel_requested.load(Ordering::Acquire)
}

#[tauri::command]
fn desktop_exit_action(action: String, app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<DesktopState>();
    match action.as_str() {
        "keep" => { state.exit_requested.store(false, Ordering::Release); restore_main(&app); }
        "hide" => {
            if !state.tray_available.load(Ordering::Acquire) { return Err("系统托盘不可用，无法隐藏窗口".into()); }
            if let Some(window) = app.get_webview_window("main") { window.hide().map_err(|e| e.to_string())?; }
        }
        "wait" => { state.exit_requested.store(true, Ordering::Release); try_finish_exit(&app); }
        "cancel" => {
            state.exit_requested.store(true, Ordering::Release);
            state.queue_cancel_requested.store(true, Ordering::Release);
            let tasks = app.state::<Tasks>();
            let pending: Vec<_> = tasks.lock().map_err(|_| "任务锁不可用")?.values().cloned().collect();
            for task in pending {
                let mut snapshot = task.snapshot.lock().map_err(|_| "任务状态锁不可用")?;
                if snapshot["status"] == "running" {
                    let mut child = task.process.lock().map_err(|_| "工作进程锁不可用")?;
                    let _ = child.kill();
                    snapshot["status"] = json!("cancelling");
                    snapshot["message"] = json!("正在取消任务并清理缓存");
                }
            }
            let _ = app.emit("desktop-cancel-queue", ());
            try_finish_exit(&app);
        }
        _ => return Err("退出操作无效".into()),
    }
    Ok(())
}

#[tauri::command]
fn desktop_close_preference(value: String, app: tauri::AppHandle) -> Result<(), String> {
    if !matches!(value.as_str(), "ask" | "hide" | "quit") { return Err("关闭行为无效".into()); }
    let location = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&location).map_err(|e| e.to_string())?;
    let path = location.join("desktop-close-v1.json");
    let mut temp = tempfile::Builder::new().prefix(".qe-close-").tempfile_in(&location).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut temp, &json!({ "mode": value })).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    temp.persist(&path).map_err(|e| e.error.to_string())?;
    Ok(())
}

#[tauri::command]
fn desktop_close_preference_read(app: tauri::AppHandle) -> String {
    app.path().app_local_data_dir().ok().and_then(|dir| fs::read(dir.join("desktop-close-v1.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| value["mode"].as_str().map(str::to_owned))
        .filter(|mode| matches!(mode.as_str(), "ask" | "hide" | "quit"))
        .unwrap_or_else(|| "ask".into())
}

#[tauri::command]
fn start_task(
    config: Value,
    tasks: State<'_, Tasks>,
    activity: State<'_, Arc<Activity>>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    let compressing = config.get("compress").is_some();
    activity.reserve()?;
    let mut reservation = Some(ActivityGuard(activity.inner().clone()));
    let mut tasks = tasks.lock().unwrap();
    let id = format!(
        "{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let plan = if compressing { None } else {
        let preflight = cache_policy::plan(&config, &cache_legacy()?)?;
        if preflight["ok"] != true { return Err(preflight["warning"].as_str().unwrap_or("缓存空间不足").into()); }
        Some(preflight)
    };
    let worker = worker_path()?;
    // Compression keeps its historical private scratch and is not governed by the extraction cache policy.
    let scratch = if compressing {
        let path = project_directory()?.join(".work").join("t").join(&id);
        fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        Some(path)
    } else { None };
    let mut lease = if let Some(plan) = &plan {
        let base = Path::new(plan["path"].as_str().ok_or("缓存计划目录无效")?);
        Some(cache_store::create(&cache_index(&app)?, base)?)
    } else { None };
    let request = match task_request(&config, &id, lease.as_ref().map(|lease| lease.path.as_path())) {
        Ok(request) => request,
        Err(error) => {
            if let Some(lease) = lease.take() { let _ = lease.finish(); }
            if let Some(scratch) = &scratch { let _ = fs::remove_dir_all(scratch); }
            return Err(error);
        }
    };
    let mut command = Command::new(worker);
    command.creation_flags(0x08000000);
    command.env("QE_RESULT_INDEX", result_index(&app)?);
    if let (Some(lease), Some(plan)) = (&lease, &plan) {
        command.env("TEMP", &lease.path).env("TMP", &lease.path)
            .env("QE_CACHE_RESERVE_BYTES", plan["reserve_bytes"].as_u64().unwrap_or(0).to_string())
            .env("QE_OUTPUT_RESERVE_BYTES", plan["output_reserve_bytes"].as_u64().unwrap_or(0).to_string());
    } else if let Some(scratch) = &scratch {
        command.env("TEMP", scratch).env("TMP", scratch);
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut process = match command.spawn() {
        Ok(process) => process,
        Err(error) => {
            if let Some(lease) = lease.take() { let _ = lease.finish(); }
            if let Some(scratch) = &scratch { let _ = fs::remove_dir_all(scratch); }
            return Err(error.to_string());
        }
    };
    let job = match worker_job::WorkerJob::for_process(&process) {
        Ok(job) => Arc::new(job),
        Err(error) => {
            let _ = process.kill();
            let _ = process.wait();
            if let Some(lease) = lease.take() { let _ = lease.finish(); }
            if let Some(scratch) = &scratch { let _ = fs::remove_dir_all(scratch); }
            return Err(format!("无法绑定解压工作进程 Job：{error}"));
        }
    };
    let write = process.stdin.take().ok_or_else(|| "解压工作进程无法接收请求".to_string())
        .and_then(|mut stdin| stdin.write_all(format!("{request}\n").as_bytes()).map_err(|e| e.to_string()));
    if let Err(error) = write {
        let _ = process.kill();
        let _ = process.wait();
        if let Some(lease) = lease.take() { let _ = lease.finish(); }
        if let Some(scratch) = &scratch { let _ = fs::remove_dir_all(scratch); }
        return Err(error.to_string());
    }
    let stdout = match process.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = process.kill();
            let _ = process.wait();
            if let Some(lease) = lease.take() { let _ = lease.finish(); }
            if let Some(scratch) = &scratch { let _ = fs::remove_dir_all(scratch); }
            return Err("解压工作进程未返回结果".into());
        }
    };
    let cache_path = lease.as_ref().map(|lease| lease.path.to_string_lossy().into_owned());
    let snapshot = json!({"id":id,"status":"running","cache_path":cache_path,"message":if compressing {"正在压缩归档"} else {"正在扫描和解压归档"}});
    let task = Task {
        snapshot: Arc::new(Mutex::new(snapshot.clone())),
        process: Arc::new(Mutex::new(process)),
        job,
    };
    tasks.insert(id.clone(), task.clone());
    let timeout = Duration::from_secs(
        config["timeout_seconds"]
            .as_u64()
            .unwrap_or(3600)
            .clamp(1, 86400),
    );
    let reservation = reservation.take().expect("解压保留锁丢失");
    let completion_app = app.clone();
    std::thread::spawn(move || {
        let _activity_guard = reservation;
        use std::io::Read;
        let reader = std::thread::spawn(move || {
            let mut report = Vec::new();
            stdout
                .take(32 * 1024 * 1024)
                .read_to_end(&mut report)
                .map(|_| report)
        });
        let start = Instant::now();
        let mut timed_out = false;
        let mut disk_exhausted: Option<&'static str> = None;
        let mut last_space_check = Instant::now() - Duration::from_secs(1);
        let mut process_error = None;
        loop {
            let mut child = task.process.lock().unwrap();
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {},
                Err(error) => {
                    process_error = Some(format!("无法监测工作进程：{error}"));
                    let _ = task.job.terminate();
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
            if start.elapsed() > timeout {
                timed_out = true;
                let _ = task.job.terminate();
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            if !compressing && lease.is_some() && last_space_check.elapsed() >= Duration::from_secs(1) {
                last_space_check = Instant::now();
                if let Some(plan) = &plan {
                    let cache_reserve = plan["reserve_bytes"].as_u64().unwrap_or(0);
                    let output_reserve = plan["output_reserve_bytes"].as_u64().unwrap_or(0);
                    let output = config["output_dir"].as_str().map(Path::new);
                    let cache_low = lease.as_ref().and_then(|lease| cache_policy::free_space(&lease.path).ok())
                        .is_some_and(|free| free < cache_reserve);
                    let output_low = output.and_then(|path| cache_policy::free_space(path).ok())
                        .is_some_and(|free| free < output_reserve);
                    if cache_low || output_low {
                        disk_exhausted = Some(if cache_low { "CACHE_DISK_FULL" } else { "OUTPUT_DISK_FULL" });
                        let _ = task.job.terminate();
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
            drop(child);
            std::thread::sleep(Duration::from_millis(100));
        }
        let report = reader.join().ok().and_then(Result::ok)
            .and_then(|buf| serde_json::from_slice::<Value>(&buf).ok());
        let cleanup = if let Some(lease) = lease.take() { lease.finish() }
            else if let Some(scratch) = &scratch {
                let result = fs::remove_dir_all(scratch);
                json!({"released_bytes":0,"pending_bytes":0,
                    "errors":result.err().map(|error| vec![error.to_string()]).unwrap_or_default()})
            } else { json!({"released_bytes":0,"pending_bytes":0,"errors":[]}) };
        let mut snapshot = task.snapshot.lock().unwrap();
        if snapshot["status"] == "cancelling" {
            *snapshot = json!({"id":id,"status":"cancelled","message":"任务已取消"});
        } else if timed_out {
            *snapshot = json!({"id":id,"status":"failed","error":"任务已超过处理时限"});
        } else if let Some(code) = disk_exhausted {
            *snapshot = json!({"id":id,"status":"failed","error_code":code,"error":"磁盘可用空间低于安全预留，任务已停止"});
        } else if let Some(error) = process_error {
            *snapshot = json!({"id":id,"status":"failed","error":error});
        } else if let Some(report) = report {
            let success = report["ok"] == true;
            let message = report["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if success {
                        if compressing {"压缩完成"} else {"解压完成"}.into()
                    } else {
                        if compressing {"压缩存在失败"} else {"解压存在失败"}.into()
                    }
                });
            let failures = report["failures"].as_u64().unwrap_or(0);
            let issues = report["issues"].as_array().cloned().unwrap_or_default();
            let error_code = report["error_code"].clone();
            let low_integrity_write = error_code == "LOW_INTEGRITY"
                || issues.iter().any(|issue| issue["code"] == "LOW_INTEGRITY");
            let deployment_advice = if (!success || failures > 0) && low_integrity_write {
                Some("程序处于低完整性级别且写入失败：请由用户将完整便携包手动安装到独立的用户安装目录后正常启动；不要提升权限或修改系统安全策略。")
            } else {
                None
            };
            let outcome = report["outcome"]
                .as_str()
                .unwrap_or(if success { "completed" } else { "failed" })
                .to_string();
            let password_verified = report["password_verified"].as_bool().unwrap_or(false);
            *snapshot = json!({"id":id,"status":if success {"succeeded"} else {"failed"},"progress":if success && failures == 0 {100} else {0},"message":message,"error":report["error"],"error_code":error_code,"issues":issues,"deployment_advice":deployment_advice,"outcome":outcome,"failures":failures,"password_verified":password_verified,"report":report});
        } else {
            *snapshot = json!({"id":id,"status":"failed","error":"解压工作进程未返回结果"});
        }
        snapshot["cache_path"] = json!(cache_path);
        snapshot["cleanup"] = cleanup;
        if snapshot["status"] == "cancelled"
            && (snapshot["cleanup"]["pending_bytes"].as_u64().unwrap_or(0) > 0
                || snapshot["cleanup"]["errors"].as_array().is_some_and(|errors| !errors.is_empty())) {
            snapshot["status"] = json!("cancelled_cleanup_pending");
            snapshot["message"] = json!("任务已取消，部分临时文件待清理");
        }
        let completed = snapshot["status"] == "succeeded" && snapshot["report"]["outcome"] == "completed";
        let output = snapshot["report"]["result_root"].as_str().map(PathBuf::from);
        drop(snapshot);
        if completed {
            if let Some(path) = output.filter(|path| path.is_dir()) {
                if let Ok(mut recent) = completion_app.state::<DesktopState>().last_output.lock() {
                    *recent = Some(path);
                }
            }
        }
        drop(_activity_guard);
        try_finish_exit(&completion_app);
    });
    Ok(snapshot)
}

#[tauri::command]
fn get_task_status(task_id: String, tasks: State<'_, Tasks>) -> Result<Value, String> {
    tasks
        .lock()
        .unwrap()
        .get(&task_id)
        .map(|task| task.snapshot.lock().unwrap().clone())
        .ok_or_else(|| "任务不存在".into())
}

#[tauri::command]
fn cancel_task(task_id: String, tasks: State<'_, Tasks>) -> Result<(), String> {
    let task = tasks
        .lock()
        .unwrap()
        .get(&task_id)
        .cloned()
        .ok_or("任务不存在")?;
    let mut snapshot = task.snapshot.lock().unwrap();
    if snapshot["status"] == "running" {
        let job_error = task.job.terminate().err();
        let mut process = task.process.lock().unwrap();
        let kill_error = process.kill().err();
        let _ = process.wait();
        if let Some(error) = job_error {
            return Err(format!("无法终止解压工作进程树：{error}"));
        }
        if let Some(error) = kill_error {
            return Err(format!("无法停止解压工作进程：{error}"));
        }
        snapshot["status"] = json!("cancelling");
        snapshot["message"] = json!("正在清理临时文件");
    }
    Ok(())
}

fn vault_call(
    name: &str,
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    let _lock = state.operation.lock().map_err(|_| "密码库暂时不可用")?;
    let result = vault::command(&state.path, name, payload)?;
    if matches!(
        name,
        "vault_save" | "vault_update" | "vault_delete" | "vault_settings" | "vault_used"
    ) {
        // Do not broadcast plaintext passwords or any request data.
        app.emit("vault-changed", ()).map_err(|e| e.to_string())?;
    }
    Ok(result)
}
#[tauri::command]
fn vault_list(
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    vault_call("vault_list", payload, state, app)
}
#[tauri::command]
fn vault_read(
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    vault_call("vault_read", payload, state, app)
}
#[tauri::command]
fn vault_save(
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    vault_call("vault_save", payload, state, app)
}
#[tauri::command]
fn vault_update(
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    vault_call("vault_update", payload, state, app)
}
#[tauri::command]
async fn open_vault_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("vault") {
        window.show().map_err(|e| e.to_string())?;
        window.unminimize().map_err(|e| e.to_string())?;
        window.set_focus().map_err(|e| e.to_string())?;
        return Ok(());
    }
    let directory = data_directory().map_err(|e| e.to_string())?.join("runtime");
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let window = tauri::WebviewWindowBuilder::new(
        &app,
        "vault",
        WebviewUrl::App("index.html?vault=1".into()),
    )
    .title("密码管理")
    .inner_size(680.0, 520.0)
    .data_directory(directory)
    .build()
    .map_err(|e| e.to_string())?;
    window.set_focus().map_err(|e| e.to_string())
}
#[tauri::command]
fn vault_delete(
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    vault_call("vault_delete", payload, state, app)
}
#[tauri::command]
fn vault_settings(
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    vault_call("vault_settings", payload, state, app)
}
#[tauri::command]
fn vault_used(
    payload: Value,
    state: State<'_, VaultState>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    vault_call("vault_used", payload, state, app)
}

#[tauri::command]
async fn organize_preview(
    payload: Value,
    state: State<'_, Organizer>,
    activity: State<'_, Arc<Activity>>,
) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let operation = state.operation.clone();
    let preview = state.preview.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        let _lock = operation
            .try_lock()
            .map_err(|_| "目录整理正在执行，请稍后重试")?;
        *preview.lock().map_err(|_| "目录整理预览暂时不可用")? = None;
        let options: Options =
            serde_json::from_value(payload).map_err(|_| "目录整理参数无效".to_string())?;
        let plan = organize::preview(&options).map_err(|e| e.to_string())?;
        let token = format!(
            "{}-{}",
            std::process::id(),
            PLAN_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let mut result = serde_json::to_value(&plan).map_err(|e| e.to_string())?;
        result["token"] = json!(token);
        *preview.lock().map_err(|_| "目录整理预览暂时不可用")? = Some((token, plan));
        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn organize_execute(
    payload: Value,
    state: State<'_, Organizer>,
    activity: State<'_, Arc<Activity>>,
) -> Result<Value, String> {
    let token = payload["token"].as_str().ok_or("缺少预览令牌")?.to_string();
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let operation = state.operation.clone();
    let preview = state.preview.clone();
    let log = recovery_log()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        let _lock = operation
            .try_lock()
            .map_err(|_| "目录整理正在执行，请稍后重试")?;
        let mut saved = preview.lock().map_err(|_| "目录整理预览暂时不可用")?;
        if saved
            .as_ref()
            .is_none_or(|(expected, _)| expected != &token)
        {
            return Err("预览令牌无效，请重新预览".into());
        }
        let (_, plan) = saved.take().ok_or("请先预览目录整理结果")?;
        drop(saved);
        organize::execute(&plan, &log)
            .map(|summary| json!(summary))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn organize_recover(
    payload: Value,
    state: State<'_, Organizer>,
    activity: State<'_, Arc<Activity>>,
) -> Result<Value, String> {
    let _ = payload;
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let operation = state.operation.clone();
    let preview = state.preview.clone();
    let log = recovery_log()?;
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        let _lock = operation
            .try_lock()
            .map_err(|_| "目录整理正在执行，请稍后重试")?;
        *preview.lock().map_err(|_| "目录整理预览暂时不可用")? = None;
        organize::recover(&log)
            .map(|summary| json!(summary))
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn move_token() -> Result<String, String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn move_journal(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let directory = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    for parent in directory.ancestors().filter(|parent| !parent.as_os_str().is_empty()) {
        match fs::symlink_metadata(parent) {
            Ok(metadata) => {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 || !metadata.is_dir() {
                    return Err("移动恢复目录包含链接、重解析点或非目录".into());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error.to_string()),
        }
    }
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    for parent in directory.ancestors().filter(|parent| !parent.as_os_str().is_empty()) {
        use std::os::windows::fs::MetadataExt;
        let metadata = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
        if metadata.file_attributes() & 0x400 != 0 || !metadata.is_dir() {
            return Err("移动恢复目录包含链接、重解析点或非目录".into());
        }
    }
    Ok(directory.join("move-recovery.json"))
}

fn move_rows(options: &move_batch::Options) -> Vec<move_paths::BatchPathRow> {
    options.rows.iter().map(|row| move_paths::BatchPathRow {
        input: row.input.clone(), output: row.output.clone(),
    }).collect()
}

#[tauri::command]
async fn validate_batch_paths(rows: Vec<move_paths::BatchPathRow>) -> Vec<String> {
    let count = rows.len();
    let root = project_directory();
    tauri::async_runtime::spawn_blocking(move || {
        match root {
            Ok(root) => move_paths::validate(rows, Some(&root), false),
            Err(error) => vec![error; rows.len()],
        }
    }).await.unwrap_or_else(|error| vec![error.to_string(); count])
}

#[tauri::command]
async fn move_preview(
    options: move_batch::Options,
    state: State<'_, Mover>,
    activity: State<'_, Arc<Activity>>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let operation = state.operation.clone();
    let saved = state.preview.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        let _lock = operation.try_lock().map_err(|_| "移动任务正在运行")?;
        *saved.lock().map_err(|_| "移动预览暂时不可用")? = None;
        let root = project_directory()?;
        let failures = move_paths::validate(move_rows(&options), Some(&root), true);
        if let Some((index, message)) = failures.iter().enumerate().find(|(_, error)| !error.is_empty()) {
            return Err(format!("第 {} 行: {message}", index + 1));
        }
        let rows = move_rows(&options);
        let journal = move_journal(&app)?;
        if move_paths::overlaps_protected(&rows, &journal) {
            return Err("移动目录与恢复日志或其父目录交叉".into());
        }
        let plan = move_batch::preview(&options).map_err(|e| e.to_string())?;
        let token = move_token()?;
        let mut result = serde_json::to_value(&plan).map_err(|e| e.to_string())?;
        result["token"] = json!(token);
        *saved.lock().map_err(|_| "移动预览暂时不可用")? = Some(MovePreview {
            token, plan, rows, expires: Instant::now() + MOVE_PREVIEW_TTL,
        });
        Ok(result)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn move_execute(
    token: String,
    state: State<'_, Mover>,
    activity: State<'_, Arc<Activity>>,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let operation = state.operation.clone();
    let preview = state.preview.clone();
    let cancel = state.cancel.clone();
    let running = state.running.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        let _lock = operation.try_lock().map_err(|_| "移动任务正在运行")?;
        let (plan, rows) = {
            let mut saved = preview.lock().map_err(|_| "移动预览暂时不可用")?;
            if saved.as_ref().is_none_or(|entry| entry.token != token || Instant::now() >= entry.expires) {
                *saved = None;
                return Err("移动预览令牌无效或已过期，请重新预览".into());
            }
            let entry = saved.take().ok_or("请先预览移动任务")?;
            (entry.plan, entry.rows)
        };
        let journal = move_journal(&app)?;
        let root = project_directory()?;
        let failures = move_paths::validate(rows.clone(), Some(&root), true);
        if let Some((index, message)) = failures.iter().enumerate().find(|(_, error)| !error.is_empty()) {
            return Err(format!("第 {} 行: {message}", index + 1));
        }
        if move_paths::overlaps_protected(&rows, &journal) {
            return Err("移动目录与恢复日志或其父目录交叉".into());
        }
        cancel.store(false, Ordering::Release);
        running.store(true, Ordering::Release);
        struct Running(Arc<AtomicBool>);
        impl Drop for Running { fn drop(&mut self) { self.0.store(false, Ordering::Release); } }
        let _running = Running(running);
        move_batch::execute(&plan, &journal, &cancel)
            .map(|summary| json!(summary)).map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn move_cancel(state: State<'_, Mover>) -> Result<(), String> {
    if !state.running.load(Ordering::Acquire) { return Err("当前没有运行中的移动任务".into()); }
    state.cancel.store(true, Ordering::Release);
    Ok(())
}

async fn move_restore(
    state: State<'_, Mover>,
    activity: State<'_, Arc<Activity>>,
    app: tauri::AppHandle,
    undo: bool,
) -> Result<Value, String> {
    activity.reserve()?;
    let reservation = ActivityGuard(activity.inner().clone());
    let operation = state.operation.clone();
    let preview = state.preview.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _reservation = reservation;
        let _lock = operation.try_lock().map_err(|_| "移动任务正在运行")?;
        *preview.lock().map_err(|_| "移动预览暂时不可用")? = None;
        let journal = move_journal(&app)?;
        (if undo { move_batch::undo(&journal) } else { move_batch::recover(&journal) })
            .map(|summary| json!(summary)).map_err(|e| e.to_string())
    }).await.map_err(|e| e.to_string())?
}
#[tauri::command]
async fn move_undo(state: State<'_, Mover>, activity: State<'_, Arc<Activity>>, app: tauri::AppHandle) -> Result<Value, String> {
    move_restore(state, activity, app, true).await
}
#[tauri::command]
async fn move_recover(state: State<'_, Mover>, activity: State<'_, Arc<Activity>>, app: tauri::AppHandle) -> Result<Value, String> {
    move_restore(state, activity, app, false).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_root_selection() {
        assert_eq!(
            project_root_for_worker(Path::new(r"D:\QuickExtract\runtime\desktop")),
            PathBuf::from(r"D:\QuickExtract")
        );
        assert_eq!(
            project_root_for_worker(Path::new(r"C:\QuickExtract\release\QuickExtract")),
            PathBuf::from(r"C:\QuickExtract")
        );
        assert_eq!(
            project_root_for_worker(Path::new(r"C:\QuickExtract")),
            PathBuf::from(r"C:\QuickExtract")
        );
        assert_eq!(
            project_root_for_worker(Path::new(r"C:\QuickExtract\target\debug")),
            PathBuf::from(r"C:\QuickExtract")
        );
    }
    #[test]
    fn task_request_uses_managed_cache_path() {
        let config = json!({"input_dir":r"C:\input", "output_dir":r"C:\output", "temp_mode":"custom", "temp_dir":r"D:\scratch"});
        assert!(task_request(&config, "test", None).is_err());
        let request = task_request(&config, "test", Some(Path::new(r"D:\scratch\managed"))).unwrap();
        assert_eq!(request["temp_dir"], r"D:\scratch\managed");
    }
    #[test]
    fn compression_task_requires_absolute_paths_and_extract_password_layers_pass_through() {
        let config = json!({"output_dir":r"C:\output", "compress":{"sources":[{"id":"source","path":r"C:\photos"}],"projects":[]}});
        let request = task_request(&config, "test", None).unwrap();
        assert_eq!(request["op"], "compress");
        assert_eq!(request["id"], "test");
        assert_eq!(request["compress"], config["compress"]);
        assert!(task_request(&json!({"output_dir":"relative","compress":config["compress"]}), "id", None).is_err());
        assert!(task_request(&json!({"output_dir":r"C:\output","compress":{"sources":[{"id":"a","path":"relative"}]}}), "id", None).is_err());
        let extraction = task_request(&json!({"input_dir":"input","output_dir":r"C:\output","temp_mode":"output","layer_passwords":["outer","inner"]}), "extract", Some(Path::new(r"C:\cache\task"))).unwrap();
        assert_eq!(extraction["layer_passwords"], json!(["outer", "inner"]));
        assert_eq!(extraction["volume_queue_dirs"], json!([]));
        assert_eq!(extraction["volume_cross_dirs"], true);
        assert_eq!(extraction["volume_enabled"], true);
        assert_eq!(extraction["volume_delete_confirmed"], false);
        let options = json!({"input_dir":"input","output_dir":r"C:\output", "volume_enabled":true,
            "volume_cross_dirs":false,"volume_dirs":["archive"],"volume_files":["part1.7z"],
            "volume_preferred":["part2.7z"],"volume_queue_dirs":["queue"],"volume_delete_confirmed":true,"output_mode":"leaf_directory"});
        let extraction = task_request(&options, "extract", Some(Path::new(r"C:\cache\task"))).unwrap();
        for key in ["volume_enabled", "volume_cross_dirs", "volume_dirs", "volume_files", "volume_preferred", "volume_queue_dirs", "volume_delete_confirmed", "output_mode"] {
            assert_eq!(extraction[key], options[key]);
        }
    }
    #[test]
    fn exit_waits_for_worker_cleanup_and_entire_batch_queue() {
        assert!(!exit_ready(true, true, false));
        assert!(!exit_ready(true, false, true));
        assert!(!exit_ready(true, true, true));
        assert!(!exit_ready(false, false, false));
        assert!(exit_ready(true, false, false));
    }
    #[test]
    fn extraction_and_organization_share_reservation() {
        let activity = Arc::new(Activity::default());
        activity.reserve().unwrap();
        let task = ActivityGuard(activity.clone());
        assert!(activity.reserve().is_err());
        drop(task);
        activity.reserve().unwrap();
        activity.release();
    }
}

fn main() {
    let instance = match desktop_instance::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None) => return,
        Err(error) => panic!("{error}"),
    };
    let vault_path = data_directory()
        .expect("无法定位密码库目录")
        .join("passwords.dat");
    tauri::Builder::default()
        .manage(Tasks::default())
        .manage(Arc::new(Activity::default()))
        .manage(DesktopState::default())
        .manage(Arc::new(cache_store::EmptyPreview::default()))
        .manage(Arc::new(cache_store::MarkerPreview::default()))
        .manage(VaultState {
            path: vault_path,
            operation: Mutex::new(()),
        })
        .manage(Organizer::default())
        .manage(Mover::default())
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            let index = cache_index(app.handle()).map_err(std::io::Error::other)?;
            std::thread::spawn(move || { let _ = cache_store::recover(&index); });
            let directory = data_directory()
                .map_err(std::io::Error::other)?
                .join("runtime");
            fs::create_dir_all(&directory)?;
            tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
                .data_directory(directory)
                .build()?;
            let tray_setup = (|| -> tauri::Result<TrayItems> {
            let show = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
            let output = MenuItem::with_id(app, "recent", "打开最近成功输出目录", false, None::<&str>)?;
            let status = MenuItem::with_id(app, "status", "状态：空闲", false, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出轻解", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &output, &status, &quit])?;
            let icon = app.default_window_icon().ok_or(tauri::Error::AssetNotFound("tray icon".into()))?;
            TrayIconBuilder::new()
                .icon(icon.clone())
                .tooltip("轻解")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => restore_main(app),
                    "recent" if !runtime_busy(app) => {
                        if let Ok(recent) = app.state::<DesktopState>().last_output.lock() {
                            if let Some(path) = recent.as_ref().filter(|path| path.is_dir()) {
                                let _ = Command::new("explorer.exe").arg(path).spawn();
                            }
                        }
                    },
                    "quit" => request_quit(app),
                    _ => {},
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(event, TrayIconEvent::Click { button: MouseButton::Left,
                        button_state: MouseButtonState::Up, .. } | TrayIconEvent::DoubleClick { .. }) {
                        restore_main(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(TrayItems { status, output })
            })();
            match tray_setup {
                Ok(items) => {
                    *app.state::<DesktopState>().tray.lock().unwrap() = Some(items);
                    app.state::<DesktopState>().tray_available.store(true, Ordering::Release);
                }
                Err(error) => log_tray_setup_error(app.handle(), &error),
            }
            instance.listen(app.handle().clone());
            let monitor = app.handle().clone();
            std::thread::spawn(move || {
                let mut was_busy = false;
                loop {
                    let busy = runtime_busy(&monitor);
                    if busy != was_busy { refresh_tray(&monitor); was_busy = busy; }
                    if monitor.state::<DesktopState>().exit_requested.load(Ordering::Acquire) && !busy {
                        monitor.exit(0);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_task,
            desktop_queue_state,
            desktop_queue_cancel_requested,
            desktop_tray_available,
            desktop_exit_action,
            desktop_close_preference,
            desktop_close_preference_read,
            get_task_status,
            cancel_task,
            cache_plan,
            cache_list,
            cache_clean,
            cache_clean_legacy,
            cache_empty_scan,
            cache_empty_clean,
            result_marker_scan,
            result_marker_clean,
            cache_open,
            probe_output,
            open_vault_window,
            vault_list,
            vault_read,
            vault_save,
            vault_update,
            vault_delete,
            vault_settings,
            vault_used,
            organize_preview,
            organize_execute,
            organize_recover,
            validate_batch_paths,
            move_preview,
            move_execute,
            move_cancel,
            move_undo,
            move_recover
        ])
        .build(tauri::generate_context!())
        .expect("构建快速解压应用失败")
        .run(|app, event| match event {
            tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::CloseRequested { api, .. }, .. }
                if label == "main" => {
                api.prevent_close();
                {
                    let preference = app.path().app_local_data_dir().ok()
                        .and_then(|dir| fs::read(dir.join("desktop-close-v1.json")).ok())
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                        .and_then(|value| value["mode"].as_str().map(str::to_owned))
                        .unwrap_or_else(|| "ask".into());
                    match preference.as_str() {
                        "hide" if app.state::<DesktopState>().tray_available.load(Ordering::Acquire) => {
                            if let Some(window) = app.get_webview_window("main") {
                                if window.hide().is_err() { restore_main(app); let _ = app.emit("desktop-close-requested", ()); }
                            }
                        },
                        "quit" => request_quit(app),
                        _ => { restore_main(app); let _ = app.emit("desktop-close-requested", ()); }
                    }
                }
            },
            tauri::RunEvent::ExitRequested { api, .. } if runtime_busy(app) => {
                api.prevent_exit();
                if !app.state::<DesktopState>().exit_requested.load(Ordering::Acquire) { request_quit(app); }
            },
            _ => {},
        });
}
