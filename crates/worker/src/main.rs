use quickextract_core::{extract, probe_output_diagnostic, Issue, ProbeStep, Report, Request};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
#[derive(Deserialize)]
#[serde(untagged)]
enum Envelope {
    Compress {
        op: CompressOp,
        id: String,
        compress: serde_json::Value,
        output: PathBuf,
    },
    Probe {
        op: ProbeOp,
        id: String,
        output: PathBuf,
    },
    Extract {
        id: String,
        #[serde(flatten)]
        request: Request,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProbeOp {
    ProbeOutput,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CompressOp {
    Compress,
}
#[derive(Serialize)]
struct Response {
    id: String,
    ok: bool,
    #[serde(flatten)]
    report: Option<quickextract_core::Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(flatten)]
    compress_result: Option<CompressResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    available_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<Vec<ProbeStep>>,
}
#[derive(Serialize)]
struct CompressResult {
    outcome: &'static str,
    outputs: Vec<String>,
    files_written: usize,
    result_root: &'static str,
    failures: u64,
    message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<&'static str>,
}
fn compression_error_code(error: &anyhow::Error) -> &'static str {
    for cause in error.chain() {
        let message = cause.to_string();
        for code in ["OUTPUT_CONFLICT", "RESOURCE_LIMIT", "ARCHIVE_CORRUPTED"] {
            if message.starts_with(code) { return code; }
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            return match io.kind() {
                std::io::ErrorKind::PermissionDenied => "ACCESS_DENIED",
                std::io::ErrorKind::AlreadyExists => "OUTPUT_CONFLICT",
                _ => "COMPRESSION_FAILED",
            };
        }
    }
    "COMPRESSION_FAILED"
}
fn compression_response(id: String, config: &serde_json::Value, output: &std::path::Path) -> Response {
    match quickextract_core::compress::run(config, output) {
        Ok(files) => {
            let root = std::fs::canonicalize(output).ok();
            let outputs: Vec<_> = files.iter().filter_map(|path| {
                let canonical = std::fs::canonicalize(path).ok()?;
                let relative = canonical.strip_prefix(root.as_ref()?).ok()?;
                let metadata = std::fs::symlink_metadata(path).ok()?;
                if !metadata.is_file() || metadata.file_type().is_symlink() { return None; }
                let rel = relative.to_string_lossy().replace('\\', "/");
                if rel.is_empty() || rel.contains(':') || rel.chars().any(char::is_control)
                    || rel.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
                    None
                } else { Some(rel) }
            }).collect();
            // Never disclose absolute output paths even when the compression engine returns one.
            let valid = outputs.len() == files.len();
            Response {
                id, ok: valid, report: None,
                compress_result: Some(CompressResult {
                    outcome: if valid {"completed"} else {"failed"},
                    files_written: if valid {outputs.len()} else {0},
                    outputs: if valid {outputs} else {Vec::new()},
                    result_root: ".", failures: if valid {0} else {1},
                    message: if valid {"压缩完成"} else {"压缩输出无效"},
                    error_code: if valid {None} else {Some("INVALID_OUTPUT")},
                }),
                error: if valid {None} else {Some("压缩输出无效".into())},
                available_bytes: None, steps: None,
            }
        }
        Err(error) => Response {
            id, ok: false, report: None,
            compress_result: Some(CompressResult {
                outcome: "failed", outputs: Vec::new(), files_written: 0,
                result_root: ".", failures: 1, message: "压缩失败，请检查文件和选项",
                error_code: Some(compression_error_code(&error)),
            }),
            error: Some("压缩失败，请检查文件和选项".into()),
            available_bytes: None, steps: None,
        },
    }
}

