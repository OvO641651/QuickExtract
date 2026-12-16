#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const CREATE_NEW_CONSOLE: u32 = 0x00000010;

fn show_error(message: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |text: &str| {
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let message = wide(message);
    let title = wide("快速解压");
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_ICONERROR | MB_OK,
        );
    }
}

fn find_script(directory: &Path) -> Option<PathBuf> {
    let candidates = [
        directory.join("Start-Web-Release.bat"),
        directory.join("scripts").join("Start-Web-Release.bat"),
    ];
    candidates.into_iter().find(|path| path.is_file())
}

fn main() {
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            show_error(&format!("无法定位启动程序：{error}"));
            return;
        }
    };
    let directory = match executable.parent() {
        Some(path) => path,
        None => {
            show_error("无法定位程序目录。");
            return;
        }
    };
    let script = match find_script(directory) {
        Some(path) => path,
        None => {
            show_error("找不到 Start-Web-Release.bat，请完整解压发布目录或重新运行 scripts\\Build-Release.ps1。");
            return;
        }
    };
    let result = Command::new("cmd.exe")
        .args(["/C"])
        .arg(&script)
        .current_dir(directory)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn();
    if let Err(error) = result {
        show_error(&format!("无法启动网页服务：{error}"));
    }
}
