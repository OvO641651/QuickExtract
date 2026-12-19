//! Conservative cache ownership ledger. UI-selected paths require a single-use preview before deletion.
//! A successful cleanup is deliberately narrower than the set of files a worker can create:
//! unknown content stays on disk for human inspection, never guessed away.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{Read, Write},
    ffi::{c_void, OsString},
    os::windows::ffi::OsStringExt,
    os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle},
    path::{Component, Path, PathBuf},
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ROOT: &str = ".quickextract-cache";
const OWNER: &str = ".quickextract-owner";
const TASK_LOCK: &str = "task.lock";
const WORKER_LOCK: &str = "worker.lock";
const REPARSE: u32 = 0x400;
const MAX_RECORD: u64 = 8192;
// Serializes root creation/removal and preview deletion inside this desktop process.
static CACHE_OPERATION: Mutex<()> = Mutex::new(());
const EMPTY_PREVIEW_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_SCAN_DIRS: usize = 100_000;
const MAX_EMPTY_RESULTS: usize = 2_000;

#[derive(Clone, Serialize, Deserialize)]
struct RootRecord {
    path: PathBuf,
    volume: u32,
    file_index: u64,
    created: u64,
}

struct EmptyCandidate {
    ancestors: Vec<RootRecord>,
    target: RootRecord,
    expires: Instant,
}

#[derive(Default)]
pub struct EmptyPreview {
    candidates: Mutex<HashMap<String, EmptyCandidate>>,
}

struct MarkerCandidate {
    ancestors: Vec<RootRecord>,
    directory: RootRecord,
    marker: PathBuf,
    marker_identity: (u32, u64),
    expires: Instant,
}

#[derive(Default)]
pub struct MarkerPreview {
    candidates: Mutex<HashMap<String, MarkerCandidate>>,
}

fn directory_record(path: &Path) -> Result<RootRecord, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !directory(&meta) { return Err("缓存目录不是普通目录".into()); }
    let (volume, file_index) = identity(path)?;
    Ok(RootRecord { path: path.to_path_buf(), volume, file_index, created: meta.creation_time() })
}

fn matches_directory(record: &RootRecord) -> Result<(), String> {
    if checked_directory(&record.path, false)? != record.path { return Err("缓存路径已改变".into()); }
    let current = directory_record(&record.path)?;
    if (current.volume, current.file_index, current.created) != (record.volume, record.file_index, record.created) {
        return Err("缓存目录磁盘身份已改变".into());
    }
    Ok(())
}

fn root_record_path(index: &Path, record: &RootRecord) -> PathBuf {
    index.join(format!("root-{:08x}-{:016x}-{:016x}.json", record.volume, record.file_index, record.created))
}

fn read_root_record(path: &Path) -> Result<RootRecord, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !regular(&meta) || meta.len() > MAX_RECORD { return Err("缓存根索引无效".into()); }
    let mut bytes = Vec::new();
    File::open(path).map_err(|e| e.to_string())?.take(MAX_RECORD + 1)
        .read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|_| "缓存根索引格式无效".into())
}

fn create_root(index: &Path, base: &Path) -> Result<PathBuf, String> {
    let path = base.join(ROOT);
    let created = match fs::create_dir(&path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error.to_string()),
    };
    let path = checked_directory(&path, false)?;
    if created {
        let record = directory_record(&path)?;
        let mut file = exclusive(&root_record_path(index, &record), true)?;
        file.write_all(&serde_json::to_vec(&record).map_err(|e| e.to_string())?)
            .and_then(|_| file.sync_all()).map_err(|e| e.to_string())?;
    }
    Ok(path)
}

fn remove_owned_root(index: &Path, root: &Path) {
    // An unowned/replaced/nonempty root never turns successful task cleanup into failure.
    let Ok(current) = directory_record(root) else { return; };
    let ledger = root_record_path(index, &current);
    let Ok(stored) = read_root_record(&ledger) else { return; };
    if stored.path != root || root.file_name().is_none_or(|name| name != ROOT)
        || matches_directory(&stored).is_err() { return; }
    // Deny rename/replacement while rechecking. Release only for nonrecursive removal.
    let Ok(handle) = OpenOptions::new().read(true).share_mode(1 | 2)
        .custom_flags(0x02000000 | 0x00200000).open(root) else { return; };
    if file_identity(&handle).ok() != Some((stored.volume, stored.file_index))
        || matches_directory(&stored).is_err() { return; }
    drop(handle);
    if fs::remove_dir(root).is_ok() { let _ = fs::remove_file(ledger); }
}

fn recover_roots(index: &Path) {
    let Ok(_guard) = CACHE_OPERATION.lock() else { return; };
    let Ok(entries) = fs::read_dir(index) else { return; };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("root-") || !name.ends_with(".json") { continue; }
        let Ok(record) = read_root_record(&entry.path()) else { continue; };
        if root_record_path(index, &record) != entry.path() { continue; }
        remove_owned_root(index, &record.path);
    }
}

fn empty_directory(path: &Path) -> Result<bool, String> {
    let mut entries = fs::read_dir(path).map_err(|e| e.to_string())?;
    Ok(entries.next().transpose().map_err(|e| e.to_string())?.is_none())
}

fn scan_empty_dirs(root: &Path, out: &mut Vec<PathBuf>, visited: &mut usize, depth: usize) -> Result<(), String> {
    if *visited >= MAX_SCAN_DIRS || depth > 64 { return Err("历史缓存目录数量或深度过多，请缩小选择范围".into()); }
    *visited += 1;
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_attributes() & REPARSE != 0 || !meta.is_dir() { continue; }
        if path.file_name().is_some_and(|name| name == ROOT) {
            if empty_directory(&path)? {
                if out.len() >= MAX_EMPTY_RESULTS { return Err("空缓存目录数量过多，请缩小选择范围".into()); }
                out.push(path);
            }
            continue;
        }
        scan_empty_dirs(&path, out, visited, depth + 1)?;
    }
    Ok(())
}