#[cfg(windows)]
fn token_step() -> ProbeStep {
    use std::{ffi::c_void, mem::size_of, ptr};
    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn IsTokenRestricted(token: *mut c_void) -> i32;
        fn GetTokenInformation(
            token: *mut c_void,
            class: u32,
            data: *mut c_void,
            len: u32,
            returned: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    let detail = (|| -> Result<String, String> {
        let mut token = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), 0x0008, &mut token) } == 0 {
            return Err(format!(
                "读取令牌失败，系统码 {:?}",
                io::Error::last_os_error().raw_os_error()
            ));
        }
        struct Token(*mut c_void);
        impl Drop for Token {
            fn drop(&mut self) {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
        let token = Token(token);
        let restricted = unsafe { IsTokenRestricted(token.0) != 0 };
        let mut app = 0u32;
        let mut returned = 0u32;
        let app_status = unsafe {
            GetTokenInformation(
                token.0,
                29,
                (&mut app as *mut u32).cast(),
                size_of::<u32>() as u32,
                &mut returned,
            )
        };
        let app = if app_status == 0 {
            format!(
                "未知(系统码 {:?})",
                io::Error::last_os_error().raw_os_error()
            )
        } else {
            (app != 0).to_string()
        };
        // TokenIntegrityLevel (25) returns TOKEN_MANDATORY_LABEL, containing
        // a pointer-sized SID followed by attributes. Obtain RID from the SID.
        let mut buffer = vec![0usize; 64];
        let integrity = if unsafe {
            GetTokenInformation(
                token.0,
                25,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * size_of::<usize>()) as u32,
                &mut returned,
            )
        } == 0
        {
            format!(
                "未知(系统码 {:?})",
                io::Error::last_os_error().raw_os_error()
            )
        } else {
            let sid = buffer[0] as *const u8;
            let buffer_start = buffer.as_ptr() as usize;
            let buffer_end =
                buffer_start + (returned as usize).min(buffer.len() * size_of::<usize>());
            let sid_address = sid as usize;
            if sid.is_null()
                || sid_address < buffer_start
                || sid_address.saturating_add(8) > buffer_end
            {
                "未知".into()
            } else {
                let count = unsafe { *sid.add(1) } as usize;
                let sid_end = sid_address.saturating_add(8 + count * 4);
                if count == 0 || count > 15 || sid_end > buffer_end {
                    "未知".into()
                } else {
                    let offset = 8 + (count - 1) * 4;
                    let rid = unsafe {
                        u32::from_le_bytes([
                            *sid.add(offset),
                            *sid.add(offset + 1),
                            *sid.add(offset + 2),
                            *sid.add(offset + 3),
                        ])
                    };
                    match rid {
                        0..=0x0fff => "低于低完整性".into(),
                        0x1000..=0x1fff => "低完整性".into(),
                        0x2000..=0x2fff => "中完整性".into(),
                        0x3000..=0x3fff => "高完整性".into(),
                        _ => "系统完整性或更高".into(),
                    }
                }
            }
        };
        Ok(format!(
            "受限令牌={restricted}；AppContainer={app}；完整性={integrity}"
        ))
    })();
    ProbeStep {
        name: "process_token".into(),
        // This is an observation, not a requirement for probe success.
        ok: detail.as_ref().ok().map(|_| true),
        detail: detail.unwrap_or_else(|error| format!("未知：{error}")),
    }
}

#[cfg(not(windows))]
fn token_step() -> ProbeStep {
    ProbeStep {
        name: "process_token".into(),
        ok: None,
        detail: "仅 Windows 提供令牌诊断".into(),
    }
}
fn fallback_report(request: &Request) -> Report {
    let source = request
        .input
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Report {
        outcome: "failed".into(),
        message: "解压失败，请检查文件和选项".into(),
        failures: 1,
        source_count: 1,
        error_code: Some("UNKNOWN_ERROR".into()),
        issues: vec![Issue {
            source,
            code: "UNKNOWN_ERROR".into(),
            message: "解压失败，请检查文件和选项".into(),
            stage: "prepare".into(),
        }],
        ..Default::default()
    }
}

