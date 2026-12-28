//! Per-task Windows Job Object ownership. A job is created and the worker is
//! assigned before any request is processed, so termination also reaches 7z
//! and other descendants without affecting unrelated processes.

use std::{io, process::Child};

#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::SECURITY_ATTRIBUTES,
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JobObjectExtendedLimitInformation,
    },
};

#[cfg(windows)]
pub struct WorkerJob { handle: isize }

#[cfg(windows)]
unsafe impl Send for WorkerJob {}
#[cfg(windows)]
unsafe impl Sync for WorkerJob {}

#[cfg(not(windows))]
pub struct WorkerJob;

impl WorkerJob {
    pub fn for_process(child: &Child) -> io::Result<Self> {
        #[cfg(windows)]
        {
            let handle = unsafe { CreateJobObjectW(std::ptr::null::<SECURITY_ATTRIBUTES>(), std::ptr::null()) };
            if handle.is_null() { return Err(io::Error::last_os_error()); }
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            } != 0;
            if !configured {
                unsafe { CloseHandle(handle); }
                return Err(io::Error::last_os_error());
            }
            let assigned = unsafe { AssignProcessToJobObject(handle, child_handle(child)) } != 0;
            if !assigned {
                let error = io::Error::last_os_error();
                unsafe { CloseHandle(handle); }
                return Err(error);
            }
            Ok(Self { handle: handle as isize })
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            Ok(Self)
        }
    }

    pub fn terminate(&self) -> io::Result<()> {
        #[cfg(windows)]
        {
            if unsafe { TerminateJobObject(self.handle as HANDLE, 1) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for WorkerJob {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle as HANDLE); }
    }
}

#[cfg(windows)]
fn child_handle(child: &Child) -> HANDLE {
    use std::os::windows::io::AsRawHandle;
    child.as_raw_handle() as HANDLE
}

#[cfg(test)]
mod tests {
    use super::WorkerJob;
    use std::{io::Read, process::{Command, Stdio}, sync::mpsc, thread, time::{Duration, Instant}};

    #[test]
    fn descendant_tree_terminates_with_job() {
        if !cfg!(windows) { return; }
        let mut child = Command::new("cmd.exe")
            .args(["/C", "start", "/B", "ping", "127.0.0.1", "-n", "30", ">NUL", "&", "ping", "127.0.0.1", "-n", "30", ">NUL"])
            .stdout(Stdio::piped()).spawn().expect("spawn dummy worker");
        let stdout = child.stdout.take().expect("dummy stdout pipe");
        let (eof_tx, eof_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.take(1024 * 1024).read_to_end(&mut bytes);
            let _ = eof_tx.send(());
        });
        let job = WorkerJob::for_process(&child).expect("create/assign job");
        job.terminate().expect("terminate process tree");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = false;
        while Instant::now() < deadline {
            if child.try_wait().expect("poll worker").is_some() {
                exited = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if !exited {
            let _ = child.kill();
            panic!("dummy worker did not exit within bounded cancellation window");
        }
        eof_rx.recv_timeout(Duration::from_secs(5)).expect("descendants released stdout pipe");
    }
}
