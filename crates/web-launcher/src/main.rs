#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, GlobalFree, ERROR_ALREADY_EXISTS, HINSTANCE, HWND, POINT,
    },
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        LibraryLoader::GetModuleHandleW,
        Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        Threading::CreateMutexW,
    },
    UI::{
        Shell::{
            ShellExecuteExW, Shell_NotifyIconW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW,
            NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO,
            NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NOTIFYICONDATAW,
        },
        WindowsAndMessaging::*,
    },
};

const TRAY_MESSAGE: u32 = WM_APP + 1;
const REUSE_MESSAGE: u32 = WM_APP + 2;
const TIMER_ID: usize = 1;
const CREATE_NO_WINDOW: u32 = 0x08000000;
const MENU_OPEN: usize = 100;
const MENU_COPY: usize = 101;
const MENU_RESTART: usize = 102;
const MENU_LOG: usize = 103;
const MENU_EXIT: usize = 104;

struct Service {
    child: Child,
    url: String,
    instance: PathBuf,
    log: PathBuf,
}
struct State {
    directory: PathBuf,
    service: Option<Service>,
    status: String,
}
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static FALLBACK_WINDOW: AtomicBool = AtomicBool::new(false);

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}
fn error(message: &str) {
    if std::env::var_os("QUICKEXTRACT_TEST_STATE_FILE").is_some() {
        eprintln!("QuickExtract launcher: {message}");
        return;
    }
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(message).as_ptr(),
            wide("快速解压").as_ptr(),
            MB_ICONERROR | MB_OK,
        );
    }
}
fn hash_directory(path: &Path) -> u64 {
    // Stable per-install identity, insensitive to path case on Windows.
    path.to_string_lossy()
        .to_lowercase()
        .bytes()
        .fold(0xcbf29ce484222325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
        })
}
fn api_path(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    for runtime in [
        dir.join("runtime").join("web"),
        dir.to_path_buf(),
        dir.join("release").join("Web"),
    ] {
        let api = runtime.join("quickextract-api.exe");
        if api.is_file() {
            return Some((runtime, api));
        }
    }
    None
}
fn install_root_for_api(runtime: &Path) -> PathBuf {
    let parent = runtime.parent();
    if runtime.file_name().is_some_and(|name| name == "web")
        && parent.is_some_and(|p| p.file_name().is_some_and(|name| name == "runtime"))
    {
        return parent
            .and_then(Path::parent)
            .unwrap_or(runtime)
            .to_path_buf();
    }
    if runtime.file_name().is_some_and(|name| name == "Web")
        && parent.is_some_and(|p| p.file_name().is_some_and(|name| name == "release"))
    {
        return parent
            .and_then(Path::parent)
            .unwrap_or(runtime)
            .to_path_buf();
    }
    runtime.to_path_buf()
}
// A test switch suppresses only the unsolicited browser opening. A user click
// is always an explicit retry, even when the launcher's automatic open is off.
fn suppress_automatic_browser() -> bool {
    browser_switch_suppresses(std::env::var("QUICKEXTRACT_NO_BROWSER").ok().as_deref())
}
fn browser_switch_suppresses(value: Option<&str>) -> bool {
    value == Some("1")
}
fn browser_port(url: &str) -> Option<u16> {
    let port = url.strip_prefix("http://127.0.0.1:")?.parse::<u16>().ok()?;
    (port != 0).then_some(port)
}
fn open_with_shell(target: &str) -> Result<(), String> {
    // Isolated smoke tests observe attempted opens without ever launching a real browser.
    if std::env::var_os("QUICKEXTRACT_TEST_STATE_FILE").is_some() {
        let events = std::env::var_os("QUICKEXTRACT_TEST_BROWSER_EVENTS_FILE")
            .ok_or("测试模式未配置浏览器事件记录路径")?;
        let mut file = fs::OpenOptions::new().create(true).append(true).open(events)
            .map_err(|e| format!("无法记录浏览器测试事件：{e}"))?;
        writeln!(file, "{target}").map_err(|e| format!("无法写入浏览器测试事件：{e}"))?;
        return Ok(());
    }
    let verb = wide("open");
    let target = wide(target);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: target.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(format!("系统无法打开默认应用（Windows 错误 {}）", unsafe { GetLastError() }));
    }
    Ok(())
}
fn open_browser_with(
    url: &str,
    automatic: bool,
    suppress_auto: bool,
    is_healthy: impl FnOnce(&str) -> bool,
    launch: impl FnOnce(&str) -> Result<(), String>,
) -> Result<bool, String> {
    if automatic && suppress_auto {
        return Ok(false);
    }
    browser_port(url).ok_or_else(|| "无效的本地网页地址；仅允许 127.0.0.1 的有效端口。".to_string())?;
    if !is_healthy(url) {
        return Err("本地网页服务未就绪；请重启服务并查看日志。".into());
    }
    launch(url)?;
    Ok(true)
}
fn health(url: &str) -> bool {
    let Some(port) = browser_port(url) else {
        return false;
    };
    let Ok(address) = ("127.0.0.1", port).to_socket_addrs() else {
        return false;
    };
    let Some(address) = address.into_iter().next() else {
        return false;
    };
    let Ok(mut socket) = TcpStream::connect_timeout(&address, Duration::from_millis(500)) else {
        return false;
    };
    let _ = socket.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = socket.set_write_timeout(Some(Duration::from_millis(500)));
    if socket
        .write_all(b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = Vec::new();
    if socket.take(4096).read_to_end(&mut response).is_err() {
        return false;
    }
    let response = String::from_utf8_lossy(&response);
    let Some((headers, body)) = response.split_once("\r\n\r\n") else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    headers.starts_with("HTTP/1.1 200 ")
        && value["service"] == "quickextract"
        && value["status"] == "ready"
        && value["version"] == env!("CARGO_PKG_VERSION")
        && value["worker_ready"] == true
}
fn stop_service(state: &mut State) {
    if let Some(mut service) = state.service.take() {
        // The Child handle is obtained from this launcher instance's spawn; no PID-based
        // enumeration, global taskkill, or shared scratch cleanup is ever performed.
        let _ = service.child.kill();
        let _ = service.child.wait();
        let _ = fs::remove_file(service.instance.join("ready.json"));
    }
}
fn start_service(state: &mut State) -> Result<(), String> {
    let (runtime, api) =
        api_path(&state.directory).ok_or("找不到 quickextract-api.exe，请完整解压发布目录。")?;
    let web = runtime.join("web");
    let worker = runtime.join("quickextract-worker.exe");
    if !web.join("index.html").is_file() || !worker.is_file() {
        return Err("网页资源或解压 Worker 不完整，请重新构建发布目录。".into());
    }
    // Logs and readiness are persistent metadata; scratch is disposable and isolated.
    let install_root = install_root_for_api(&runtime);
    let runtime_data = install_root.join("data").join("web-instances");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let instance_id = format!("{:x}-{:x}", std::process::id(), stamp);
    let instance = runtime_data.join(&instance_id);
    let scratch = install_root.join(".work").join("web").join(&instance_id);
    fs::create_dir_all(&instance).map_err(|e| format!("无法创建实例目录：{e}"))?;
    fs::create_dir_all(&scratch).map_err(|e| format!("无法创建临时目录：{e}"))?;
    let log = instance.join("service.log");
    let log_out = File::create(&log).map_err(|e| format!("无法创建日志：{e}"))?;
    let log_err = log_out
        .try_clone()
        .map_err(|e| format!("无法复制日志句柄：{e}"))?;
    let ready = instance.join("ready.json");
    let mut command = Command::new(api);
    command
        .current_dir(&runtime)
        .creation_flags(CREATE_NO_WINDOW)
        .env("QUICKEXTRACT_READY_FILE", &ready)
        .env("QUICKEXTRACT_PORT", "18787")
        .env("QUICKEXTRACT_WEB_DIST", web)
        .env("QUICKEXTRACT_WORKER", worker)
        .env("QUICKEXTRACT_SCRATCH", scratch)
        .env("QUICKEXTRACT_NO_BROWSER", "1")
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));
    let zip = runtime.join("7zip").join("7z.exe");
    if zip.is_file() {
        command.env("QUICKEXTRACT_7ZIP", zip);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("无法启动本地网页服务：{e}"))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "网页服务在准备期间退出（{status}）；请检查日志：{}",
                log.display()
            ));
        }
        if let Ok(content) = fs::read_to_string(&ready) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                if value["pid"].as_u64() == Some(u64::from(child.id()))
                    && value["service"] == "quickextract"
                    && value["status"] == "ready"
                    && value["version"] == env!("CARGO_PKG_VERSION")
                    && value["worker_ready"] == true
                {
                    if let Some(url) = value["url"].as_str() {
                        if health(url) {
                            let url = url.to_string();
                            if let Some(path) = std::env::var_os("QUICKEXTRACT_TEST_STATE_FILE") {
                                let info = serde_json::json!({"pid": std::process::id(), "api_pid":child.id(),"url":url,"instance":instance,"status":"ready"});
                                let _ = fs::write(path, info.to_string());
                            }
                            state.service = Some(Service {
                                child,
                                url,
                                instance,
                                log,
                            });
                            return Ok(());
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(format!(
        "网页服务启动超时；没有打开浏览器。日志：{}",
        log.display()
    ))
}
fn clipboard(hwnd: HWND, text: &str) -> bool {
    let utf16 = wide(text);
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            notify_failure(hwnd, "无法访问剪贴板。");
            return false;
        }
        let bytes = utf16.len() * 2;
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if mem.is_null() {
            CloseClipboard();
            notify_failure(hwnd, "无法分配剪贴板内存。");
            return false;
        }
        let ptr = GlobalLock(mem);
        if ptr.is_null() {
            GlobalFree(mem);
            CloseClipboard();
            notify_failure(hwnd, "无法锁定剪贴板内存。");
            return false;
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr() as *const u8, ptr as *mut u8, bytes);
        GlobalUnlock(mem);
        EmptyClipboard();
        if SetClipboardData(13, mem).is_null() {
            GlobalFree(mem);
            CloseClipboard();
            notify_failure(hwnd, "无法复制地址到剪贴板。");
            return false;
        }
        CloseClipboard();
    }
    true
}
fn update_fallback(hwnd: HWND) {
    if !FALLBACK_WINDOW.load(Ordering::Relaxed) {
        return;
    }
    let message = STATE.get()
        .and_then(|lock| lock.lock().ok().map(|state| state.status.clone()))
        .unwrap_or_else(|| "服务状态不可用".to_string());
    unsafe {
        SetWindowTextW(GetDlgItem(hwnd, 201), wide(&message).as_ptr());
    }
}
fn tray_status(hwnd: HWND, message: &str, failed: bool) {
    if FALLBACK_WINDOW.load(Ordering::Relaxed) { return; }
    let mut icon = NOTIFYICONDATAW::default();
    icon.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    icon.hWnd = hwnd;
    icon.uID = 1;
    icon.uFlags = NIF_INFO;
    icon.dwInfoFlags = if failed { NIIF_ERROR } else { NIIF_INFO };
    for (slot, ch) in icon.szInfoTitle.iter_mut().zip("轻解 · 网页版".encode_utf16()) { *slot = ch; }
    for (slot, ch) in icon.szInfo.iter_mut().take(255).zip(message.encode_utf16()) { *slot = ch; }
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &icon); }
}
fn set_status(hwnd: HWND, message: impl Into<String>) {
    if let Some(lock) = STATE.get() {
        if let Ok(mut state) = lock.lock() {
            state.status = message.into();
        }
    }
    update_fallback(hwnd);
}
fn notify_failure(hwnd: HWND, message: impl Into<String>) {
    let message = message.into();
    set_status(hwnd, &message);
    tray_status(hwnd, &message, true);
    error(&message);
}
fn open_current(hwnd: HWND, automatic: bool) {
    let url = STATE.get().and_then(|lock| {
        lock.lock().ok().and_then(|state| state.service.as_ref().map(|s| s.url.clone()))
    });
    let Some(url) = url else {
        if !automatic { notify_failure(hwnd, "网页服务未运行，请重启服务并查看日志。"); }
        return;
    };
    match open_browser_with(&url, automatic, suppress_automatic_browser(), health, open_with_shell) {
        Ok(true) => {
            set_status(hwnd, format!("已请求默认浏览器打开：{url}"));
            tray_status(hwnd, "已请求打开网页；双击托盘图标可再次打开。", false);
        }
        Ok(false) => {
            set_status(hwnd, format!("服务已就绪，自动打开已关闭；可手动打开：{url}"));
            tray_status(hwnd, "服务已就绪；双击托盘图标可打开网页。", false);
        }
        Err(message) => {
            // The service stays available for a manual retry; expose its safe URL
            // for copying when Windows has no registered browser.
            notify_failure(hwnd, format!("{message}\n可复制地址手动打开：{url}"));
        }
    }
}
fn fallback_controls(hwnd: HWND, instance: HINSTANCE) {
    unsafe {
        CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            wide("轻解 · 网页版").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            16,
            12,
            390,
            20,
            hwnd,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            wide("正在启动...").as_ptr(),
            WS_CHILD | WS_VISIBLE,
            16,
            37,
            510,
            58,
            hwnd,
            201usize as _,
            instance,
            std::ptr::null(),
        );
        for (id, text, x, y) in [
            (MENU_OPEN, "打开网页", 16, 108),
            (MENU_COPY, "复制地址", 120, 108),
            (MENU_RESTART, "重启服务", 224, 108),
            (MENU_LOG, "查看日志", 328, 108),
            (MENU_EXIT, "退出", 432, 108),
        ] {
            CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE,
                x,
                y,
                96,
                32,
                hwnd,
                id as _,
                instance,
                std::ptr::null(),
            );
        }
    }
}
fn show_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (id, label) in [
            (MENU_OPEN, "打开网页"),
            (MENU_COPY, "复制地址"),
            (MENU_RESTART, "重启服务"),
            (MENU_LOG, "查看日志"),
            (MENU_EXIT, "退出"),
        ] {
            AppendMenuW(menu, MF_STRING, id, wide(label).as_ptr());
        }
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }
}
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    match msg {
        TRAY_MESSAGE => {
            if l as u32 == WM_LBUTTONDBLCLK {
                open_current(hwnd, false);
            }
            if l as u32 == WM_RBUTTONUP {
                show_menu(hwnd);
            }
            0
        }
        REUSE_MESSAGE => {
            let missing = STATE
                .get()
                .and_then(|lock| lock.lock().ok().map(|state| state.service.is_none()))
                .unwrap_or(true);
            if missing {
                let result = STATE
                    .get()
                    .and_then(|lock| lock.lock().ok().map(|mut state| start_service(&mut state)));
                if let Some(Err(e)) = result {
                    notify_failure(hwnd, e);
                } else {
                    set_status(hwnd, "服务已就绪，可手动打开网页。");
                }
            }
            if FALLBACK_WINDOW.load(Ordering::Relaxed) {
                ShowWindow(hwnd, SW_SHOWNORMAL);
                SetForegroundWindow(hwnd);
            }
            open_current(hwnd, false);
            0
        }
        WM_COMMAND => {
            if let Some(lock) = STATE.get() {
                match w & 0xffff {
                    MENU_OPEN => open_current(hwnd, false),
                    MENU_COPY => {
                        let url = lock.lock().ok().and_then(|state| state.service.as_ref().map(|s| s.url.clone()));
                        if let Some(url) = url {
                            if clipboard(hwnd, &url) {
                                set_status(hwnd, format!("已复制网页地址：{url}"));
                                tray_status(hwnd, "网页地址已复制到剪贴板。", false);
                            }
                        } else {
                            notify_failure(hwnd, "网页服务未运行，暂无可复制地址。");
                        }
                    }
                    MENU_RESTART => {
                        let result = lock.lock().ok().map(|mut state| {
                            stop_service(&mut state);
                            start_service(&mut state)
                        });
                        if let Some(Err(e)) = result {
                            notify_failure(hwnd, e);
                        } else {
                            open_current(hwnd, false);
                        }
                    }
                    MENU_LOG => {
                        let log = lock.lock().ok().and_then(|state| state.service.as_ref().map(|s| s.log.clone()));
                        if let Some(log) = log {
                            match open_with_shell(&log.to_string_lossy()) {
                                Ok(()) => set_status(hwnd, format!("已请求打开日志：{}", log.display())),
                                Err(e) => notify_failure(hwnd, format!("{e}\n日志位置：{}", log.display())),
                            }
                        } else {
                            notify_failure(hwnd, "网页服务未运行，暂无可用实例日志。");
                        }
                    }
                    MENU_EXIT => {
                        DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            0
        }
        WM_TIMER => {
            if let Some(stop) = std::env::var_os("QUICKEXTRACT_TEST_STOP_FILE") {
                if Path::new(&stop).is_file() {
                    DestroyWindow(hwnd);
                    return 0;
                }
            }
            let mut exited = false;
            if let Some(lock) = STATE.get() {
                if let Ok(mut state) = lock.lock() {
                    if let Some(service) = &mut state.service {
                        if matches!(service.child.try_wait(), Ok(Some(_))) {
                            state.service = None;
                            exited = true;
                        }
                    }
                }
            }
            if exited {
                notify_failure(hwnd, "网页服务意外退出；请重新启动。请检查实例日志。");
            }
            0
        }
        WM_DESTROY => {
            if let Some(lock) = STATE.get() {
                if let Ok(mut state) = lock.lock() {
                    stop_service(&mut state);
                }
            }
            let mut icon = NOTIFYICONDATAW::default();
            icon.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            icon.hWnd = hwnd;
            icon.uID = 1;
            Shell_NotifyIconW(NIM_DELETE, &icon);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_open_modes_validate_health_and_report_shell_failure() {
        let url = "http://127.0.0.1:18787";
        let mut attempts = 0;
        assert_eq!(open_browser_with(url, true, true, |_| panic!("auto should skip"), |_| panic!("auto should skip")), Ok(false));
        assert_eq!(open_browser_with(url, true, false, |_| true, |_| { attempts += 1; Ok(()) }), Ok(true));
        assert_eq!(open_browser_with(url, false, true, |_| true, |_| { attempts += 1; Ok(()) }), Ok(true));
        assert_eq!(attempts, 2);
        for invalid in ["https://127.0.0.1:18787", "http://localhost:18787", "http://127.0.0.1:0", "http://127.0.0.1:65536", "http://127.0.0.1:18787/path", "http://127.0.0.1:18787@evil"] {
            assert!(open_browser_with(invalid, false, false, |_| panic!("invalid url"), |_| panic!("invalid url")).is_err());
        }
        let unavailable = open_browser_with(url, false, false, |_| false, |_| panic!("not ready"));
        assert!(unavailable.unwrap_err().contains("未就绪"));
        let shell_failure = open_browser_with(url, false, false, |_| true, |_| Err("Windows 错误 1155".into()));
        assert!(shell_failure.unwrap_err().contains("1155"));
        assert!(!browser_switch_suppresses(Some("0")));
        assert!(browser_switch_suppresses(Some("1")));
        assert!(!browser_switch_suppresses(None));
    }

    #[test]
    fn portable_d_drive_root_and_legacy_layouts() {
        assert_eq!(
            install_root_for_api(Path::new(r"D:\QuickExtract\runtime\web")),
            PathBuf::from(r"D:\QuickExtract")
        );
        assert_eq!(
            install_root_for_api(Path::new(r"D:\QuickExtract\release\Web")),
            PathBuf::from(r"D:\QuickExtract")
        );
        assert_eq!(
            install_root_for_api(Path::new(r"D:\QuickExtract")),
            PathBuf::from(r"D:\QuickExtract")
        );
    }
}

fn main() {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            error(&format!("无法定位程序：{e}"));
            return;
        }
    };
    let directory = exe.parent().unwrap_or(Path::new(".")).to_path_buf();
    let identity = hash_directory(
        &api_path(&directory)
            .map(|(runtime, _)| runtime)
            .unwrap_or_else(|| directory.clone()),
    );
    let title = wide(&format!("QuickExtract-Web-{identity:016x}"));
    let mutex_name = wide(&format!("Local\\QuickExtract-Web-{identity:016x}"));
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr());
        if handle.is_null() {
            error("无法建立单实例锁。");
            return;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let mut delivered = false;
            for _ in 0..40 {
                let existing = FindWindowW(title.as_ptr(), std::ptr::null());
                if !existing.is_null() && PostMessageW(existing, REUSE_MESSAGE, 0, 0) != 0 {
                    delivered = true;
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            if !delivered {
                error("已有网页启动器运行，但无法访问其控制窗口。");
            }
            CloseHandle(handle);
            return;
        }
        let instance = GetModuleHandleW(std::ptr::null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: LoadIconW(std::ptr::null_mut(), IDI_APPLICATION),
            lpszClassName: title.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&class) == 0 {
            CloseHandle(handle);
            error("无法创建托盘窗口类。");
            return;
        }
        let hwnd = CreateWindowExW(
            0,
            title.as_ptr(),
            wide("轻解 · 网页版").as_ptr(),
            WS_OVERLAPPEDWINDOW,
            120,
            120,
            554,
            190,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            CloseHandle(handle);
            error("无法创建托盘窗口。");
            return;
        }
        STATE
            .set(Mutex::new(State {
                directory,
                service: None,
                status: "正在启动网页服务…".to_string(),
            }))
            .ok();
        let mut icon = NOTIFYICONDATAW::default();
        icon.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        icon.hWnd = hwnd;
        icon.uID = 1;
        icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        icon.uCallbackMessage = TRAY_MESSAGE;
        icon.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        for (i, ch) in "轻解 · 网页版".encode_utf16().enumerate() {
            icon.szTip[i] = ch;
        }
        if Shell_NotifyIconW(NIM_ADD, &icon) == 0 {
            FALLBACK_WINDOW.store(true, Ordering::Relaxed);
            fallback_controls(hwnd, instance);
            ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        SetTimer(hwnd, TIMER_ID, 1000, None);
        let launched = STATE
            .get()
            .and_then(|lock| lock.lock().ok().map(|mut state| start_service(&mut state)));
        match launched {
            Some(Ok(())) => {
                open_current(hwnd, true);
            }
            Some(Err(e)) => {
                notify_failure(hwnd, e);
                DestroyWindow(hwnd);
            }
            None => {
                DestroyWindow(hwnd);
            }
        }
        let mut msg = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        CloseHandle(handle);
    }
}