fn normalize_worker_report(mut report: Report) -> Report {
    let low_integrity = token_step().detail.contains("完整性=低完整性");
    if low_integrity
        && report.outcome == "failed"
        && report
            .issues
            .iter()
            .any(|issue| issue.stage == "probe" && issue.code == "ACCESS_DENIED")
    {
        let warning = "进程处于低完整性级别，无法写入该目录。请退出当前程序，在正常权限的 PowerShell 中将便携包独立安装到用户 LocalAppData\\QuickExtract\\App（不要直接搬移低完整性 EXE 或修改系统权限），再从新目录启动并选择可写输出目录";
        report.error_code = Some("LOW_INTEGRITY".into());
        report.message = warning.into();
        for issue in &mut report.issues {
            if issue.stage == "probe" && issue.code == "ACCESS_DENIED" {
                issue.code = "LOW_INTEGRITY".into();
                issue.message = warning.into();
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compression_response_lists_created_files_under_canonical_root() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.txt");
        std::fs::write(&source, b"sample").unwrap();
        let output = dir.path().join("out");
        std::fs::create_dir(&output).unwrap();
        let config = serde_json::json!({"sources":[{"id":"src","path":source}],"projects":[{"name":"a","layers":[{"name":"result.zip","format":"zip","compression":"store","entries":[{"sourceId":"src","target":"sample.txt"}]}]}]});
        let response = compression_response("test".into(), &config, &output);
        assert!(response.ok, "{}", response.error.as_deref().unwrap_or(""));
        let result = serde_json::to_value(&response).unwrap();
        assert_eq!(result["outputs"], serde_json::json!(["result.zip"]));
        assert_eq!(result["files_written"], 1);
        assert!(!result.to_string().contains(&dir.path().to_string_lossy().to_string()));
    }
    #[test]
    fn compression_protocol_is_distinct_from_extract_and_probe() {
        let value = r#"{"op":"compress","id":"c","compress":{"sources":[],"projects":[]},"output":"C:/out"}"#;
        assert!(matches!(serde_json::from_str::<Envelope>(value), Ok(Envelope::Compress { id, .. }) if id == "c"));
        assert!(serde_json::from_str::<Envelope>(r#"{"op":"unknown","id":"c","compress":{},"output":"C:/out"}"#).is_err());
    }
    #[test]
    fn volume_options_survive_flattened_extract_envelope() {
        let json = serde_json::json!({
            "id":"volume-test", "input":"upload", "output":"result",
            "volume_enabled":false, "volume_cross_dirs":false, "output_mode":"leaf_directory"
        });
        let Envelope::Extract { request, .. } = serde_json::from_value(json).unwrap() else {
            panic!("expected extract envelope");
        };
        assert!(!request.volume_enabled && !request.volume_cross_dirs);
        assert_eq!(request.output_mode.as_deref(), Some("leaf_directory"));
        let json = serde_json::json!({"id":"volume-default", "input":"upload", "output":"result"});
        let Envelope::Extract { request, .. } = serde_json::from_value(json).unwrap() else {
            panic!("expected extract envelope");
        };
        assert!(request.volume_enabled && request.volume_cross_dirs);
    }
    #[test]
    fn managed_cache_worker_lock_and_unmanaged_temp_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".quickextract-cache");
        let managed = root.join("task-123");
        std::fs::create_dir_all(&managed).unwrap();
        let mut request: Request = serde_json::from_value(serde_json::json!({
            "input":"placeholder.zip", "output":"result", "temp_dir":managed
        })).unwrap();
        let held = task_lock(&request).unwrap();
        assert!(held.is_some());
        assert!(managed.join("worker.lock").is_file());
        #[cfg(windows)]
        assert!(task_lock(&request).is_err());
        drop(held);
        request.temp_dir = Some(dir.path().join("nonexistent-unmanaged"));
        assert!(task_lock(&request).unwrap().is_none());
    }
    #[test]
    fn fallback_error_is_structured_and_never_echoes_paths_or_secrets() {
        let request: Request = serde_json::from_value(serde_json::json!({
            "input":"C:/private/archive.zip","output":"C:/private/out","password":"dont-print-me"
        }))
        .unwrap();
        let report = fallback_report(&request);
        let text = serde_json::to_string(&report).unwrap();
        assert_eq!(report.outcome, "failed");
        assert_eq!(report.error_code.as_deref(), Some("UNKNOWN_ERROR"));
        assert!(!text.contains("dont-print-me"));
        assert!(!text.contains("C:/private"));
    }
}

/// Hold a Windows-exclusive lock for the entire extraction request so startup
/// cache collection cannot remove a live task's temporary files.
fn task_lock(request: &Request) -> io::Result<Option<std::fs::File>> {
    let Some(temp) = request.temp_dir.as_ref() else { return Ok(None); };
    let task = temp.file_name().and_then(|name| name.to_str()).unwrap_or("");
    let parent = temp.parent().and_then(|p| p.file_name()).and_then(|name| name.to_str()).unwrap_or("");
    if parent != ".quickextract-cache" || !(task.starts_with("task-") || task.starts_with("qe-")) {
        return Ok(None); // Non-managed temp directories retain their previous behavior.
    }
    let directory = std::fs::canonicalize(temp)?;
    if directory.file_name() != temp.file_name() || directory.parent().and_then(|p| p.file_name()) != temp.parent().and_then(|p| p.file_name()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "managed cache path changed"));
    }
    let path = directory.join("worker.lock");
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "managed worker lock is not regular"));
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "managed worker lock is reparse point"));
            }
        }
    }
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).write(true).create(true).share_mode(0).open(path)?
    };
    #[cfg(not(windows))]
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).open(path)?;
    Ok(Some(file))
}

