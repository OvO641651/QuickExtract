//! Cache placement and disk-space preflight. The estimate is advisory, never a hard minimum.
use serde_json::{json, Value};
use std::{fs, io, os::windows::ffi::OsStrExt, os::windows::fs::MetadataExt, path::{Component, Path, PathBuf}};

const GIB: u64 = 1024 * 1024 * 1024;
const REPARSE_POINT: u32 = 0x400;

#[link(name = "kernel32")]
extern "system" {
    fn GetDiskFreeSpaceExW(path: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    fn GetVolumePathNameW(path: *const u16, volume: *mut u16, capacity: u32) -> i32;
    fn GetWindowsDirectoryW(buffer: *mut u16, capacity: u32) -> u32;
}

fn wide(path: &Path) -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() }
fn volume(path: &Path) -> Result<String, String> {
    let mut buffer = [0u16; 32768];
    let p = wide(path);
    let success = unsafe { GetVolumePathNameW(p.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if success == 0 { return Err(format!("无法确定磁盘卷：{}", io::Error::last_os_error())); }
    let len = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    Ok(String::from_utf16_lossy(&buffer[..len]).to_lowercase())
}
fn available(path: &Path) -> Result<u64, String> {
    let mut bytes = 0u64;
    let p = wide(path);
    let success = unsafe { GetDiskFreeSpaceExW(p.as_ptr(), &mut bytes, std::ptr::null_mut(), std::ptr::null_mut()) };
    if success == 0 { return Err(format!("无法读取磁盘可用空间：{}", io::Error::last_os_error())); }
    Ok(bytes)
}
fn system_volume() -> Result<String, String> {
    let mut buffer = [0u16; 32768];
    let len = unsafe { GetWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() { return Err("无法定位系统分区".into()); }
    volume(Path::new(&String::from_utf16_lossy(&buffer[..len])))
}

/// Reject links in *existing* path components before creating any directory or probe file.
fn inspect(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir)) {
        return Err("缓存目录必须是无相对段的绝对路径".into());
    }
    for part in path.ancestors().filter(|part| !part.as_os_str().is_empty()) {
        match fs::symlink_metadata(part) {
            Ok(info) if !info.is_dir() || info.file_attributes() & REPARSE_POINT != 0 => {
                return Err("缓存路径包含链接、重解析点或非目录".into());
            }
            Ok(_) => {},
            Err(error) if error.kind() == io::ErrorKind::NotFound => {},
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}
fn existing_ancestor(path: &Path) -> Result<PathBuf, String> {
    inspect(path)?;
    let ancestor = path.ancestors().find(|part| part.is_dir()).ok_or("找不到缓存目录的现有父目录")?;
    Ok(ancestor.to_path_buf())
}
fn probe(path: &Path) -> Result<PathBuf, String> {
    let ancestor = existing_ancestor(path)?;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|error| error.to_string())?;
    let name: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let file = ancestor.join(format!(".qe-write-probe-{name}"));
    // Only remove a probe we actually created; never remove another process's file.
    let handle = fs::OpenOptions::new().write(true).create_new(true).open(&file)
        .map_err(|error| format!("缓存目录不可写：{error}"))?;
    let result = handle.sync_all();
    drop(handle);
    let cleanup = fs::remove_file(&file);
    result.map_err(|error| format!("缓存写入探针失败：{error}"))?;
    cleanup.map_err(|error| format!("无法清理写入探针：{error}"))?;
    Ok(ancestor)
}
fn reserve(config: &Value, system: bool) -> u64 {
    let (name, default) = if system { ("reserve_system_gib", 3) } else { ("reserve_other_gib", 2) };
    let gib = config[name].as_f64().filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(default as f64).min(1024.0);
    (gib * GIB as f64) as u64
}
fn input_dir(config: &Value) -> Result<&Path, String> {
    config["input_dir"].as_str().filter(|p| !p.trim().is_empty())
        .map(Path::new).filter(|p| p.is_absolute()).ok_or_else(|| "请选择有效的绝对输入目录".into())
}
fn output_dir(config: &Value) -> Result<&Path, String> {
    config["output_dir"].as_str().filter(|p| !p.trim().is_empty())
        .map(Path::new).filter(|p| p.is_absolute()).ok_or_else(|| "请选择有效的绝对输出目录".into())
}
fn candidate(mode: &str, config: &Value, app_cache: &Path) -> Result<PathBuf, String> {
    match mode {
        "output" => Ok(output_dir(config)?.to_path_buf()),
        "input" => Ok(input_dir(config)?.to_path_buf()),
        "app" => Ok(app_cache.to_path_buf()),
        "system" => Ok(std::env::temp_dir().join("QuickExtract-cache")),
        "custom" => {
            let path = config["temp_dir"].as_str().map(str::trim).filter(|p| !p.is_empty()).ok_or("请选择有效的绝对临时目录")?;
            let path = PathBuf::from(path);
            inspect(&path)?;
            Ok(path)
        },
        _ => Err("无效的临时目录模式".into())
    }
}
fn rough_archive_bytes(input: &Path) -> Option<u64> {
    let entries = fs::read_dir(input).ok()?;
    let mut largest = None;
    for entry in entries.take(2048).flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else { continue };
        if meta.is_file() && meta.file_attributes() & REPARSE_POINT == 0 {
            let extension = entry.path().extension().and_then(|ext| ext.to_str())
                .unwrap_or("").to_ascii_lowercase();
            if ["zip", "7z", "rar", "tar", "gz", "bz2", "xz", "zst", "001"].contains(&extension.as_str()) {
                largest = Some(largest.unwrap_or(0u64).max(meta.len()));
            }
        }
    }
    largest
}
fn evaluate(config: &Value, app_cache: &Path, mode: &str) -> Result<Value, String> {
    let path = candidate(mode, config, app_cache)?;
    let output = output_dir(config)?;
    inspect(output)?;
    inspect(&path)?;
    let output_existing = probe(output)?;
    let cache_existing = if path == output { output_existing.clone() } else { probe(&path)? };
    let cache_volume = volume(&cache_existing)?;
    let output_volume = volume(&output_existing)?;
    let system = system_volume()?;
    let same = cache_volume == output_volume;
    let cache_reserve = reserve(config, cache_volume == system);
    let output_reserve = reserve(config, output_volume == system);
    let cache_free = available(&cache_existing)?;
    let output_free = if same { cache_free } else { available(&output_existing)? };
    let estimate = rough_archive_bytes(input_dir(config)?);
    let ok = cache_free >= cache_reserve && output_free >= output_reserve;
    // Expansion may exceed source size: give an advisory estimate but never block solely on it.
    let risky = estimate.is_some_and(|bytes| cache_free.saturating_sub(cache_reserve) < bytes
        || output_free.saturating_sub(output_reserve) < bytes);
    let warning = if !ok { Some("磁盘可用空间低于安全预留；请选择空间充足的目录或腾出空间") }
        else if risky { Some("候选归档可能需要更多磁盘空间；此估值仅供参考，运行中会继续监测") }
        else { None };
    Ok(json!({"path":path,"available_bytes":cache_free,"output_available_bytes":output_free,
        "required_bytes":estimate,"estimate_note":"最大候选归档文件大小的粗估，非解压所需空间的硬下限",
        "reserve_bytes":cache_reserve,"output_reserve_bytes":output_reserve,
        "same_volume":same,"warning":warning,"ok":ok,"mode":mode}))
}

pub fn plan(config: &Value, app_cache: &Path) -> Result<Value, String> {
    let mode = config["temp_mode"].as_str().unwrap_or("auto");
    if mode != "auto" { return evaluate(config, app_cache, mode); }
    let mut errors = Vec::new();
    let mut advisory_fallback = None;
    for mode in ["output", "input", "app"] {
        match evaluate(config, app_cache, mode) {
            Ok(result) if result["ok"] == true && result["warning"].is_null() => return Ok(result),
            Ok(result) if result["ok"] == true => {
                if advisory_fallback.is_none() { advisory_fallback = Some(result); }
            },
            Ok(result) => errors.push(format!("{mode}: {}", result["warning"].as_str().unwrap_or("空间不足"))),
            Err(error) => errors.push(format!("{mode}: {error}")),
        }
    }
    advisory_fallback.ok_or_else(|| format!("没有可用的缓存目录：{}", errors.join("；")))
}

pub fn free_space(path: &Path) -> Result<u64, String> { available(path) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn custom_invalid_does_not_fall_back() {
        let config = json!({"input_dir":r"C:\input","output_dir":r"C:\out","temp_mode":"custom","temp_dir":"relative"});
        assert!(plan(&config, Path::new(r"C:\cache")).is_err());
    }
    #[test] fn six_modes_and_in_place_input() {
        let config = json!({"input_dir":r"C:\same","output_dir":r"C:\same"});
        for mode in ["output", "input", "app", "system", "custom"] {
            let mut value = config.clone();
            value["temp_dir"] = json!(r"D:\scratch");
            assert!(candidate(mode, &value, Path::new(r"C:\local")).is_ok());
        }
        assert_eq!(candidate("input", &config, Path::new(r"C:\local")).unwrap(),
                   PathBuf::from(r"C:\same"));
        assert_eq!(candidate("output", &config, Path::new(r"C:\local")).unwrap(),
                   PathBuf::from(r"C:\same"));
        assert!(candidate("unknown", &config, Path::new(r"C:\local")).is_err());
    }
    #[test] fn same_volume_has_one_effective_reserve() {
        let config = json!({"reserve_system_gib":3,"reserve_other_gib":2});
        assert_eq!(reserve(&config, true), 3 * GIB);
        assert_eq!(reserve(&config, false), 2 * GIB);
    }
}