pub fn empty_scan(preview: &EmptyPreview, root: &str) -> Result<Value, String> {
    let _guard = CACHE_OPERATION.lock().map_err(|_| "缓存并发锁不可用")?;
    let selected = PathBuf::from(root);
    let root = checked_directory(&selected, false)?;
    if root.parent().is_none() || root.components().count() <= 2 {
        return Err("请选择普通目录，不能扫描磁盘根目录".into());
    }
    let mut paths = Vec::new();
    scan_empty_dirs(&root, &mut paths, &mut 0, 0)?;
    let now = Instant::now();
    let mut candidates = preview.candidates.lock().map_err(|_| "缓存预览暂时不可用")?;
    candidates.clear(); // Each scan supersedes the previous selection and bounds token storage.
    let mut result = Vec::with_capacity(paths.len());
    for path in paths {
        let id = format!("empty-{}", random_hex()?);
        let target = directory_record(&path)?;
        let mut ancestors = Vec::new();
        let mut current = path.parent().ok_or("缓存预览路径无效")?;
        loop {
            if !current.starts_with(&root) { return Err("缓存预览路径越界".into()); }
            ancestors.push(directory_record(current)?);
            if current == root { break; }
            current = current.parent().ok_or("缓存预览路径无效")?;
        }
        candidates.insert(id.clone(), EmptyCandidate { ancestors, target, expires: now + EMPTY_PREVIEW_TTL });
        let display = selected.join(path.strip_prefix(&root).map_err(|_| "缓存预览路径无效")?);
        result.push(json!({"id":id,"path":display}));
    }
    Ok(Value::Array(result))
}

pub fn empty_clean(preview: &EmptyPreview, ids: &[String]) -> Result<Value, String> {
    let _guard = CACHE_OPERATION.lock().map_err(|_| "缓存并发锁不可用")?;
    let now = Instant::now();
    let mut candidates = preview.candidates.lock().map_err(|_| "缓存预览暂时不可用")?;
    let mut removed = 0u64;
    let mut errors = Vec::new();
    for id in ids {
        let Some(candidate) = candidates.remove(id) else { errors.push(format!("{id}: 预览 ID 无效或已使用")); continue; };
        if candidate.expires <= now { errors.push(format!("{id}: 预览已过期")); continue; }
        if let Err(error) = candidate.ancestors.iter().rev().try_for_each(matches_directory)
            .and_then(|_| matches_directory(&candidate.target)) {
            errors.push(format!("{id}: {error}")); continue;
        }
        if candidate.target.path.file_name().is_none_or(|name| name != ROOT)
            || candidate.ancestors.first().is_none_or(|parent| candidate.target.path.parent() != Some(parent.path.as_path()))
            || !empty_directory(&candidate.target.path).unwrap_or(false) {
            errors.push(format!("{id}: 目录已变化，拒绝删除")); continue;
        }
        match fs::remove_dir(&candidate.target.path) {
            Ok(()) => removed += 1,
            Err(error) => errors.push(format!("{id}: {error}")),
        }
    }
    Ok(json!({"removed":removed,"errors":errors}))
}

pub fn result_marker_scan(preview: &MarkerPreview, root: &str) -> Result<Value, String> {
    let _guard = CACHE_OPERATION.lock().map_err(|_| "缓存并发锁不可用")?;
    let root = checked_directory(Path::new(root), false)?;
    if root.parent().is_none() || root.components().count() <= 2 {
        return Err("不能扫描磁盘根目录".into());
    }
    let mut entries = preview.candidates.lock().map_err(|_| "标记预览暂时不可用")?;
    entries.clear();
    let mut result = Vec::new();
    let mut pending = vec![(root.clone(), 0usize)];
    let mut scanned = 0usize;
    while let Some((path, depth)) = pending.pop() {
        scanned += 1;
        if scanned > MAX_SCAN_DIRS || depth > 64 { return Err("历史标记目录数量过多".into()); }
        if result.len() >= MAX_EMPTY_RESULTS { return Err("历史标记目录数量过多".into()); }
        let path = checked_directory(&path, false)?;
        for entry in fs::read_dir(&path).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
            if directory(&metadata) { pending.push((entry.path(), depth + 1)); }
        }
        let marker = path.join(".quickextract-result");
        let Ok(meta) = fs::symlink_metadata(&marker) else { continue; };
        if !regular(&meta) || meta.len() != 0 { continue; }
        let directory = directory_record(&path)?;
        let marker_identity = identity(&marker)?;
        let mut ancestors = Vec::new();
        let mut current = path.parent();
        while let Some(parent) = current {
            if !parent.starts_with(&root) { break; }
            ancestors.push(directory_record(parent)?);
            if parent == root { break; }
            current = parent.parent();
        }
        let id = format!("marker-{}", random_hex()?);
        entries.insert(id.clone(), MarkerCandidate { ancestors, directory, marker, marker_identity, expires: Instant::now() + EMPTY_PREVIEW_TTL });
        result.push(json!({"id":id,"path":path}));
    }
    Ok(Value::Array(result))
}

pub fn result_marker_clean(preview: &MarkerPreview, ids: &[String], index: &Path) -> Result<Value, String> {
    let _guard = CACHE_OPERATION.lock().map_err(|_| "缓存并发锁不可用")?;
    let index = checked_directory(index, true)?;
    let mut candidates = preview.candidates.lock().map_err(|_| "标记预览暂时不可用")?;
    let mut removed = 0;
    let mut errors = Vec::new();
    for id in ids {
        let Some(item) = candidates.remove(id) else { errors.push(format!("{id}: 预览无效")); continue; };
        if item.expires <= Instant::now() || item.ancestors.iter().rev().try_for_each(matches_directory).is_err()
            || matches_directory(&item.directory).is_err() {
            errors.push(format!("{id}: 预览已失效")); continue;
        }
        let valid = fs::symlink_metadata(&item.marker).is_ok_and(|meta| regular(&meta) && meta.len() == 0)
            && identity(&item.marker).ok() == Some(item.marker_identity);
        if !valid { errors.push(format!("{id}: 标记已变化")); continue; }
        if let Err(error) = quickextract_core::migrate_legacy_result(&item.directory.path, &index) {
            errors.push(format!("{id}: 索引失败，标记保留：{error}")); continue;
        }
        if matches_directory(&item.directory).is_err()
            || !fs::symlink_metadata(&item.marker).is_ok_and(|meta| regular(&meta) && meta.len() == 0)
            || identity(&item.marker).ok() != Some(item.marker_identity) {
            errors.push(format!("{id}: 标记在索引后变化，拒绝清理")); continue;
        }
        match fs::remove_file(&item.marker) {
            Ok(()) => removed += 1,
            Err(error) => errors.push(format!("{id}: {error}")),
        }
    }
    Ok(json!({"removed":removed,"errors":errors}))
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    id: String,
    path: PathBuf,
    token: String,
    volume: u32,
    file_index: u64,
    created_ms: u128,
}

