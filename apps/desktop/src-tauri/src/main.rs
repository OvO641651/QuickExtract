#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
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

fn app_directory() -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let directory = executable
        .parent()
        .ok_or_else(|| "无法定位程序目录".to_string())?
        .to_path_buf();
    if directory.join("quickextract-worker.exe").is_file() {
        return Ok(directory);
    }
    let bundled = directory
        .join("release")
        .join("QuickExtract");
    if bundled.join("quickextract-worker.exe").is_file() {
        return Ok(bundled);
    }
    Err("缺少解压工作进程，请完整解包发布目录。".into())
}

fn worker_path() -> Result<PathBuf, String> {
    Ok(app_directory()?.join("quickextract-worker.exe"))
}

#[tauri::command]
fn start_task(config: Value, tasks: State<'_, Tasks>) -> Result<Value, String> {
    let input = config["input_dir"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or("请选择输入目录")?;
    let output = config["output_dir"]
        .as_str()
        .filter(|p| !p.trim().is_empty())
        .ok_or("请选择输出目录")?;
    let mut tasks = tasks.lock().unwrap();
    if tasks
        .values()
        .any(|task| task.snapshot.lock().unwrap()["status"] == "running")
    {
        return Err("已有任务正在运行".into());
    }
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
    std::thread::spawn(move || {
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
            *snapshot = json!({"id":id,"status":if success {"succeeded"} else {"failed"},"progress":100,"message":if success {"解压完成"} else {"解压存在失败"},"error":report["error"],"report":report});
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

fn main() {
    tauri::Builder::default()
        .manage(Tasks::default())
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
            cancel_task
        ])
        .run(tauri::generate_context!())
        .expect("启动快速解压失败");
}
