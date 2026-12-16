//! Conservative directory organization. Previews never write; execution journals each move.
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub input: String,
    pub output: String,
    pub mode: String,
    pub keep_top: bool,
    pub clean_empty: bool,
    pub conflict: String,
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
    pub items: Vec<Item>,
    #[serde(skip)]
    input: PathBuf,
    #[serde(skip)]
    output: PathBuf,
    #[serde(skip)]
    empty: Vec<PathBuf>,
    #[serde(skip)]
    snapshots: Vec<Stamp>,
    #[serde(skip)]
    clean_empty: bool,
}
#[derive(Debug, Clone, Serialize, Default)]
pub struct Summary {
    pub moved: u64,
    pub removed: u64,
    pub skipped: u64,
    pub errors: Vec<String>,
}
#[derive(Debug, Clone)]
struct Stamp {
    len: u64,
    modified: u128,
}
fn stamp(path: &Path) -> Result<Stamp> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || is_link(&m) {
        return Err(anyhow!("not a regular file: {}", path.display()));
    }
    Ok(Stamp {
        len: m.len(),
        modified: m.modified()?.duration_since(UNIX_EPOCH)?.as_nanos(),
    })
}
fn same_stamp(path: &Path, expected: &Stamp) -> bool {
    stamp(path)
        .map(|s| s.len == expected.len && s.modified == expected.modified)
        .unwrap_or(false)
}
fn is_link(m: &fs::Metadata) -> bool {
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
fn hidden(path: &Path, metadata: &fs::Metadata) -> bool {
    if path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.starts_with('.'))
        .unwrap_or(true)
    {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x2 != 0 {
            return true;
        }
    }
    false
}
fn absolute(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(anyhow!("empty path"));
    }
    let full = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut out = PathBuf::new();
    for part in full.components() {
        match part {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(part.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(anyhow!("path escapes root"));
                }
            }
            Component::Normal(p) => out.push(p),
        }
    }
    Ok(out)
}
fn check_ancestors(path: &Path) -> Result<()> {
    for p in path.ancestors() {
        match fs::symlink_metadata(p) {
            Ok(m) if is_link(&m) => return Err(anyhow!("link or reparse point: {}", p.display())),
            Ok(m) if p != path && !m.is_dir() => {
                return Err(anyhow!("non-directory ancestor: {}", p.display()))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Compact unary directory chains while preserving the first component when requested.
/// This function is pure and keeps input ordering; collision handling belongs to preview.
pub fn compact_paths(files: &[PathBuf], keep_top: bool) -> Vec<PathBuf> {
    let split: Vec<Vec<_>> = files
        .iter()
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_os_string()),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let mut children: HashMap<Vec<std::ffi::OsString>, HashSet<std::ffi::OsString>> =
        HashMap::new();
    for parts in &split {
        // Files count as children too: A/1.jpg beside A/B/2.jpg means A is a branch.
        for i in 0..parts.len() {
            children
                .entry(parts[..i].to_vec())
                .or_default()
                .insert(parts[i].clone());
        }
    }
    split
        .into_iter()
        .map(|parts| {
            let mut result = PathBuf::new();
            for i in 0..parts.len() {
                let parent_branches = children
                    .get(&parts[..i].to_vec())
                    .map_or(false, |c| c.len() > 1);
                if i == parts.len() - 1 || (keep_top && i == 0) || parent_branches {
                    result.push(&parts[i]);
                }
            }
            result
        })
        .collect()
}
fn file_name(path: &Path) -> Result<&std::ffi::OsStr> {
    path.file_name().ok_or_else(|| anyhow!("missing filename"))
}
fn renamed(path: &Path, index: usize) -> Result<PathBuf> {
    let stem = path
        .file_stem()
        .unwrap_or(file_name(path)?)
        .to_string_lossy();
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    Ok(path.with_file_name(format!("{stem} ({index}){ext}")))
}
/// Read-only plan. Hidden files, marker directories and links are never traversed.
pub fn preview(options: &Options) -> Result<Plan> {
    if !["smart", "flat", "empty"].contains(&options.mode.as_str()) {
        return Err(anyhow!("invalid mode"));
    }
    if !["skip", "rename"].contains(&options.conflict.as_str()) {
        return Err(anyhow!("invalid conflict mode"));
    }
    let input = absolute(Path::new(&options.input))?;
    let output = absolute(Path::new(&options.output))?;
    check_ancestors(&input)?;
    check_ancestors(&output)?;
    if !input.is_dir() {
        return Err(anyhow!("input is not a directory"));
    }
    if output != input && (output.starts_with(&input) || input.starts_with(&output)) {
        return Err(anyhow!("input and output must not overlap"));
    }
    if output.exists() && !output.is_dir() {
        return Err(anyhow!("output is not a directory"));
    }
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in WalkDir::new(&input)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let m = match fs::symlink_metadata(e.path()) {
                Ok(m) => m,
                Err(_) => return true,
            };
            !is_link(&m) && !hidden(e.path(), &m) && !e.path().join(".quickextract-result").exists()
        })
    {
        let entry = entry?;
        let path = entry.path();
        if path == input {
            continue;
        }
        let m = fs::symlink_metadata(path)?;
        if m.is_dir() {
            dirs.push(path.to_owned());
        } else if m.is_file() {
            files.push(path.to_owned());
        }
    }
    files.sort();
    dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    let rel: Vec<PathBuf> = files
        .iter()
        .map(|p| p.strip_prefix(&input).unwrap().to_owned())
        .collect();
    let targets = match options.mode.as_str() {
        "smart" => compact_paths(&rel, options.keep_top),
        "flat" => rel
            .iter()
            .map(|p| PathBuf::from(p.file_name().unwrap()))
            .collect(),
        _ => rel.clone(),
    };
    let mut items = Vec::new();
    let mut snapshots = Vec::new();
    let mut reserved = HashSet::new();
    let source_keys: HashSet<String> = files.iter().map(|p| key(p)).collect();
    let mut conflicts = 0;
    let mut moves = 0;
    for (from, rel) in files.iter().zip(targets.iter()) {
        let mut to = if options.mode == "empty" {
            from.clone()
        } else {
            output.join(rel)
        };
        let mut status = "move".to_owned();
        if to == *from {
            status = "unchanged".into();
        } else {
            let conflict = to.exists() || reserved.contains(&key(&to));
            if conflict {
                conflicts += 1;
                if options.conflict == "skip" {
                    status = "conflict".into();
                } else {
                    let mut allocated = false;
                    for index in 2..10000 {
                        let next = renamed(&to, index)?;
                        if !next.exists()
                            && !reserved.contains(&key(&next))
                            && !source_keys.contains(&key(&next))
                        {
                            to = next;
                            allocated = true;
                            break;
                        }
                    }
                    if !allocated {
                        return Err(anyhow!("cannot allocate unique destination"));
                    }
                }
            }
            // A file in the input set must not be overwritten even if another file is moving away.
            if status == "move" && source_keys.contains(&key(&to)) {
                status = "conflict".into();
                conflicts += 1;
            }
        }
        if status == "move" {
            moves += 1;
            reserved.insert(key(&to));
        }
        snapshots.push(stamp(from)?);
        items.push(Item {
            from: from.to_string_lossy().into_owned(),
            to: to.to_string_lossy().into_owned(),
            status,
        });
    }
    let moving: HashSet<String> = items
        .iter()
        .filter(|i| i.status == "move")
        .map(|i| key(Path::new(&i.from)))
        .collect();
    let mut retained: HashSet<PathBuf> = files
        .iter()
        .filter(|p| !moving.contains(&key(p)))
        .flat_map(|p| {
            p.ancestors()
                .skip(1)
                .take_while(|d| *d != input)
                .map(Path::to_owned)
        })
        .collect();
    let mut vacated: HashSet<PathBuf> = HashSet::new();
    for item in items.iter().filter(|i| i.status == "move") {
        for parent in Path::new(&item.from)
            .ancestors()
            .skip(1)
            .take_while(|p| *p != input)
        {
            vacated.insert(parent.to_owned());
        }
        if output == input {
            for parent in Path::new(&item.to)
                .ancestors()
                .skip(1)
                .take_while(|p| *p != input)
            {
                retained.insert(parent.to_owned());
            }
        }
    }
    let original_empty: HashSet<PathBuf> = dirs
        .iter()
        .filter(|p| {
            fs::read_dir(p)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    // Compute bottom-up actual emptiness, including hidden and linked children that
    // were intentionally excluded from the file scan. Never speculate about them.
    let mut candidates: HashSet<PathBuf> = dirs
        .iter()
        .filter(|d| {
            !retained.contains(*d)
                && ((options.clean_empty || options.mode == "empty")
                    || (!original_empty.contains(*d) && vacated.contains(*d)))
        })
        .cloned()
        .collect();
    for dir in &dirs {
        if !candidates.contains(dir) {
            continue;
        }
        let removable = fs::read_dir(dir)?.all(|child| match child {
            Ok(child) => {
                let path = child.path();
                moving.contains(&key(&path)) || candidates.contains(&path)
            }
            Err(_) => false,
        });
        if !removable {
            candidates.remove(dir);
        }
    }
    // Only delete truly empty directories, deepest first; never recursively delete.
    let empty: Vec<PathBuf> = dirs
        .into_iter()
        .filter(|d| candidates.contains(d))
        .collect();
    let empty_dirs = empty.len() as u64;
    Ok(Plan {
        scanned: files.len() as u64,
        moves,
        conflicts,
        empty_dirs,
        items,
        input,
        output,
        empty,
        snapshots,
        clean_empty: true,
    })
}
fn hex(s: &str) -> String {
    s.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Result<String> {
    if s.len() % 2 != 0 {
        return Err(anyhow!("invalid journal encoding"));
    }
    let bytes: Result<Vec<u8>> = s
        .as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c)?, 16).map_err(Into::into))
        .collect();
    Ok(String::from_utf8(bytes?)?)
}
#[derive(Clone)]
struct Record {
    from: String,
    to: String,
    stamp: Stamp,
    state: char,
}
fn store(path: &Path, records: &[Record]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("journal has no parent"))?;
    check_ancestors(path)?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    writeln!(temp, "quickextract-organize-v1")?;
    for r in records {
        writeln!(
            temp,
            "{}\t{}\t{}\t{}\t{}",
            hex(&r.from),
            hex(&r.to),
            r.stamp.len,
            r.stamp.modified,
            r.state
        )?;
    }
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|e| anyhow!("journal update: {}", e.error))?;
    Ok(())
}
fn load(path: &Path) -> Result<Vec<Record>> {
    check_ancestors(path)?;
    let text = fs::read_to_string(path)?;
    let mut lines = text.lines();
    if lines.next() != Some("quickextract-organize-v1") {
        return Err(anyhow!("invalid journal"));
    }
    let mut records: Vec<Record> = Vec::new();
    for line in lines {
        if line == "FINISHED" {
            continue;
        }
        if let Some(index) = line.strip_prefix("SKIPPED\t") {
            records
                .get_mut(index.parse::<usize>()?)
                .ok_or_else(|| anyhow!("invalid journal index"))?
                .state = 'R';
            continue;
        }
        if let Some(index) = line.strip_prefix("DONE\t") {
            records
                .get_mut(index.parse::<usize>()?)
                .ok_or_else(|| anyhow!("invalid journal index"))?
                .state = 'D';
            continue;
        }
        if let Some(index) = line.strip_prefix("RESTORED\t") {
            records
                .get_mut(index.parse::<usize>()?)
                .ok_or_else(|| anyhow!("invalid journal index"))?
                .state = 'R';
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 5 {
            return Err(anyhow!("invalid journal entry"));
        }
        let state = fields[4]
            .chars()
            .next()
            .ok_or_else(|| anyhow!("invalid journal state"))?;
        if !['P', 'D', 'R'].contains(&state) || fields[4].len() != 1 {
            return Err(anyhow!("invalid journal state"));
        }
        records.push(Record {
            from: unhex(fields[0])?,
            to: unhex(fields[1])?,
            stamp: Stamp {
                len: fields[2].parse()?,
                modified: fields[3].parse()?,
            },
            state,
        });
    }
    Ok(records)
}
fn append_event(path: &Path, event: &str) -> Result<()> {
    let mut journal = OpenOptions::new().append(true).open(path)?;
    writeln!(journal, "{event}")?;
    journal.sync_all()?;
    Ok(())
}
fn finished(path: &Path) -> Result<bool> {
    Ok(fs::read_to_string(path)?.lines().last() == Some("FINISHED"))
}
fn move_file(from: &Path, to: &Path, expected: &Stamp) -> Result<()> {
    check_ancestors(from)?;
    check_ancestors(to)?;
    if !same_stamp(from, expected) {
        return Err(anyhow!("source changed: {}", from.display()));
    }
    if to.exists() {
        return Err(anyhow!("destination exists: {}", to.display()));
    }
    let parent = to
        .parent()
        .ok_or_else(|| anyhow!("destination has no parent"))?;
    fs::create_dir_all(parent)?;
    check_ancestors(to)?;
    // Atomic create-new semantics: unlike Windows rename, hard_link never replaces an
    // existing destination. A copy fallback covers cross-volume or unsupported links.
    match fs::hard_link(from, to) {
        Ok(()) => {
            if !same_stamp(from, expected) {
                let _ = fs::remove_file(to);
                return Err(anyhow!("source changed during move"));
            }
            fs::remove_file(from)?;
            Ok(())
        }
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists && !to.exists() => {
            // Cross-volume: copy into destination volume, verify, then delete unchanged source.
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            let mut src = File::open(from)?;
            std::io::copy(&mut src, &mut tmp)?;
            tmp.as_file().sync_all()?;
            let original_modified = fs::metadata(from)?.modified()?;
            tmp.as_file()
                .set_times(fs::FileTimes::new().set_modified(original_modified))?;
            if tmp.as_file().metadata()?.len() != expected.len || !same_stamp(from, expected) {
                return Err(anyhow!("source changed during copy"));
            }
            tmp.persist_noclobber(to)
                .map_err(|e| anyhow!("publish copy: {}", e.error))?;
            if !same_stamp(from, expected) || !same_stamp(to, expected) {
                // Keep both files intact for manual resolution if the copy is inconsistent.
                return Err(anyhow!("copied file or source changed before deletion"));
            }
            fs::remove_file(from)?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}
/// Execute only against an unchanged preview. Journal is created before the first move.
pub fn execute(plan: &Plan, journal: &Path) -> Result<Summary> {
    let journal = absolute(journal)?;
    if journal.exists() {
        if !finished(&journal)? {
            return Err(anyhow!(
                "unfinished journal exists: recover it before executing"
            ));
        }
        let records = load(&journal)?;
        if records.iter().any(|r| r.state == 'P') {
            return Err(anyhow!(
                "unfinished journal exists: recover it before executing"
            ));
        }
    }
    if journal.starts_with(&plan.input) || journal.starts_with(&plan.output) {
        return Err(anyhow!("journal must be outside input and output"));
    }
    check_ancestors(&plan.input)?;
    check_ancestors(&plan.output)?;
    let mut summary = Summary::default();
    let mut records = Vec::new();
    for (item, expected) in plan.items.iter().zip(&plan.snapshots) {
        if item.status != "move" {
            summary.skipped += 1;
            continue;
        }
        let from = Path::new(&item.from);
        let to = Path::new(&item.to);
        if !from.starts_with(&plan.input) || !to.starts_with(&plan.output) || from == to {
            return Err(anyhow!("plan path escapes root"));
        }
        if !same_stamp(from, expected) || to.exists() {
            return Err(anyhow!("preview is stale; run preview again"));
        }
        check_ancestors(from)?;
        check_ancestors(to)?;
        records.push(Record {
            from: item.from.clone(),
            to: item.to.clone(),
            stamp: expected.clone(),
            state: 'P',
        });
    }
    store(&journal, &records)?;
    for index in 0..records.len() {
        let r = records[index].clone();
        match move_file(Path::new(&r.from), Path::new(&r.to), &r.stamp) {
            Ok(()) => {
                records[index].state = 'D';
                summary.moved += 1;
                if let Err(e) = append_event(&journal, &format!("DONE\t{index}")) {
                    summary.errors.push(e.to_string());
                    return Ok(summary);
                }
            }
            Err(e) => {
                summary.skipped += 1;
                summary.errors.push(e.to_string());
                if !Path::new(&r.to).exists() && Path::new(&r.from).exists() {
                    records[index].state = 'R';
                    append_event(&journal, &format!("SKIPPED\t{index}"))?;
                }
            }
        }
    }
    if plan.clean_empty {
        for dir in &plan.empty {
            if !dir.starts_with(&plan.input) || *dir == plan.input {
                continue;
            }
            if check_ancestors(dir).is_ok() && fs::remove_dir(dir).is_ok() {
                summary.removed += 1;
            }
        }
    }
    if summary.errors.is_empty() {
        append_event(&journal, "FINISHED")?;
    }
    Ok(summary)
}
/// Reverse completed moves in reverse order; modified destinations are left untouched.
pub fn recover(journal: &Path) -> Result<Summary> {
    let journal = absolute(journal)?;
    let mut records = load(&journal)?;
    let mut summary = Summary::default();
    for index in (0..records.len()).rev() {
        let r = records[index].clone();
        if r.state == 'R' {
            summary.skipped += 1;
            continue;
        }
        let from = Path::new(&r.from);
        let to = Path::new(&r.to);
        if from.exists() || !to.exists() {
            if r.state == 'P' && from.exists() && !to.exists() {
                records[index].state = 'R';
                summary.skipped += 1;
                append_event(&journal, &format!("RESTORED\t{index}"))?;
                continue;
            }
            summary.skipped += 1;
            summary.errors.push(format!(
                "cannot restore {}: source or destination changed",
                r.from
            ));
            continue;
        }
        if !same_stamp(to, &r.stamp) {
            summary.skipped += 1;
            summary
                .errors
                .push(format!("destination changed: {}", r.to));
            continue;
        }
        match move_file(to, from, &r.stamp) {
            Ok(()) => {
                records[index].state = 'R';
                summary.moved += 1;
                append_event(&journal, &format!("RESTORED\t{index}"))?;
            }
            Err(e) => {
                summary.skipped += 1;
                summary.errors.push(e.to_string());
            }
        }
    }
    if summary.errors.is_empty() && records.iter().all(|r| r.state == 'R') {
        append_event(&journal, "FINISHED")?;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_keeps_first_directory() {
        let input = vec![PathBuf::from("A/B/C/1.jpg")];
        assert_eq!(compact_paths(&input, true), vec![PathBuf::from("A/1.jpg")]);
        assert_eq!(compact_paths(&input, false), vec![PathBuf::from("1.jpg")]);
    }
    #[test]
    fn compact_multiple_images_without_retaining_last_unary_directory() {
        let files = vec![PathBuf::from("A/B/C/1.jpg"), PathBuf::from("A/B/C/2.jpg")];
        assert_eq!(
            compact_paths(&files, true),
            vec![PathBuf::from("A/1.jpg"), PathBuf::from("A/2.jpg")]
        );
        assert_eq!(
            compact_paths(&files, false),
            vec![PathBuf::from("1.jpg"), PathBuf::from("2.jpg")]
        );
    }
    #[test]
    fn compact_preserves_real_classification_forks() {
        let files = vec![
            PathBuf::from("A/B/C/章一/1.jpg"),
            PathBuf::from("A/B/C/章二/2.jpg"),
        ];
        assert_eq!(
            compact_paths(&files, true),
            vec![PathBuf::from("A/章一/1.jpg"), PathBuf::from("A/章二/2.jpg")]
        );
        let mixed = vec![
            PathBuf::from("A/B/C/intro.jpg"),
            PathBuf::from("A/B/C/章一/1.jpg"),
        ];
        assert_eq!(
            compact_paths(&mixed, true),
            vec![PathBuf::from("A/intro.jpg"), PathBuf::from("A/章一/1.jpg")]
        );
    }
    #[test]
    fn preview_move_and_restore() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("input");
        fs::create_dir_all(input.join("A/B/C")).unwrap();
        fs::write(input.join("A/B/C/1.jpg"), b"photo").unwrap();
        let options = Options {
            input: input.to_string_lossy().into(),
            output: input.to_string_lossy().into(),
            mode: "smart".into(),
            keep_top: true,
            clean_empty: true,
            conflict: "rename".into(),
        };
        let plan = preview(&options).unwrap();
        assert_eq!(plan.moves, 1);
        assert_eq!(Path::new(&plan.items[0].to), input.join("A/1.jpg"));
        let journal = root.path().join("journal");
        let summary = execute(&plan, &journal).unwrap();
        assert_eq!(summary.moved, 1);
        assert!(input.join("A/1.jpg").exists());
        assert_eq!(recover(&journal).unwrap().moved, 1);
        assert!(input.join("A/B/C/1.jpg").exists());
    }
    #[test]
    fn repeats_after_finished_journal_and_removes_only_vacated_dirs() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("input");
        fs::create_dir_all(input.join("A/B/C")).unwrap();
        fs::create_dir_all(input.join("untouched_empty")).unwrap();
        fs::write(input.join("A/B/C/1.jpg"), b"photo").unwrap();
        let options = Options {
            input: input.to_string_lossy().into(),
            output: input.to_string_lossy().into(),
            mode: "smart".into(),
            keep_top: true,
            clean_empty: false,
            conflict: "skip".into(),
        };
        let plan = preview(&options).unwrap();
        assert_eq!(plan.empty_dirs, 2);
        let journal = root.path().join("journal");
        let summary = execute(&plan, &journal).unwrap();
        assert_eq!(summary.removed, 2);
        assert!(input.join("untouched_empty").is_dir());
        let second = preview(&options).unwrap();
        let again = execute(&second, &journal).unwrap();
        assert_eq!(again.moved, 0);
        assert_eq!(recover(&journal).unwrap().moved, 0);
    }
    #[test]
    fn stale_preview_refuses_move() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("in");
        fs::create_dir_all(input.join("A/B")).unwrap();
        fs::write(input.join("A/B/x"), b"old").unwrap();
        let o = Options {
            input: input.to_string_lossy().into(),
            output: root.path().join("out").to_string_lossy().into(),
            mode: "flat".into(),
            keep_top: false,
            clean_empty: false,
            conflict: "skip".into(),
        };
        let plan = preview(&o).unwrap();
        fs::write(input.join("A/B/x"), b"changed").unwrap();
        assert!(execute(&plan, &root.path().join("journal")).is_err());
    }
    #[test]
    fn collision_and_empty_mode() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("in");
        fs::create_dir_all(input.join("A")).unwrap();
        fs::create_dir_all(input.join("B")).unwrap();
        fs::write(input.join("A/x"), b"one").unwrap();
        fs::write(input.join("B/x"), b"two").unwrap();
        let mut o = Options {
            input: input.to_string_lossy().into(),
            output: root.path().join("out").to_string_lossy().into(),
            mode: "flat".into(),
            keep_top: false,
            clean_empty: false,
            conflict: "rename".into(),
        };
        let plan = preview(&o).unwrap();
        assert_eq!(plan.moves, 2);
        assert_eq!(plan.conflicts, 1);
        o.mode = "empty".into();
        o.output = o.input.clone();
        o.clean_empty = true;
        assert_eq!(preview(&o).unwrap().moves, 0);
    }
}
