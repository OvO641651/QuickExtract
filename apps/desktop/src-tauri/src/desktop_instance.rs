//! Per-user Windows desktop singleton. Keep the mutex handle alive for the process lifetime.
use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};

type Handle = *mut c_void;
#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> Handle;
    fn CreateEventW(attributes: *const c_void, manual_reset: i32, initial_state: i32, name: *const u16) -> Handle;
    fn SetEvent(event: Handle) -> i32;
    fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
}
const ALREADY_EXISTS: u32 = 183;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 258;
const APP_MUTEX: &str = "Local\\QuickExtractDesktop_7FDE48AD_OneInstance";
const APP_WAKE: &str = "Local\\QuickExtractDesktop_7FDE48AD_ShowWindow";

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value).encode_wide().chain(std::iter::once(0)).collect()
}

struct KernelHandle(Handle);
unsafe impl Send for KernelHandle {}
impl Drop for KernelHandle {
    fn drop(&mut self) { if !self.0.is_null() { unsafe { CloseHandle(self.0); } } }
}

pub struct Instance {
    _mutex: KernelHandle,
    event: KernelHandle,
}

pub fn acquire() -> Result<Option<Instance>, String> {
    let mutex = unsafe { CreateMutexW(ptr::null(), 0, wide(APP_MUTEX).as_ptr()) };
    if mutex.is_null() { return Err(format!("无法建立桌面单实例互斥体：{}", std::io::Error::last_os_error())); }
    let already_exists = unsafe { GetLastError() } == ALREADY_EXISTS;
    let mutex = KernelHandle(mutex);
    let event = unsafe { CreateEventW(ptr::null(), 0, 0, wide(APP_WAKE).as_ptr()) };
    if event.is_null() { return Err(format!("无法建立桌面唤醒事件：{}", std::io::Error::last_os_error())); }
    let event = KernelHandle(event);
    if already_exists {
        if unsafe { SetEvent(event.0) } == 0 {
            return Err(format!("无法唤醒已运行的桌面版：{}", std::io::Error::last_os_error()));
        }
        return Ok(None);
    }
    Ok(Some(Instance { _mutex: mutex, event }))
}

unsafe impl Send for Instance {}

impl Instance {
    pub fn listen(self, app: tauri::AppHandle) {
        std::thread::spawn(move || {
            let instance = self;
            loop {
                let signaled = unsafe { WaitForSingleObject(instance.event.0, 500) };
                match signaled {
                    WAIT_OBJECT_0 => {
                        use tauri::Manager;
                        let main_app = app.clone();
                        let _ = app.run_on_main_thread(move || {
                            if let Some(window) = main_app.get_webview_window("main") {
                                let _ = window.show();
                                let _ = window.unminimize();
                                let _ = window.set_focus();
                            }
                        });
                    }
                    WAIT_TIMEOUT => {},
                    _ => break,
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_names_are_distinct_and_zero_terminated() {
        assert_ne!(APP_MUTEX, APP_WAKE);
        assert_eq!(wide(APP_MUTEX).last(), Some(&0));
        assert_eq!(wide(APP_WAKE).last(), Some(&0));
    }
}
