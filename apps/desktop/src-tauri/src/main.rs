#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod vault;

use quickextract_core::organize::{self, Options, Plan};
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
use tauri::State;

#[derive(Clone)]
struct Task {
    snapshot: Arc<Mutex<Value>>,
    process: Arc<Mutex<Child>>,
}

type Tasks = Mutex<HashMap<String, Task>>;

#[derive(Default)]
struct Organizer {
    preview: Arc<Mutex<Option<(String, Plan)>>>,
    operation: Arc<Mutex<()>>,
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
    // Portable builds put the worker in <root>/release/QuickExtract.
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
    Ok(project_directory()?.join(".quickextract-data"))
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

#[tauri::command]
fn start_task(
    config: Value,
    tasks: State<'_, Tasks>,
    activity: State<'_, Arc<Activity>>,
) -> Result<Value, String> {
    let input = config["input_dir"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or("请选择输入目录")?;
    let output = config["output_dir"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or("请选择输出目录")?;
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
    let request = json!({
        "id":id,"input":input,"output":output,"password":config["password"],
        "overwrite":config["overwrite"].as_bool().unwrap_or(false),
        "compact_dirs":config["compact_dirs"].as_bool().unwrap_or(false),
        "media":config["media"].as_str().unwrap_or("image"),
        "keep_other":config["keep_other"].as_bool().unwrap_or(false),
        "delete_source":config["delete_source"].as_bool().unwrap_or(false),
        "engine":config["engine"].as_str().unwrap_or("auto"),
        "nested_min_bytes":config["nested_min_bytes"].as_u64().unwrap_or(0),
        "limits": {
            "max_bytes":config["limits"]["max_bytes"].as_u64().unwrap_or(40 * 1024 * 1024 * 1024),
            "max_entries":config["limits"]["max_entries"].as_u64().unwrap_or(20_000),
            "max_depth":config["limits"]["max_depth"].as_u64().unwrap_or(12)
        }
    });
    let worker = worker_path()?;
    let scratch = worker.parent().unwrap().join("work").join(&id);
    fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
    let mut command = Command::new(worker);
    command
        .creation_flags(0x08000000)
        .env("TEMP", &scratch)
        .env("TMP", &scratch)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut process = match command.spawn() {
        Ok(process) => process,
        Err(error) => {
            let _ = fs::remove_dir_all(&scratch);
            return Err(error.to_string());
        }
    };
    let mut stdin = process.stdin.take().unwrap();
    let line = format!("{request}\n");
    if let Err(error) = stdin.write_all(line.as_bytes()) {
        let _ = process.kill();
        let _ = process.wait();
        let _ = fs::remove_dir_all(&scratch);
        return Err(error.to_string());
    }
    drop(stdin);
    let stdout = process.stdout.take().unwrap();
    let snapshot = json!({"id":id,"status":"running","message":"正在扫描和解压归档"});
    let task = Task {
        snapshot: Arc::new(Mutex::new(snapshot.clone())),
        process: Arc::new(Mutex::new(process)),
    };
    tasks.insert(id.clone(), task.clone());
    let timeout = Duration::from_secs(
        config["timeout_seconds"]
            .as_u64()
            .unwrap_or(3600)
            .clamp(1, 86400),
    );
    let reservation = reservation.take().expect("解压保留锁丢失");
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
        loop {
            let mut child = task.process.lock().unwrap();
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            if start.elapsed() > timeout {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            drop(child);
            std::thread::sleep(Duration::from_millis(100));
        }
        let report = reader
            .join()
            .ok()
            .and_then(Result::ok)
            .and_then(|buf| serde_json::from_slice::<Value>(&buf).ok());
        let _ = fs::remove_dir_all(&scratch);
        let mut snapshot = task.snapshot.lock().unwrap();
        if snapshot["status"] == "cancelling" {
            *snapshot = json!({"id":id,"status":"cancelled","message":"任务已取消"});
        } else if timed_out {
            *snapshot = json!({"id":id,"status":"failed","error":"任务已超过处理时限"});
        } else if let Some(report) = report {
            let success = report["ok"] == true;
            let message = report["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if success {
                        "解压完成".into()
                    } else {
                        "解压存在失败".into()
                    }
                });
            let failures = report["failures"].as_u64().unwrap_or(0);
            let outcome = report["outcome"]
                .as_str()
                .unwrap_or(if success { "completed" } else { "partial" })
                .to_string();
            let password_verified = report["password_verified"].as_bool().unwrap_or(false);
            *snapshot = json!({"id":id,"status":if success {"succeeded"} else {"failed"},"progress":100,"message":message,"error":report["error"],"outcome":outcome,"failures":failures,"password_verified":password_verified,"report":report});
        } else {
            *snapshot = json!({"id":id,"status":"failed","error":"解压工作进程未返回结果"});
        }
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
        task.process
            .lock()
            .unwrap()
            .kill()
            .map_err(|e| e.to_string())?;
        snapshot["status"] = json!("cancelling");
        snapshot["message"] = json!("正在清理临时文件");
    }
    Ok(())
}

fn vault_call(name: &str, payload: Value, state: State<'_, VaultState>) -> Result<Value, String> {
    let _lock = state.operation.lock().map_err(|_| "密码库暂时不可用")?;
    vault::command(&state.path, name, payload)
}
#[tauri::command]
fn vault_list(payload: Value, state: State<'_, VaultState>) -> Result<Value, String> {
    vault_call("vault_list", payload, state)
}
#[tauri::command]
fn vault_read(payload: Value, state: State<'_, VaultState>) -> Result<Value, String> {
    vault_call("vault_read", payload, state)
}
#[tauri::command]
fn vault_save(payload: Value, state: State<'_, VaultState>) -> Result<Value, String> {
    vault_call("vault_save", payload, state)
}
#[tauri::command]
fn vault_delete(payload: Value, state: State<'_, VaultState>) -> Result<Value, String> {
    vault_call("vault_delete", payload, state)
}
#[tauri::command]
fn vault_settings(payload: Value, state: State<'_, VaultState>) -> Result<Value, String> {
    vault_call("vault_settings", payload, state)
}
#[tauri::command]
fn vault_used(payload: Value, state: State<'_, VaultState>) -> Result<Value, String> {
    vault_call("vault_used", payload, state)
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_root_selection() {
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
    let vault_path = data_directory()
        .expect("无法定位密码库目录")
        .join("passwords.dat");
    tauri::Builder::default()
        .manage(Tasks::default())
        .manage(Arc::new(Activity::default()))
        .manage(VaultState {
            path: vault_path,
            operation: Mutex::new(()),
        })
        .manage(Organizer::default())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let directory = app_directory()
                .map_err(std::io::Error::other)?
                .join("runtime");
            fs::create_dir_all(&directory)?;
            tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
                .data_directory(directory)
                .build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_task,
            get_task_status,
            cancel_task,
            vault_list,
            vault_read,
            vault_save,
            vault_delete,
            vault_settings,
            vault_used,
            organize_preview,
            organize_execute,
            organize_recover
        ])
        .run(tauri::generate_context!())
        .expect("启动快速解压失败");
}