fn main() {
    let stdin = io::stdin();
    let mut out = io::BufWriter::new(io::stdout());
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(x) => x,
            Err(_e) => {
                let _ = writeln!(
                    out,
                    "{{\"id\":\"\",\"ok\":false,\"error\":\"输入读取失败\"}}"
                );
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Envelope>(&line) {
            Ok(Envelope::Compress { op: CompressOp::Compress, id, compress, output }) => {
                compression_response(id, &compress, &output)
            }
            Ok(Envelope::Probe {
                op: ProbeOp::ProbeOutput,
                id,
                output,
            }) => {
                let mut diagnostic = probe_output_diagnostic(&output);
                let token = token_step();
                if !diagnostic.ok && token.detail.contains("完整性=低完整性") {
                    let warning = "程序处于低完整性级别，Windows 可能阻止写入。请退出当前程序，在正常权限的 PowerShell 中将便携包独立安装到用户 LocalAppData\\QuickExtract\\App（不要搬移低完整性 EXE 或修改系统权限），从新目录启动后重新检测输出目录";
                    diagnostic.error = Some(format!(
                        "{}；{warning}",
                        diagnostic.error.unwrap_or_default()
                    ));
                    if let Some(step) = diagnostic
                        .steps
                        .iter_mut()
                        .find(|step| step.ok == Some(false))
                    {
                        step.detail.push_str(&format!("；{warning}"));
                    }
                }
                diagnostic.steps.push(token);
                Response {
                    id,
                    ok: diagnostic.ok,
                    report: None,
                    compress_result: None,
                    error: diagnostic.error,
                    available_bytes: diagnostic.available_bytes,
                    steps: Some(diagnostic.steps),
                }
            }
            Ok(Envelope::Extract { id, request }) => match task_lock(&request).map_err(|_| ()) {
                Ok(_lock) => match extract(&request) {
                Ok(report) => {
                    let report = normalize_worker_report(report);
                    Response {
                        id,
                        ok: report.outcome != "failed",
                        error: if report.outcome == "failed" {
                            Some(report.message.clone())
                        } else {
                            None
                        },
                        report: Some(report),
                        compress_result: None,
                        available_bytes: None,
                        steps: None,
                    }
                }
                Err(_err) => {
                    let report = fallback_report(&request);
                    Response {
                        id,
                        ok: false,
                        error: Some(report.message.clone()),
                        report: Some(report),
                        compress_result: None,
                        available_bytes: None,
                        steps: None,
                    }
                }
                },
                Err(_) => {
                    let mut report = fallback_report(&request);
                    report.error_code = Some("ACCESS_DENIED".into());
                    report.message = "临时缓存任务目录无效或已被占用".into();
                    Response { id, ok: false, error: Some(report.message.clone()), report: Some(report),
                        compress_result: None, available_bytes: None, steps: None }
                }
            },
            Err(_err) => Response {
                id: String::new(),
                ok: false,
                report: None,
                compress_result: None,
                error: Some("请求无效".into()),
                available_bytes: None,
                steps: None,
            },
        };
        serde_json::to_writer(&mut out, &response).ok();
        writeln!(out).ok();
        out.flush().ok();
    }
}
