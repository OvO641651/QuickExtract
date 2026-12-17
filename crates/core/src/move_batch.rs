//! Conservative multi-root moves. Only regular visible files are planned; every published
//! destination is create-new, and a journal must be validated before it can authorize undo.
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::UNIX_EPOCH,
};
use walkdir::WalkDir;

#[derive(Debug, Clone, Deserialize)]
pub struct Row {
    pub input: String,
    pub output: String,
}
#[derive(Debug, Clone, Deserialize)]
pub struct Options {
    pub rows: Vec<Row>,
    pub mode: String,
    pub keep_top: bool,
    pub clean_empty: bool,
    pub conflict: String,
    pub filter: String,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub from: String,
    pub to: String,
    pub status: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub scanned: u64,
    pub moves: u64,
    pub conflicts: u64,
    pub empty_dirs: u64,
    pub bytes: u64,
    pub items: Vec<Item>,
    #[serde(skip)]
    snapshots: Vec<Stamp>,
    #[serde(skip)]
    roots: Vec<(PathBuf, PathBuf)>,
    #[serde(skip)]
    empty: Vec<PathBuf>,
    #[serde(skip)]
    group_ids: Vec<usize>,
}
#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub moved: u64,
    pub removed: u64,
    pub skipped: u64,
    pub errors: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stamp {
    len: u64,
    modified: u128,
    digest: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    from: PathBuf,
    to: PathBuf,
    stamp: Stamp,
    state: char,
    group: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Journal {
    version: u8,
    roots: Vec<(PathBuf, PathBuf)>,
    records: Vec<Record>,
    completed: bool,
}

fn absolute(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        bail!("empty path");
    }
    let full = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for c in full.components() {
        match c {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    bail!("path escapes root");
                }
            }
            Component::Normal(p) => out.push(p),
        }
    }
    Ok(out)
}
fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}
fn hidden(p: &Path, m: &fs::Metadata) -> bool {
    if p.file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|s| s.starts_with('.'))
    {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & (0x2 | 0x4) != 0 {
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = m;
    }
    false
}
fn ancestors(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        if p.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(p) {
            Ok(m) if link(&m) => bail!("link or reparse point: {}", p.display()),
            Ok(m) if p != path && !m.is_dir() => bail!("non-directory ancestor: {}", p.display()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn hash(path: &Path) -> Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut len = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        len = len
            .checked_add(n as u64)
            .ok_or_else(|| anyhow!("length overflow"))?;
        digest.update(&buf[..n]);
    }
    Ok((len, hex(&digest.finalize())))
}
fn stamp(path: &Path) -> Result<Stamp> {
    ancestors(path)?;
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || link(&m) {
        bail!("not a regular file: {}", path.display());
    }
    let (len, digest) = hash(path)?;
    if len != m.len() {
        bail!("source changed: {}", path.display());
    }
    Ok(Stamp {
        len,
        modified: m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos(),
        digest,
    })
}
fn same(path: &Path, s: &Stamp) -> bool {
    stamp(path)
        .is_ok_and(|now| now.len == s.len && now.modified == s.modified && now.digest == s.digest)
}
fn occupied(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}
fn renamed(path: &Path, index: usize) -> Result<PathBuf> {
    let name = path
        .file_stem()
        .ok_or_else(|| anyhow!("invalid filename"))?
        .to_string_lossy();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    Ok(path.with_file_name(format!("{name} ({index}){ext}")))
}
fn matches_filter(path: &Path, o: &Options) -> bool {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let image = [
        "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "avif", "heic",
    ];
    let video = ["mp4", "mkv", "mov", "avi", "webm", "flv", "wmv", "m4v"];
    let archive = ["zip", "7z", "rar", "tar", "gz", "bz2", "xz"];
    let category = match o.filter.as_str() {
        "all" => true,
        "image" => image.contains(&ext.as_str()),
        "video" => video.contains(&ext.as_str()),
        "media" => image.contains(&ext.as_str()) || video.contains(&ext.as_str()),
        "archive" => archive.contains(&ext.as_str()) || name.ends_with(".qesplit.json"),
        "custom" => true,
        _ => false,
    };
    let matches = |pattern: &String| {
        let p = pattern
            .trim()
            .trim_start_matches('*')
            .trim_start_matches('.')
            .to_lowercase();
        !p.is_empty() && (name == p || ext == p || name.ends_with(&format!(".{p}")))
    };
    category
        && (o.filter != "custom" || !o.include.is_empty())
        && (o.include.is_empty() || o.include.iter().any(matches))
        && !o.exclude.iter().any(matches)
}
fn volume_manifest(path: &Path) -> bool {
    path.file_name().is_some_and(|n| {
        n.to_string_lossy()
            .to_lowercase()
            .ends_with(".qesplit.json")
    })
}
fn numbered_volume(path: &Path) -> bool {
    path.extension()
        .and_then(|x| x.to_str())
        .is_some_and(|ext| {
            (3..=4).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_digit())
                && ext.parse::<usize>().is_ok_and(|n| n > 0)
        })
}
fn validate_options(o: &Options) -> Result<()> {
    if !["move", "smart", "flat"].contains(&o.mode.as_str())
        || !["rename", "skip"].contains(&o.conflict.as_str())
        || !["all", "image", "video", "media", "archive", "custom"].contains(&o.filter.as_str())
    {
        bail!("invalid move options");
    }
    if o.rows.is_empty() {
        bail!("no rows");
    }
    Ok(())
}
/// Read-only preview: malformed or incomplete split groups fail closed, never moving a subset.
pub fn preview(o: &Options) -> Result<Plan> {
    validate_options(o)?;
    let mut roots = Vec::new();
    for row in &o.rows {
        let input = absolute(Path::new(&row.input))?;
        let output = absolute(Path::new(&row.output))?;
        ancestors(&input)?;
        ancestors(&output)?;
        if !input.is_dir() || (occupied(&output)? && !output.is_dir()) {
            bail!("invalid input/output directory");
        }
        if input != output && (input.starts_with(&output) || output.starts_with(&input)) {
            bail!("overlapping input/output roots");
        }
        if roots.iter().any(|(i, out): &(PathBuf, PathBuf)| {
            input.starts_with(i)
                || i.starts_with(&input)
                || input.starts_with(out)
                || out.starts_with(&input)
                || output.starts_with(i)
                || i.starts_with(&output)
        }) {
            bail!("overlapping rows");
        }
        roots.push((input, output));
    }
    let mut files = Vec::new();
    let mut all_dirs = Vec::new();
    let mut groups = Vec::<Vec<PathBuf>>::new();
    for (input, output) in &roots {
        let mut candidates = Vec::new();
        let mut dirs = Vec::new();
        for entry in WalkDir::new(input)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                match fs::symlink_metadata(e.path()) {
                    Ok(m) => {
                        !link(&m)
                            && !hidden(e.path(), &m)
                            && e.file_name() != ".quickextract-result"
                    }
                    Err(_) => true,
                }
            })
        {
            let entry = entry?;
            let path = entry.path();
            if path == input {
                continue;
            }
            let meta = fs::symlink_metadata(path)?;
            if meta.is_dir() {
                dirs.push(path.to_owned());
            } else if meta.is_file() {
                candidates.push(path.to_owned());
            }
        }
        candidates.sort();
        dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        let selected: HashSet<PathBuf> = candidates
            .iter()
            .filter(|p| matches_filter(p, o))
            .cloned()
            .collect();
        let mut consumed = HashSet::new();
        for p in &candidates {
            if !volume_manifest(p) {
                continue;
            }
            let validated = super::split::source_paths(p)?;
            // source_paths canonicalizes to verbatim Windows paths; return to the scanned
            // spelling only after validation so path comparison and root checks agree.
            let parent = p
                .parent()
                .ok_or_else(|| anyhow!("split group without parent"))?;
            let paths: Vec<PathBuf> = validated
                .iter()
                .map(|member| parent.join(member.file_name().unwrap()))
                .collect();
            if !paths.iter().all(|member| candidates.contains(member)) {
                bail!("split group contains hidden or unavailable file");
            }
            let selected_any = paths.iter().any(|member| selected.contains(member));
            if selected_any {
                for member in &paths {
                    consumed.insert(member.clone());
                }
                groups.push(paths);
            }
        }
        for p in candidates {
            if consumed.contains(&p) {
                continue;
            }
            if super::split::manifest_for(&p).is_some() || numbered_volume(&p) {
                continue;
            }
            if selected.contains(&p) {
                groups.push(vec![p]);
            }
        }
        all_dirs.push((input.clone(), output.clone(), dirs));
    }
    groups.sort_by(|a, b| a[0].cmp(&b[0]));
    let mut items = Vec::new();
    let mut snapshots = Vec::new();
    let mut group_ids = Vec::new();
    let mut reserved = HashSet::new();
    let mut conflicts = 0u64;
    let mut moves = 0u64;
    let mut bytes = 0u64;
    let source_keys: HashSet<_> = groups.iter().flatten().map(|p| key(p)).collect();
    let mut rels = HashMap::<PathBuf, PathBuf>::new();
    for (input, output, _) in &all_dirs {
        let members: Vec<PathBuf> = groups
            .iter()
            .flatten()
            .filter(|p| p.starts_with(input))
            .cloned()
            .collect();
        let relative: Vec<PathBuf> = members
            .iter()
            .map(|p| p.strip_prefix(input).unwrap().to_owned())
            .collect();
        let mapped = if o.mode == "smart" {
            super::organize::compact_paths(&relative, o.keep_top)
        } else if o.mode == "flat" {
            relative
                .iter()
                .map(|p| PathBuf::from(p.file_name().unwrap()))
                .collect()
        } else {
            relative
        };
        for (f, r) in members.into_iter().zip(mapped) {
            let relative = if o.keep_top && input != output {
                PathBuf::from(
                    input
                        .file_name()
                        .ok_or_else(|| anyhow!("input root missing name"))?,
                )
                .join(r)
            } else {
                r
            };
            rels.insert(f, relative);
        }
    }
    for (group_id, group) in groups.into_iter().enumerate() {
        let split_group = group.len() > 1;
        let input = roots.iter().find(|(i, _)| group[0].starts_with(i)).unwrap();
        let mut targets: Vec<_> = group.iter().map(|p| input.1.join(&rels[p])).collect();
        let unchanged = group.iter().zip(&targets).all(|(f, t)| f == t);
        let mut clash = false;
        if !unchanged {
            for (from, to) in group.iter().zip(&targets) {
                if to == from
                    || occupied(to)?
                    || reserved.contains(&key(to))
                    || source_keys.contains(&key(to))
                    || group
                        .iter()
                        .zip(&targets)
                        .any(|(f, t)| f != from && key(t) == key(to))
                {
                    clash = true;
                    break;
                }
            }
        }
        // Never treat an existing directory as permission to merge unknown user
        // contents into it. Only pre-existing parents are traversed; files remain
        // create-new and sibling collisions are resolved separately.
        for to in &targets {
            ancestors(to)?;
        }
        let mut status = if unchanged { "unchanged" } else { "move" };
        if clash {
            conflicts += group.len() as u64;
            if o.conflict == "skip" || split_group {
                status = "conflict";
            } else {
                let original = targets.clone();
                let mut found = false;
                for n in 2..10000 {
                    let proposals: Vec<_> = original
                        .iter()
                        .map(|p| renamed(p, n))
                        .collect::<Result<_>>()?;
                    if proposals.iter().all(|p| {
                        !occupied(p).unwrap_or(true)
                            && !reserved.contains(&key(p))
                            && !source_keys.contains(&key(p))
                    }) && proposals
                        .iter()
                        .map(|p| key(p))
                        .collect::<HashSet<_>>()
                        .len()
                        == proposals.len()
                    {
                        targets = proposals;
                        found = true;
                        break;
                    }
                }
                if !found {
                    bail!("cannot allocate group destination");
                }
            }
        }
        for (from, to) in group.into_iter().zip(targets) {
            let s = stamp(&from)?;
            bytes = bytes.saturating_add(if status == "move" { s.len } else { 0 });
            if status == "move" {
                moves += 1;
                reserved.insert(key(&to));
            }
            files.push(from.clone());
            snapshots.push(s);
            group_ids.push(group_id);
            items.push(Item {
                from: from.to_string_lossy().into_owned(),
                to: to.to_string_lossy().into_owned(),
                status: status.into(),
            });
        }
    }
    let mut empty = Vec::new();
    for (input, output, dirs) in all_dirs {
        for dir in dirs {
            if dir == input
                || (!o.clean_empty && !o.keep_top)
                || (!o.clean_empty
                    && !items
                        .iter()
                        .any(|i| i.status == "move" && Path::new(&i.from).starts_with(&dir)))
            {
                continue;
            }
            if !o.clean_empty && fs::read_dir(&dir)?.next().is_none() {
                continue;
            }
            let removable = fs::read_dir(&dir)?.all(|entry| {
                entry.is_ok_and(|e| {
                    let p = e.path();
                    empty.contains(&p)
                        || items
                            .iter()
                            .any(|i| i.status == "move" && Path::new(&i.from) == p)
                })
            });
            if removable
                && (input != output
                    || !items
                        .iter()
                        .any(|i| i.status == "move" && Path::new(&i.to).starts_with(&dir)))
            {
                empty.push(dir);
            }
        }
    }
    Ok(Plan {
        scanned: files.len() as u64,
        moves,
        conflicts,
        empty_dirs: empty.len() as u64,
        bytes,
        items,
        snapshots,
        roots,
        empty,
        group_ids,
    })
}
fn journal_key(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push(".key");
    PathBuf::from(p)
}
fn signature(secret: &[u8], payload: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(secret);
    h.update(payload);
    hex(&h.finalize())
}
fn save(path: &Path, j: &Journal) -> Result<()> {
    ancestors(path)?;
    let secret = fs::read(journal_key(path))?;
    if secret.len() != 32 {
        bail!("invalid journal key");
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("journal missing parent"))?;
    let payload = serde_json::to_vec(j)?;
    let signed = (signature(&secret, &payload), j);
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, &signed)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|e| anyhow!("journal save: {}", e.error))?;
    Ok(())
}
fn load(path: &Path) -> Result<Journal> {
    let path = absolute(path)?;
    ancestors(&path)?;
    let secret = fs::read(journal_key(&path))?;
    if secret.len() != 32 {
        bail!("invalid journal key");
    }
    let raw = fs::read(&path)?;
    if raw.len() > 16 * 1024 * 1024 {
        bail!("journal oversized");
    }
    let (mac, j): (String, Journal) = serde_json::from_slice(&raw)?;
    if mac != signature(&secret, &serde_json::to_vec(&j)?) || j.version != 1 || j.roots.is_empty() {
        bail!("untrusted journal");
    }
    let mut sources = HashSet::new();
    let mut targets = HashSet::new();
    for (input, output) in &j.roots {
        if !input.is_absolute()
            || !output.is_absolute()
            || input != &absolute(input)?
            || output != &absolute(output)?
        {
            bail!("invalid journal root");
        }
        ancestors(input)?;
        ancestors(output)?;
    }
    for r in &j.records {
        if !['P', 'D', 'R'].contains(&r.state)
            || r.from == r.to
            || !j.roots.iter().any(|(i, o)| {
                r.from.starts_with(i) && r.from != *i && r.to.starts_with(o) && r.to != *o
            })
            || !sources.insert(key(&r.from))
            || !targets.insert(key(&r.to))
            || r.stamp.digest.len() != 64
            || !r.stamp.digest.bytes().all(|c| c.is_ascii_hexdigit())
        {
            bail!("invalid journal record");
        }
        ancestors(&r.from)?;
        ancestors(&r.to)?;
    }
    Ok(j)
}
fn ensure_parent(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or_else(|| anyhow!("no parent"))?;
    ancestors(parent)?;
    fs::create_dir_all(parent)?;
    ancestors(parent)
}
/// Cross-volume path copies to an owned sibling temporary, hashes both copies, publishes
/// without clobber, then rechecks the source before removing it. Failed checks keep both.
fn move_one(from: &Path, to: &Path, expected: &Stamp) -> Result<()> {
    ancestors(from)?;
    ancestors(to)?;
    if !same(from, expected) {
        bail!("source changed: {}", from.display());
    }
    if occupied(to)? {
        bail!("destination occupied: {}", to.display());
    }
    ensure_parent(to)?;
    match fs::hard_link(from, to) {
        Ok(()) => {
            if !same(from, expected) || !same(to, expected) {
                bail!("source changed after linking; both retained");
            }
            fs::remove_file(from)?;
            Ok(())
        }
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists && !occupied(to)? => {
            let parent = to.parent().unwrap();
            let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
            let mut src = File::open(from)?;
            std::io::copy(&mut src, &mut temporary)?;
            temporary.as_file().sync_all()?;
            let modified = fs::metadata(from)?.modified()?;
            temporary
                .as_file()
                .set_times(fs::FileTimes::new().set_modified(modified))?;
            if !same(from, expected) || !same(temporary.path(), expected) {
                bail!("copy or source changed; source retained");
            }
            temporary
                .persist_noclobber(to)
                .map_err(|e| anyhow!("publish: {}", e.error))?;
            if !same(from, expected) || !same(to, expected) {
                bail!("source changed after copy; both retained");
            }
            fs::remove_file(from)?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}
/// Journal and key must live outside all source/target roots; prior journals remain undoable
/// until the caller explicitly chooses a new journal path.
pub fn execute(plan: &Plan, journal: &Path, cancel: &AtomicBool) -> Result<Summary> {
    let journal = absolute(journal)?;
    let key_path = journal_key(&journal);
    if plan.roots.is_empty()
        || journal == key_path
        || plan.roots.iter().any(|(i, o)| {
            journal.starts_with(i)
                || journal.starts_with(o)
                || key_path.starts_with(i)
                || key_path.starts_with(o)
        })
    {
        bail!("journal must be outside inputs/outputs");
    }
    ancestors(&journal)?;
    ancestors(&key_path)?;
    let previous = if occupied(&journal)? {
        let old = load(&journal)?;
        if !old.completed || old.records.iter().any(|r| r.state == 'P') {
            bail!("unfinished journal: recover it before executing");
        }
        Some(old)
    } else {
        None
    };
    if previous.is_none() && occupied(&key_path)? {
        bail!("orphan journal key: manual review required");
    }
    if plan.items.len() != plan.snapshots.len() || plan.items.len() != plan.group_ids.len() {
        bail!("invalid plan");
    }
    let mut records = Vec::new();
    let mut source_keys = HashSet::new();
    let mut target_keys = HashSet::new();
    for ((item, s), group) in plan.items.iter().zip(&plan.snapshots).zip(&plan.group_ids) {
        if item.status != "move" {
            continue;
        }
        let from = PathBuf::from(&item.from);
        let to = PathBuf::from(&item.to);
        if from == to
            || !plan
                .roots
                .iter()
                .any(|(i, o)| from.starts_with(i) && from != *i && to.starts_with(o) && to != *o)
            || !source_keys.insert(key(&from))
            || !target_keys.insert(key(&to))
        {
            bail!("invalid plan path");
        }
        if !same(&from, s) || occupied(&to)? {
            bail!("stale preview; run preview again");
        }
        ancestors(&from)?;
        ancestors(&to)?;
        records.push(Record {
            from,
            to,
            stamp: s.clone(),
            state: 'P',
            group: *group,
        });
    }
    let mut summary = Summary {
        skipped: (plan.items.len() - records.len()) as u64,
        ..Summary::default()
    };
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled before execution");
    }
    ensure_parent(&journal)?;
    if previous.is_none() {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random)?;
        let mut keyfile = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&key_path)?;
        keyfile.write_all(&random)?;
        keyfile.sync_all()?;
    }
    let mut state = Journal {
        version: 1,
        roots: plan.roots.clone(),
        records,
        completed: false,
    };
    // The key is only an integrity seal against accidental/tampered journal bytes:
    // the caller must place BOTH files in an app-owned protected directory. A user
    // writable directory permits replacing both and is never an authorization source.
    save(&journal, &state)?;
    let mut idx = 0;
    while idx < state.records.len() {
        if cancel.load(Ordering::Relaxed) {
            summary.errors.push("cancelled: use recover or undo".into());
            break;
        }
        let start = idx;
        let group = state.records[idx].group;
        while idx < state.records.len() && state.records[idx].group == group {
            idx += 1;
        }
        let mut failed = false;
        for n in start..idx {
            let r = &state.records[n];
            match move_one(&r.from, &r.to, &r.stamp) {
                Ok(()) => {
                    state.records[n].state = 'D';
                    summary.moved += 1;
                }
                Err(e) => {
                    failed = true;
                    summary.skipped += 1;
                    summary.errors.push(e.to_string());
                    if occupied(&state.records[n].from)? && !occupied(&state.records[n].to)? {
                        state.records[n].state = 'R';
                    }
                }
            }
            if let Err(e) = save(&journal, &state) {
                summary
                    .errors
                    .push(format!("journal update failed; use recover: {e}"));
                return Ok(summary);
            }
            if failed {
                break;
            }
        }
        if failed && idx - start > 1 {
            // Do not leave a partially moved split set. Reverse only entries that
            // still match their exact snapshot; otherwise retain both for recovery.
            for n in (start..idx).rev() {
                let r = state.records[n].clone();
                if r.state != 'D' {
                    continue;
                }
                match move_one(&r.to, &r.from, &r.stamp) {
                    Ok(()) => {
                        state.records[n].state = 'R';
                        summary.moved -= 1;
                        save(&journal, &state)?;
                    }
                    Err(e) => summary
                        .errors
                        .push(format!("split-group rollback blocked: {e}")),
                }
            }
        }
        if failed {
            summary.skipped += (state.records[start..idx]
                .iter()
                .filter(|r| r.state == 'P')
                .count()) as u64;
        }
    }
    if summary.errors.is_empty() {
        for dir in &plan.empty {
            if plan
                .roots
                .iter()
                .any(|(i, _)| dir.starts_with(i) && dir != i)
                && ancestors(dir).is_ok()
                && fs::remove_dir(dir).is_ok()
            {
                summary.removed += 1;
            }
        }
        state.completed = true;
        save(&journal, &state)?;
    }
    Ok(summary)
}
/// Undo and interrupted recovery are intentionally the same conservative operation.
pub fn recover(journal: &Path) -> Result<Summary> {
    let path = absolute(journal)?;
    let mut state = load(&path)?;
    let mut summary = Summary::default();
    for idx in (0..state.records.len()).rev() {
        let r = state.records[idx].clone();
        if r.state == 'R' {
            summary.skipped += 1;
            continue;
        }
        if occupied(&r.from)? {
            if r.state == 'P' && !occupied(&r.to)? {
                state.records[idx].state = 'R';
                summary.skipped += 1;
                save(&path, &state)?;
                continue;
            }
            summary.skipped += 1;
            summary.errors.push(format!(
                "source occupied; manual review: {}",
                r.from.display()
            ));
            continue;
        }
        if !same(&r.to, &r.stamp) {
            summary.skipped += 1;
            summary.errors.push(format!(
                "destination changed or missing: {}",
                r.to.display()
            ));
            continue;
        }
        match move_one(&r.to, &r.from, &r.stamp) {
            Ok(()) => {
                state.records[idx].state = 'R';
                summary.moved += 1;
                save(&path, &state)?;
            }
            Err(e) => {
                summary.skipped += 1;
                summary.errors.push(e.to_string());
            }
        }
    }
    if summary.errors.is_empty() {
        state.completed = true;
        save(&path, &state)?;
    }
    Ok(summary)
}
pub fn undo(journal: &Path) -> Result<Summary> {
    recover(journal)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(input: &Path, output: &Path) -> Options {
        Options {
            rows: vec![Row {
                input: input.to_string_lossy().into(),
                output: output.to_string_lossy().into(),
            }],
            mode: "move".into(),
            keep_top: false,
            clean_empty: false,
            conflict: "rename".into(),
            filter: "all".into(),
            include: vec![],
            exclude: vec![],
        }
    }
    #[test]
    fn preview_collision_filter_and_undo() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let out = d.path().join("out");
        fs::create_dir_all(input.join("A")).unwrap();
        fs::create_dir_all(out.join("A")).unwrap();
        fs::write(input.join("A/a.jpg"), b"new").unwrap();
        fs::write(input.join("A/b.txt"), b"text").unwrap();
        fs::write(out.join("A/a.jpg"), b"owned").unwrap();
        let mut o = options(&input, &out);
        o.filter = "image".into();
        let p = preview(&o).unwrap();
        assert_eq!(p.scanned, 1);
        assert_eq!(p.conflicts, 1);
        let to = PathBuf::from(&p.items[0].to);
        assert_ne!(to, out.join("A/a.jpg"));
        let journal = d.path().join("journal");
        assert_eq!(
            execute(&p, &journal, &AtomicBool::new(false))
                .unwrap()
                .moved,
            1
        );
        assert_eq!(fs::read(out.join("A/a.jpg")).unwrap(), b"owned");
        assert_eq!(undo(&journal).unwrap().moved, 1);
        assert_eq!(fs::read(input.join("A/a.jpg")).unwrap(), b"new");
        assert!(!to.exists());
    }
    #[test]
    fn stale_and_tampered_journal_refused() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let out = d.path().join("out");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("a"), b"old").unwrap();
        let p = preview(&options(&input, &out)).unwrap();
        fs::write(input.join("a"), b"changed").unwrap();
        let journal = d.path().join("journal");
        assert!(execute(&p, &journal, &AtomicBool::new(false)).is_err());
        let fresh = preview(&options(&input, &out)).unwrap();
        execute(&fresh, &journal, &AtomicBool::new(false)).unwrap();
        fs::write(&journal, b"forged").unwrap();
        assert!(undo(&journal).is_err());
    }
    #[test]
    fn cancel_and_edited_destination_preserve_data() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let out = d.path().join("out");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("a"), b"old").unwrap();
        let p = preview(&options(&input, &out)).unwrap();
        let journal = d.path().join("journal");
        assert!(execute(&p, &journal, &AtomicBool::new(true)).is_err());
        assert!(input.join("a").exists());
        assert!(!journal.exists());
        let p = preview(&options(&input, &out)).unwrap();
        execute(&p, &journal, &AtomicBool::new(false)).unwrap();
        fs::write(out.join("a"), b"new owner contents").unwrap();
        let undone = undo(&journal).unwrap();
        assert_eq!(undone.moved, 0);
        assert!(!undone.errors.is_empty());
        assert_eq!(fs::read(out.join("a")).unwrap(), b"new owner contents");
        assert!(!input.join("a").exists());
    }
    /// Set QE_TEST_VOLUME_A and QE_TEST_VOLUME_B to writable directories on distinct
    /// volumes. This test creates only private temporary children beneath them.
    #[test]
    #[ignore]
    fn cross_volume_verified_move_and_undo() {
        let a = std::env::var("QE_TEST_VOLUME_A")
            .expect("set QE_TEST_VOLUME_A to a writable temp parent");
        let b = std::env::var("QE_TEST_VOLUME_B")
            .expect("set QE_TEST_VOLUME_B to another volume's writable temp parent");
        let one = tempfile::tempdir_in(a).unwrap();
        let two = tempfile::tempdir_in(b).unwrap();
        let input = one.path().join("in");
        fs::create_dir(&input).unwrap();
        let out = two.path().join("out");
        let content = vec![13u8; 131_073];
        fs::write(input.join("a.bin"), &content).unwrap();
        let plan = preview(&options(&input, &out)).unwrap();
        let journal = one.path().join("journal");
        assert_eq!(
            execute(&plan, &journal, &AtomicBool::new(false))
                .unwrap()
                .moved,
            1
        );
        assert_eq!(fs::read(out.join("a.bin")).unwrap(), content);
        assert!(!input.join("a.bin").exists());
        assert_eq!(undo(&journal).unwrap().moved, 1);
        assert_eq!(fs::read(input.join("a.bin")).unwrap(), content);
    }
    #[test]
    fn keep_top_places_source_root_under_output() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("album");
        let out = d.path().join("output");
        fs::create_dir_all(input.join("nested")).unwrap();
        fs::write(input.join("nested/a.jpg"), b"image").unwrap();
        fs::write(input.join("nested/.hidden"), b"untouched").unwrap();
        let mut o = options(&input, &out);
        o.keep_top = true;
        o.mode = "move".into();
        let p = preview(&o).unwrap();
        assert_eq!(
            Path::new(&p.items[0].to),
            out.join("album").join("nested").join("a.jpg")
        );
        let journal = d.path().join("journal");
        execute(&p, &journal, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            fs::read(input.join("nested/.hidden")).unwrap(),
            b"untouched"
        );
        assert!(input.is_dir());
    }
    #[test]
    fn marked_results_are_scanned_and_roots_stay_intact() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let out = d.path().join("out");
        fs::create_dir_all(input.join("results/deep")).unwrap();
        fs::write(input.join("results/.quickextract-result"), b"").unwrap();
        fs::write(input.join("results/deep/inside.jpg"), b"jpg").unwrap();
        let mut o = options(&input, &out);
        o.mode = "flat".into();
        let p = preview(&o).unwrap();
        assert_eq!(p.scanned, 1);
        assert_eq!(p.empty_dirs, 0);
        let journal = d.path().join("journal");
        assert_eq!(
            execute(&p, &journal, &AtomicBool::new(false))
                .unwrap()
                .moved,
            1
        );
        assert!(input.join("results/deep").is_dir());
        assert!(input.join("results/.quickextract-result").exists());
    }
    #[test]
    fn second_execution_undoes_only_latest() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let out = d.path().join("out");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("first"), b"one").unwrap();
        let journal = d.path().join("journal");
        let first = preview(&options(&input, &out)).unwrap();
        execute(&first, &journal, &AtomicBool::new(false)).unwrap();
        fs::write(input.join("second"), b"two").unwrap();
        let second = preview(&options(&input, &out)).unwrap();
        assert_eq!(second.moves, 1);
        assert_eq!(
            execute(&second, &journal, &AtomicBool::new(false))
                .unwrap()
                .moved,
            1
        );
        assert_eq!(undo(&journal).unwrap().moved, 1);
        assert!(out.join("first").exists());
        assert!(input.join("second").exists());
    }
    #[test]
    fn unfinished_journal_requires_recovery() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let out = d.path().join("out");
        fs::create_dir(&input).unwrap();
        fs::create_dir(&out).unwrap();
        fs::write(input.join("first"), b"1").unwrap();
        fs::write(input.join("second"), b"2").unwrap();
        let p = preview(&options(&input, &out)).unwrap();
        fs::write(out.join("second"), b"other").unwrap();
        let journal = d.path().join("journal");
        let result = execute(&p, &journal, &AtomicBool::new(false));
        assert!(result.is_err());
        fs::remove_file(out.join("second")).unwrap();
        let p = preview(&options(&input, &out)).unwrap();
        execute(&p, &journal, &AtomicBool::new(false)).unwrap();
        fs::write(input.join("third"), b"3").unwrap();
        let p = preview(&options(&input, &out)).unwrap();
        assert_eq!(execute(&p, &journal, &AtomicBool::new(true)).is_err(), true);
        assert_eq!(undo(&journal).unwrap().moved, 2);
    }
    #[test]
    fn split_group_skips_together_on_conflict() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("in");
        let out = d.path().join("out");
        fs::create_dir(&input).unwrap();
        fs::create_dir(&out).unwrap();
        let archive = input.join("data.zip");
        fs::write(&archive, vec![3u8; 1024 * 1024 + 3]).unwrap();
        let parts = super::super::split::write_parts(&archive, 1024 * 1024).unwrap();
        fs::write(out.join(parts[0].file_name().unwrap()), b"user").unwrap();
        let mut o = options(&input, &out);
        o.conflict = "rename".into();
        let p = preview(&o).unwrap();
        assert_eq!(p.conflicts, parts.len() as u64);
        assert!(p
            .items
            .iter()
            .filter(|i| i.from.ends_with("qesplit.json")
                || i.from.ends_with(".001")
                || i.from.ends_with(".002"))
            .all(|i| i.status == "conflict"));
    }
}