pub struct Lease {
    pub path: PathBuf,
    pub id: String,
    index: PathBuf,
    // No FILE_SHARE_DELETE/WRITE: a concurrent cleaner cannot claim this task as idle.
    _lock: File,
}

fn random_hex() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn id_ok(id: &str) -> bool {
    id.len() == 69 && id.starts_with("task-") && id.as_bytes()[5..].iter().all(u8::is_ascii_hexdigit)
}

fn legacy_name_ok(name: &str) -> bool {
    name.len() == 12 && (name.starts_with(".qe-s-") || name.starts_with(".qe-c-"))
        && name.as_bytes()[6..].iter().all(u8::is_ascii_alphanumeric)
}

fn checked_directory(path: &Path, create: bool) -> Result<PathBuf, String> {
    if !path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir)) {
        return Err("缓存目录须为没有 . 或 .. 的绝对路径".into());
    }
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.is_dir() && meta.file_attributes() & REPARSE == 0 => (),
            Ok(_) => return Err(format!("缓存路径包含链接、重解析点或非目录: {}", ancestor.display())),
            Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(format!("{}: {error}", ancestor.display())),
        }
    }
    if create { fs::create_dir_all(path).map_err(|e| e.to_string())?; }
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(ancestor).map_err(|e| e.to_string())?;
        if !meta.is_dir() || meta.file_attributes() & REPARSE != 0 {
            return Err(format!("缓存路径包含链接、重解析点或非目录: {}", ancestor.display()));
        }
    }
    fs::canonicalize(path).map_err(|e| e.to_string())
}

fn regular(meta: &Metadata) -> bool { meta.is_file() && meta.file_attributes() & REPARSE == 0 }
fn directory(meta: &Metadata) -> bool { meta.is_dir() && meta.file_attributes() & REPARSE == 0 }
#[repr(C)]
struct FileTime { low: u32, high: u32 }
#[repr(C)]
struct HandleInfo {
    attributes: u32, creation: FileTime, access: FileTime, write: FileTime,
    volume: u32, high_size: u32, low_size: u32, links: u32,
    high_index: u32, low_index: u32,
}
#[link(name = "kernel32")]
extern "system" {
    fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut HandleInfo) -> i32;
}
fn identity(path: &Path) -> Result<(u32, u64), String> {
    // OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS (0x02000000): can inspect directories.
    let file = OpenOptions::new().read(true).custom_flags(0x02000000)
        .open(path).map_err(|e| e.to_string())?;
    file_identity(&file)
}
fn file_identity(file: &File) -> Result<(u32, u64), String> {
    let mut info = std::mem::MaybeUninit::<HandleInfo>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let info = unsafe { info.assume_init() };
    Ok((info.volume, (u64::from(info.high_index) << 32) | u64::from(info.low_index)))
}
#[repr(C)]
struct ProcessEntry {
    size: u32, usage: u32, process_id: u32, default_heap_id: usize, module_id: u32,
    threads: u32, parent_process_id: u32, base_priority: i32, flags: u32,
    exe_file: [u16; 260],
}
#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> *mut c_void;
    fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
    fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}
fn no_legacy_workers() -> Result<(), String> {
    const TH32CS_SNAPPROCESS: u32 = 0x00000002;
    const ERROR_NO_MORE_FILES: i32 = 18;
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return Err(format!("无法验证旧版进程占用: {}", std::io::Error::last_os_error()));
    }
    struct Snapshot(*mut c_void);
    impl Drop for Snapshot { fn drop(&mut self) { unsafe { CloseHandle(self.0); } } }
    let _guard = Snapshot(snapshot);
    let mut entry: ProcessEntry = unsafe { std::mem::zeroed() };
    entry.size = std::mem::size_of::<ProcessEntry>() as u32;
    if unsafe { Process32FirstW(snapshot, &mut entry) } == 0 {
        return Err(format!("无法读取旧版进程列表: {}", std::io::Error::last_os_error()));
    }
    loop {
        let end = entry.exe_file.iter().position(|&c| c == 0).unwrap_or(entry.exe_file.len());
        let name = OsString::from_wide(&entry.exe_file[..end]).to_string_lossy().to_ascii_lowercase();
        if name == "quickextract-worker.exe" || (name.starts_with("7z") && name.ends_with(".exe")) {
            return Err(format!("发现可能占用旧缓存的工作进程 {name}，拒绝删除"));
        }
        if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES) { break; }
            return Err(format!("旧版进程检测中断: {error}"));
        }
    }
    Ok(())
}
fn record_path(index: &Path, id: &str) -> PathBuf { index.join(format!("{id}.json")) }
fn read_record(path: &Path) -> Result<Record, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !regular(&meta) || meta.len() > MAX_RECORD { return Err("缓存索引记录无效".into()); }
    let mut content = Vec::new();
    File::open(path).map_err(|e| e.to_string())?.take(MAX_RECORD + 1).read_to_end(&mut content).map_err(|e| e.to_string())?;
    serde_json::from_slice(&content).map_err(|_| "缓存索引记录解析失败".into())
}
fn exclusive(path: &Path, create: bool) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).share_mode(0);
    if create { options.create_new(true); }
    options.open(path).map_err(|e| e.to_string())
}
fn write_new(path: &Path, record: &Record) -> Result<(), String> {
    let mut file = exclusive(path, true)?;
    let payload = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    file.write_all(&payload).and_then(|_| file.sync_all()).map_err(|e| e.to_string())
}

pub fn create(index: &Path, base: &Path) -> Result<Lease, String> {
    let _guard = CACHE_OPERATION.lock().map_err(|_| "缓存并发锁不可用")?;
    let index = checked_directory(index, true)?;
    let base = checked_directory(base, true)?;
    if index.starts_with(&base) || base.starts_with(&index) {
        return Err("缓存索引不能与工作缓存目录交叉".into());
    }
    // create_dir is intentional: an existing same-named directory is never claimed.
    let root = create_root(&index, &base)?;
    let id = format!("task-{}", random_hex()?);
    let path = root.join(&id);
    fs::create_dir(&path).map_err(|e| e.to_string())?;
    let lock = match exclusive(&path.join(TASK_LOCK), true) {
        Ok(lock) => lock,
        Err(e) => return Err(format!("建立缓存任务锁失败（保留现场）: {e}")),
    };
    let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !directory(&meta) { return Err("创建的缓存目录被替换".into()); }
    let (volume, file_index) = identity(&path)?;
    let record = Record {
        id: id.clone(), path: path.clone(), token: random_hex()?, volume, file_index,
        created_ms: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
    };
    write_new(&path.join(OWNER), &record)?;
    write_new(&record_path(&index, &id), &record)?;
    Ok(Lease { path, id, index, _lock: lock })
}

fn verified(index: &Path, id: &str) -> Result<(Record, PathBuf), String> {
    if !id_ok(id) { return Err("任务 ID 无效".into()); }
    let stored = read_record(&record_path(index, id))?;
    if stored.id != id || stored.token.len() != 64 || !stored.token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("缓存索引身份不匹配".into());
    }
    let meta = fs::symlink_metadata(&stored.path).map_err(|e| e.to_string())?;
    if !directory(&meta) || identity(&stored.path)? != (stored.volume, stored.file_index) {
        return Err("缓存目录已变更或为重解析点".into());
    }
    let canonical = fs::canonicalize(&stored.path).map_err(|e| e.to_string())?;
    // The task directory must be exactly one direct child of a checked cache root.
    let root = stored.path.parent().ok_or("缓存根目录无效")?;
    if stored.path.file_name().is_none_or(|name| name != id) || root.file_name().is_none_or(|name| name != ROOT)
        || checked_directory(root, false)? != canonical.parent().ok_or("缓存根目录无效")?
        || canonical != stored.path {
        return Err("缓存路径不在受保护任务目录内".into());
    }
    let marker = read_record(&canonical.join(OWNER))?;
    if marker.id != stored.id || marker.path != stored.path || marker.token != stored.token
        || marker.volume != stored.volume || marker.file_index != stored.file_index {
        return Err("缓存标记或磁盘身份不匹配".into());
    }
    Ok((stored, canonical))
}

// Conservative traversal: exactly known staging suffixes, never follow links. A directory
// containing unexpected content stays intact, including all previously recognised siblings.
fn staged_file(name: &str) -> bool {
    name == "input.7z" || name.strip_suffix(".part").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
fn empty_tree(path: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if depth > 32 { return Err("缓存空目录嵌套过深".into()); }
    for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if !directory(&meta) { return Err(format!("结果暂存含非空目录或链接: {}", entry.path().display())); }
        empty_tree(&entry.path(), depth + 1, out)?;
        out.push(entry.path());
    }
    Ok(())
}
fn scan_stage(path: &Path) -> Result<(u64, u64, Vec<PathBuf>), String> {
    let compact = path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(".qe-c-"));
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut removable = Vec::new();
    for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if compact && name == "result" && directory(&meta) {
            empty_tree(&entry.path(), 0, &mut removable)?;
            removable.push(entry.path());
        } else if regular(&meta) && staged_file(&name) {
            bytes = bytes.saturating_add(meta.len()); files += 1; removable.push(entry.path());
        } else {
            return Err(format!("暂存目录包含不明文件、目录或链接: {}", entry.path().display()));
        }
    }
    Ok((bytes, files, removable))
}
fn scan_task(path: &Path) -> Result<(u64, u64, Vec<PathBuf>), String> {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut removable = Vec::new();
    for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if matches!(name.as_str(), OWNER | TASK_LOCK | WORKER_LOCK) {
            if !regular(&meta) { return Err(format!("缓存标记或锁无效: {}", entry.path().display())); }
            bytes = bytes.saturating_add(meta.len()); files += 1;
            continue;
        }
        if !legacy_name_ok(&name) || !directory(&meta) {
            return Err(format!("任务目录包含不明对象: {}", entry.path().display()));
        }
        let (size, count, content) = scan_stage(&entry.path())?;
        bytes = bytes.saturating_add(size); files += count;
        removable.extend(content); removable.push(entry.path());
    }
    Ok((bytes, files, removable))
}
fn idle_locks(path: &Path) -> Result<Option<Vec<File>>, String> {
    let mut held = Vec::new();
    for lock in [TASK_LOCK, WORKER_LOCK] {
        let name = path.join(lock);
        match fs::symlink_metadata(&name) {
            Ok(meta) => {
                if !regular(&meta) { return Err("任务锁为链接或非文件".into()); }
                match exclusive(&name, false) {
                    Ok(file) => held.push(file),
                    Err(_) => return Ok(None), // Access denied is blocked, never assumed idle.
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if lock == TASK_LOCK { return Err("缺少桌面任务锁".into()); }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(Some(held))
}
fn is_active(path: &Path) -> Result<bool, String> { Ok(idle_locks(path)?.is_none()) }
fn stats(record: &Record, path: &Path, legacy: bool) -> Value {
    let occupancy = if legacy { Ok(false) } else { is_active(path) };
    let scan = if legacy { scan_stage(path) } else { scan_task(path) };
    // Legacy stages have no owner marker or lock; their inactivity cannot be proven.
    let cleanable = !legacy && matches!(occupancy, Ok(false)) && scan.is_ok();
    let (bytes, files) = scan.map(|(b, f, _)| (b, f)).unwrap_or_else(|_| (retained_bytes(path, 0), 0));
    json!({"id": record.id,"path":path,"bytes":bytes,"files":files,
        "created_ms":record.created_ms,"status":if legacy {"legacy"} else if occupancy.is_err() {"blocked"} else if occupancy == Ok(true) {"active"} else if !cleanable {"blocked"} else {"pending"},
        "cleanable":cleanable})
}

pub fn list(index: &Path, legacy: &Path) -> Result<Value, String> {
    let index = checked_directory(index, true)?;
    let mut entries = Vec::new();
    for file in fs::read_dir(&index).map_err(|e| e.to_string())? {
        let file = file.map_err(|e| e.to_string())?;
        let name = file.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json") else { continue };
        if !id_ok(id) { continue; }
        match verified(&index, id) {
            Ok((record, path)) => entries.push(stats(&record, &path, false)),
            Err(_) => entries.push(json!({"id":id,"path":null,"bytes":0,"files":0,
                "created_ms":0,"status":"blocked","cleanable":false})),
        }
    }
    // Never create the old directory when merely listing or cleaning.
    if legacy.exists() {
        let legacy = checked_directory(legacy, false)?;
        for file in fs::read_dir(&legacy).map_err(|e| e.to_string())? {
            let file = file.map_err(|e| e.to_string())?;
            let name = file.file_name().to_string_lossy().into_owned();
            if !legacy_name_ok(&name) { continue; }
            let path = file.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            let rec = Record { id: format!("legacy:{name}"), path: path.clone(), token: String::new(),
                volume: 0, file_index: 0, created_ms: 0 };
            if directory(&meta) { entries.push(stats(&rec, &path, true)); }
            else { entries.push(json!({"id":rec.id,"path":path,"bytes":0,"files":0,
                "created_ms":0,"status":"blocked","cleanable":false})); }
        }
    }
    Ok(Value::Array(entries))
}

fn remove_known(path: &Path, paths: Vec<PathBuf>) -> Result<(), String> {
    for target in paths {
        let meta = fs::symlink_metadata(&target).map_err(|e| e.to_string())?;
        if !target.starts_with(path) || meta.file_attributes() & REPARSE != 0 {
            return Err("清理时暂存对象被替换，已停止".into());
        }
        let removed = if meta.is_dir() { fs::remove_dir(&target) }
            else if meta.is_file() { fs::remove_file(&target) }
            else { return Err("清理时遇到不明文件类型".into()); };
        removed.map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn stable_old_stage(path: &Path, known: &[PathBuf], minimum_age: Duration) -> Result<(), String> {
    let mut inspected = Vec::new();
    for item in std::iter::once(path).chain(known.iter().map(PathBuf::as_path)) {
        let meta = fs::symlink_metadata(item).map_err(|e| e.to_string())?;
        if !regular(&meta) && !directory(&meta) { return Err("旧缓存含链接或重解析点".into()); }
        let modified = meta.modified().map_err(|e| e.to_string())?;
        if SystemTime::now().duration_since(modified).unwrap_or_default() < minimum_age {
            return Err("旧缓存刚被写入，无法证明停止使用".into());
        }
        // Disallow file deletion when another process has an open handle.
        // Do not reopen an exclusively held file for identity inspection.
        let identity = if regular(&meta) {
            let file = exclusive(item, false).map_err(|_| "旧缓存文件被占用或不可独占".to_string())?;
            file_identity(&file)?
        } else { identity(item)? };
        inspected.push((item.to_path_buf(), identity, meta.len(), modified));
    }
    std::thread::sleep(Duration::from_millis(200));
    for (item, original_id, len, modified) in inspected {
        let meta = fs::symlink_metadata(&item).map_err(|e| e.to_string())?;
        if meta.file_attributes() & REPARSE != 0 || meta.len() != len
            || meta.modified().map_err(|e| e.to_string())? != modified || identity(&item)? != original_id {
            return Err("旧缓存结构、时间或磁盘身份不稳定".into());
        }
    }
    Ok(())
}
/// Legacy deletion has no automatic caller: require a second explicit, exact ID confirmation.
/// Caller must additionally reserve the desktop Activity mutex.
pub fn clean_legacy_confirmed(legacy: &Path, id: &str, confirmation: &str) -> Result<Value, String> {
    clean_legacy_checked(legacy, id, confirmation, Duration::from_secs(60), no_legacy_workers)
}
fn clean_legacy_checked(
    legacy: &Path, id: &str, confirmation: &str, minimum_age: Duration,
    process_check: impl Fn() -> Result<(), String>,
) -> Result<Value, String> {
    if id != confirmation { return Err("旧缓存删除需二次输入完整 ID 确认".into()); }
    let name = id.strip_prefix("legacy:").filter(|name| legacy_name_ok(name))
        .ok_or("旧缓存 ID 无效")?;
    let legacy = checked_directory(legacy, false)?;
    let path = legacy.join(name);
    let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !directory(&meta) { return Err("旧缓存不是普通目录".into()); }
    process_check()?;
    let (bytes, _, known) = scan_stage(&path)?;
    stable_old_stage(&path, &known, minimum_age)?;
    process_check()?;
    // Scan once more after stability checks before removing exactly the known paths.
    let (current_bytes, _, current) = scan_stage(&path)?;
    let mut first_set = known.clone(); first_set.sort_unstable();
    let mut second_set = current; second_set.sort_unstable();
    if bytes != current_bytes || first_set != second_set { return Err("旧缓存内容发生变化".into()); }
    // Windows refuses deletion with our own share_mode(0) handles still open.
    // A new external opener in this short interval makes remove_file fail safely.
    remove_known(&path, known)?;
    fs::remove_dir(&path).map_err(|e| e.to_string())?;
    Ok(json!({"released_bytes":bytes,"pending_bytes":0,"errors":[]}))
}
fn cleanup(index: &Path, _legacy: &Path, id: &str) -> Result<u64, String> {
    let _guard = CACHE_OPERATION.lock().map_err(|_| "缓存并发锁不可用")?;
    if id.starts_with("legacy:") {
        // Old stages carry neither a desktop nor a worker lock. A file listing alone
        // cannot distinguish a stale stage from a concurrently running old worker.
        return Err("旧版缓存缺少占用凭证，不能安全自动删除；请人工检查".into());
    }
    let (record, path) = verified(index, id)?;
    let locks = idle_locks(&path)?.ok_or("任务仍在运行或任务锁不可验证")?;
    let (bytes, _, paths) = scan_task(&path)?;
    // Hold both exclusive locks throughout preflight and all staged-file removal.
    remove_known(&path, paths)?;
    drop(locks);
    for name in [WORKER_LOCK, TASK_LOCK, OWNER] {
        let item = path.join(name);
        if item.exists() { fs::remove_file(&item).map_err(|e| e.to_string())?; }
    }
    fs::remove_dir(&path).map_err(|e| e.to_string())?;
    // The ledger is removed last: a partial cleanup remains recoverable/visible.
    fs::remove_file(record_path(index, &record.id)).map_err(|e| e.to_string())?;
    remove_owned_root(index, path.parent().ok_or("缓存根目录无效")?);
    Ok(bytes)
}
fn retained_bytes(path: &Path, depth: usize) -> u64 {
    if depth > 32 { return 0; }
    let Ok(meta) = fs::symlink_metadata(path) else { return 0; };
    if meta.file_attributes() & REPARSE != 0 || !meta.is_dir() { return meta.len(); }
    let Ok(entries) = fs::read_dir(path) else { return 0; };
    entries.filter_map(Result::ok).fold(0u64, |sum, item| {
        sum.saturating_add(retained_bytes(&item.path(), depth + 1))
    })
}
fn retry(index: &Path, legacy: &Path, id: &str) -> Value {
    let mut error = String::new();
    for delay in [0, 200, 500, 1000, 2000] {
        if delay > 0 { std::thread::sleep(Duration::from_millis(delay)); }
        match cleanup(index, legacy, id) {
            Ok(bytes) => return json!({"released_bytes":bytes,"pending_bytes":0,"errors":[]}),
            Err(e) => error = e,
        }
        // Missing paths, bad identity, unknown files and active locks cannot be fixed by retry.
        if error.contains("不明") || error.contains("身份") || error.contains("仍在运行") || error.contains("不可验证") { break; }
    }
    let pending = if let Ok((_, path)) = verified(index, id) { retained_bytes(&path, 0) }
        else if let Some(name) = id.strip_prefix("legacy:").filter(|name| legacy_name_ok(name)) {
            retained_bytes(&legacy.join(name), 0)
        } else { 0 };
    json!({"released_bytes":0,"pending_bytes":pending,"errors":[format!("{id}: {error}")]})
}

impl Lease {
    pub fn finish(self) -> Value {
        let Lease { path, id, index, _lock } = self;
        drop(_lock);
        // Legacy argument is unused for a new-format task.
        retry(&index, &path, &id)
    }
}

pub fn clean(index: &Path, legacy: &Path, ids: &[String]) -> Result<Value, String> {
    let index = checked_directory(index, true)?;
    let mut released = 0u64;
    let mut pending = 0u64;
    let mut errors = Vec::new();
    for id in ids {
        let result = retry(&index, legacy, id);
        released = released.saturating_add(result["released_bytes"].as_u64().unwrap_or(0));
        pending = pending.saturating_add(result["pending_bytes"].as_u64().unwrap_or(0));
        if let Some(items) = result["errors"].as_array() { errors.extend(items.iter().cloned()); }
    }
    Ok(json!({"released_bytes":released,"pending_bytes":pending,"errors":errors}))
}

pub fn recover(index: &Path) -> Result<Value, String> {
    let index = checked_directory(index, true)?;
    recover_roots(&index);
    let ids: Vec<String> = fs::read_dir(&index).map_err(|e| e.to_string())?
        .filter_map(|item| item.ok().and_then(|item| {
            let name = item.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".json").filter(|id| id_ok(id)).map(str::to_owned)
        })).collect();
    let mut released = 0u64;
    let mut pending = 0u64;
    let mut errors = Vec::new();
    for id in ids {
        let result = retry(&index, Path::new(""), &id);
        released = released.saturating_add(result["released_bytes"].as_u64().unwrap_or(0));
        pending = pending.saturating_add(result["pending_bytes"].as_u64().unwrap_or(0));
        if let Some(items) = result["errors"].as_array() { errors.extend(items.iter().cloned()); }
    }
    Ok(json!({"released_bytes":released,"pending_bytes":pending,"errors":errors}))
}

pub fn open(index: &Path, legacy: &Path, id: &str) -> Result<(), String> {
    let path = if let Some(name) = id.strip_prefix("legacy:") {
        if !legacy_name_ok(name) { return Err("旧版缓存 ID 无效".into()); }
        let legacy = checked_directory(legacy, false)?;
        let path = legacy.join(name);
        if !directory(&fs::symlink_metadata(&path).map_err(|e| e.to_string())?) { return Err("旧版目录不可信".into()); }
        scan_stage(&path)?;
        path
    } else {
        let index = checked_directory(index, false)?;
        verified(&index, id)?.1
    };
    std::process::Command::new("explorer.exe").arg(&path).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sandbox() -> PathBuf {
        let root = std::env::temp_dir().join(format!("qe-cache-test-{}", random_hex().unwrap()));
        fs::create_dir(&root).unwrap(); root
    }
    #[test]
    fn marker_preview_is_read_only_and_confirmation_preserves_contents() {
        let sandbox = sandbox();
        let root = sandbox.join("input");
        let index = sandbox.join("private");
        let result = root.join("解压结果");
        fs::create_dir_all(&result).unwrap();
        let marker = result.join(".quickextract-result");
        fs::write(&marker, []).unwrap();
        fs::write(result.join("keep.txt"), b"untouched").unwrap();
        let preview = MarkerPreview::default();
        let rows = result_marker_scan(&preview, root.to_str().unwrap()).unwrap();
        let id = rows[0]["id"].as_str().unwrap().to_owned();
        assert!(!index.exists());
        assert!(marker.exists());
        // Cancelling means not invoking clean: the scan leaves both files unchanged.
        let again = result_marker_scan(&preview, root.to_str().unwrap()).unwrap();
        assert_eq!(result_marker_clean(&preview, &[id], &index).unwrap()["removed"], 0);
        let token = again[0]["id"].as_str().unwrap().to_owned();
        fs::write(&marker, b"changed").unwrap();
        assert_eq!(result_marker_clean(&preview, &[token], &index).unwrap()["removed"], 0);
        assert!(marker.exists());
        fs::write(&marker, []).unwrap();
        let confirmed = result_marker_scan(&preview, root.to_str().unwrap()).unwrap();
        let token = confirmed[0]["id"].as_str().unwrap().to_owned();
        assert_eq!(fs::read_dir(&index).unwrap().count(), 0);
        assert_eq!(result_marker_clean(&preview, &[token], &index).unwrap()["removed"], 1);
        assert!(!marker.exists());
        assert_eq!(fs::read(result.join("keep.txt")).unwrap(), b"untouched");
        assert!(fs::read_dir(&index).unwrap().next().is_some());
        fs::remove_dir_all(sandbox).unwrap();
    }

    #[test]
    fn owned_root_is_removed_only_after_last_lease_finishes() {
        let parent = sandbox(); let base = parent.join("base"); let index = parent.join("index");
        fs::create_dir(&base).unwrap();
        let first = create(&index, &base).unwrap();
        let second = create(&index, &base).unwrap();
        let cache_root = base.join(ROOT);
        assert_eq!(first.finish()["errors"], json!([]));
        assert!(cache_root.exists());
        assert_eq!(second.finish()["errors"], json!([]));
        assert!(!cache_root.exists());
        fs::remove_dir_all(parent).unwrap();
    }
    #[test]
    fn preexisting_and_replaced_roots_are_never_claimed() {
        let parent = sandbox(); let base = parent.join("base"); let index = parent.join("index");
        fs::create_dir(&base).unwrap();
        let cache_root = base.join(ROOT);
        fs::create_dir(&cache_root).unwrap();
        let first = create(&index, &base).unwrap();
        assert_eq!(first.finish()["errors"], json!([]));
        assert!(cache_root.exists());
        fs::remove_dir(&cache_root).unwrap();
        let second = create(&index, &base).unwrap();
        let second_id = second.id.clone();
        drop(second); // Simulate a process crash: only the persisted ledger remains.
        fs::rename(&cache_root, base.join("old-cache")).unwrap();
        fs::create_dir(&cache_root).unwrap();
        assert_ne!(clean(&index, &base, &[second_id]).unwrap()["errors"], json!([]));
        assert!(cache_root.exists());
        assert!(base.join("old-cache").exists());
        fs::remove_dir_all(parent).unwrap();
    }
    #[test]
    fn nonempty_owned_root_stays_and_recover_removes_empty_root() {
        let parent = sandbox(); let base = parent.join("base"); let index = parent.join("index");
        fs::create_dir(&base).unwrap();
        let lease = create(&index, &base).unwrap();
        let cache_root = base.join(ROOT);
        fs::write(cache_root.join("user.txt"), "keep").unwrap();
        assert_eq!(lease.finish()["errors"], json!([]));
        assert!(cache_root.exists());
        assert_eq!(fs::read(cache_root.join("user.txt")).unwrap(), b"keep");
        fs::remove_file(cache_root.join("user.txt")).unwrap();
        assert_eq!(recover(&index).unwrap()["errors"], json!([]));
        assert!(!cache_root.exists());
        fs::remove_dir_all(parent).unwrap();
    }
    #[test]
    fn historical_empty_scan_rejects_stale_and_forged_tokens() {
        let root = sandbox(); let selected = root.join("selected");
        let target = selected.join("nested").join(ROOT);
        fs::create_dir_all(&target).unwrap();
        let preview = EmptyPreview::default();
        let rows = empty_scan(&preview, selected.to_str().unwrap()).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["path"], json!(target));
        let id = rows[0]["id"].as_str().unwrap().to_string();
        assert_eq!(empty_clean(&preview, &["forged".into()]).unwrap()["removed"], 0);
        fs::write(target.join("new.txt"), "keep").unwrap();
        assert_eq!(empty_clean(&preview, &[id.clone()]).unwrap()["removed"], 0);
        assert!(target.exists());
        assert_eq!(empty_clean(&preview, &[id]).unwrap()["removed"], 0);
        fs::remove_file(target.join("new.txt")).unwrap();
        let id = empty_scan(&preview, selected.to_str().unwrap()).unwrap()[0]["id"].as_str().unwrap().to_string();
        preview.candidates.lock().unwrap().get_mut(&id).unwrap().expires = Instant::now() - Duration::from_secs(1);
        assert_eq!(empty_clean(&preview, &[id]).unwrap()["removed"], 0);
        let id = empty_scan(&preview, selected.to_str().unwrap()).unwrap()[0]["id"].as_str().unwrap().to_string();
        assert_eq!(empty_clean(&preview, &[id]).unwrap()["removed"], 1);
        assert!(!target.exists());
        assert!(selected.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn historical_preview_refuses_replaced_directory() {
        let root = sandbox(); let selected = root.join("selected");
        let target = selected.join("nested").join(ROOT);
        fs::create_dir_all(&target).unwrap();
        let preview = EmptyPreview::default();
        let id = empty_scan(&preview, selected.to_str().unwrap()).unwrap()[0]["id"].as_str().unwrap().to_string();
        fs::rename(&target, selected.join("moved-cache")).unwrap();
        fs::create_dir(&target).unwrap();
        let result = empty_clean(&preview, &[id]).unwrap();
        assert_eq!(result["removed"], 0);
        assert_ne!(result["errors"], json!([]));
        assert!(target.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn historical_preview_refuses_replaced_ancestor() {
        let root = sandbox(); let selected = root.join("selected");
        let target = selected.join("nested").join(ROOT);
        fs::create_dir_all(&target).unwrap();
        let preview = EmptyPreview::default();
        let id = empty_scan(&preview, selected.to_str().unwrap()).unwrap()[0]["id"].as_str().unwrap().to_string();
        fs::rename(selected.join("nested"), selected.join("old-nested")).unwrap();
        fs::create_dir_all(&target).unwrap();
        let result = empty_clean(&preview, &[id]).unwrap();
        assert_eq!(result["removed"], 0);
        assert!(target.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn cannot_clean_unowned_or_active_and_preserves_user_files() {
        let root = sandbox(); let base = root.join("base"); let index = root.join("index");
        fs::create_dir(&base).unwrap(); fs::write(base.join("user.txt"), "keep").unwrap();
        let lease = create(&index, &base).unwrap();
        assert!(!id_ok("..\0"));
        assert_ne!(clean(&index, &base, &[lease.id.clone()]).unwrap()["errors"], json!([]));
        fs::write(lease.path.join("unknown.txt"), "keep").unwrap();
        let task = lease.path.clone(); let id = lease.id.clone();
        assert_ne!(lease.finish()["errors"], json!([]));
        assert_eq!(fs::read(task.join("unknown.txt")).unwrap(), b"keep");
        assert_eq!(fs::read(base.join("user.txt")).unwrap(), b"keep");
        let rec = record_path(&index, &id); let mut forged: Value = serde_json::from_slice(&fs::read(&rec).unwrap()).unwrap();
        forged["path"] = json!(base);
        fs::write(&rec, forged.to_string()).unwrap();
        assert_ne!(clean(&index, &base, &[id]).unwrap()["errors"], json!([]));
        assert_eq!(fs::read(base.join("user.txt")).unwrap(), b"keep");
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn forged_marker_or_worker_lock_never_reclaims() {
        let root = sandbox(); let base = root.join("base"); let index = root.join("index");
        fs::create_dir(&base).unwrap();
        let lease = create(&index, &base).unwrap();
        let path = lease.path.clone(); let id = lease.id.clone();
        let worker = exclusive(&path.join(WORKER_LOCK), true).unwrap();
        let rows = list(&index, &base).unwrap();
        assert_eq!(rows[0]["status"], "active");
        drop(lease);
        assert_ne!(clean(&index, &base, &[id.clone()]).unwrap()["errors"], json!([]));
        assert!(path.exists());
        drop(worker);
        fs::write(path.join(OWNER), b"not a matching owner").unwrap();
        assert_ne!(clean(&index, &base, &[id]).unwrap()["errors"], json!([]));
        assert!(path.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn legacy_unknown_file_is_never_deleted() {
        let root = sandbox(); let legacy = root.join("legacy"); let index = root.join("index");
        fs::create_dir(&legacy).unwrap();
        let stage = legacy.join(".qe-s-ABC123"); fs::create_dir(&stage).unwrap();
        fs::write(stage.join("user.txt"), "keep").unwrap();
        let id = "legacy:.qe-s-ABC123".to_string();
        assert_ne!(clean(&index, &legacy, &[id]).unwrap()["errors"], json!([]));
        assert_eq!(fs::read(stage.join("user.txt")).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn legacy_manual_confirmation_requires_safe_structure_and_exclusive_files() {
        let root = sandbox(); let legacy = root.join("legacy");
        fs::create_dir(&legacy).unwrap();
        let stage = legacy.join(".qe-s-ABC123"); fs::create_dir(&stage).unwrap();
        let file = stage.join("0.part"); fs::write(&file, b"partial").unwrap();
        let id = "legacy:.qe-s-ABC123";
        assert!(clean_legacy_confirmed(&legacy, id, "legacy:.qe-s-ABC124").is_err());
        assert!(stage.exists());
        let (_, _, known) = scan_stage(&stage).unwrap();
        let occupied = exclusive(&file, false).unwrap();
        assert!(stable_old_stage(&stage, &known, Duration::ZERO).is_err());
        drop(occupied);
        stable_old_stage(&stage, &known, Duration::ZERO).unwrap();
        fs::write(stage.join("user.txt"), b"preserve").unwrap();
        assert!(clean_legacy_confirmed(&legacy, id, id).is_err());
        assert_eq!(fs::read(stage.join("user.txt")).unwrap(), b"preserve");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn explicitly_confirmed_legacy_stage_cleans_only_when_all_guards_pass() {
        let root = sandbox(); let legacy = root.join("legacy");
        fs::create_dir(&legacy).unwrap();
        fs::write(legacy.join("user.txt"), b"keep").unwrap();
        let stage = legacy.join(".qe-s-ABC123"); fs::create_dir(&stage).unwrap();
        fs::write(stage.join("0.part"), b"orphan").unwrap();
        let id = "legacy:.qe-s-ABC123";
        assert!(clean_legacy_checked(&legacy, id, id, Duration::ZERO,
            || Err("模拟工作进程仍在运行".into())).is_err());
        assert!(stage.exists());
        let result = clean_legacy_checked(&legacy, id, id, Duration::ZERO, || Ok(())).unwrap();
        assert_eq!(result["released_bytes"], 6);
        assert!(!stage.exists());
        assert_eq!(fs::read(legacy.join("user.txt")).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn recovery_respects_locks_then_reclaims_stale_known_stages() {
        let root = sandbox(); let base = root.join("base"); let index = root.join("index");
        fs::create_dir(&base).unwrap();
        fs::write(base.join("user.txt"), b"keep").unwrap();
        let lease = create(&index, &base).unwrap();
        let task = lease.path.clone();
        let stage = task.join(".qe-s-Abc123"); fs::create_dir(&stage).unwrap();
        fs::write(stage.join("0.part"), b"unfinished").unwrap();
        let compact = task.join(".qe-c-Xyz789").join("result").join("empty");
        fs::create_dir_all(&compact).unwrap();
        let worker = exclusive(&task.join(WORKER_LOCK), true).unwrap();
        assert_ne!(recover(&index).unwrap()["errors"], json!([]));
        assert!(task.exists());
        drop(lease);
        assert_ne!(recover(&index).unwrap()["errors"], json!([]));
        assert!(task.exists());
        drop(worker);
        let result = recover(&index).unwrap();
        assert_eq!(result["errors"], json!([]));
        assert!(result["released_bytes"].as_u64().unwrap() >= 10);
        assert!(!task.exists());
        assert_eq!(recover(&index).unwrap()["errors"], json!([]));
        assert_eq!(fs::read(base.join("user.txt")).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn releases_only_owned_empty_task() {
        let root = sandbox(); let base = root.join("base"); let index = root.join("index");
        fs::create_dir(&base).unwrap();
        let lease = create(&index, &base).unwrap(); let path = lease.path.clone();
        let stage = path.join(".qe-s-ABC123"); fs::create_dir(&stage).unwrap();
        fs::write(stage.join("1.part"), b"abc").unwrap();
        assert_eq!(lease.finish()["errors"], json!([]));
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
