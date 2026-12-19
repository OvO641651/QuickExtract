//! Discover volume sets using only the explicitly supplied files.
use crate::split;
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, HashSet}, fs::File, io::{Read, Seek, SeekFrom}, path::{Path, PathBuf}};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind { SevenZip, Zip, Rar, SplitZip, Unknown }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub indices: Vec<usize>,
    pub parts: Vec<usize>,
    pub name: String,
    pub parent: PathBuf,
    pub kind: Kind,
    pub error: Option<(&'static str, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role { Part(usize), End, Manifest }
#[derive(Debug, Clone)]
struct Entry { index: usize, physical: PathBuf, logical: PathBuf, name: String, key: String, role: Role, kind: Kind }

fn magic(path: &Path) -> Kind {
    let Ok(mut file) = File::open(path) else { return Kind::Unknown };
    let mut head = [0u8; 8]; let Ok(len) = file.read(&mut head) else { return Kind::Unknown };
    if len >= 6 && head[..6] == [0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c] { Kind::SevenZip }
    else if len >= 4 && [b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08"].iter().any(|m| head[..4] == m[..]) { Kind::Zip }
    else if len >= 7 && head[..7] == *b"Rar!\x1a\x07\x00" { Kind::Rar }
    else if len >= 8 && head == *b"Rar!\x1a\x07\x01\x00" { Kind::Rar }
    else { Kind::Unknown }
}

pub(crate) fn logical_name(name: &str) -> String {
    let mut name = name.to_owned();
    // Trim only a known post-extension annotation; never rewrite a physical path.
    for suffix in ["删除", "去掉", "删"] {
        if let Some(prefix) = name.strip_suffix(suffix) {
            if prefix.rsplit_once('.').is_some_and(|(_, ext)|
                ext.eq_ignore_ascii_case("rar") || ext.eq_ignore_ascii_case("zip")
                    || ext.eq_ignore_ascii_case("7z") || ext.eq_ignore_ascii_case("qesplit.json")
                    || ext.bytes().all(|byte| byte.is_ascii_digit()) && (3..=4).contains(&ext.len())
                    || ["jpg", "jpeg", "png", "mp4"].contains(&ext.to_ascii_lowercase().as_str())) {
                name = prefix.to_owned();
                break;
            }
        }
    }
    for ext in ["jpg", "jpeg", "png", "mp4"] {
        let lowercase = name.to_ascii_lowercase();
        if let Some(base) = lowercase.strip_suffix(&format!(".{ext}")) {
            if base.rsplit_once('.').is_some_and(|(stem, number)|
                (3..=4).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit())
                    && [".zip", ".7z", ".rar"].iter().any(|suffix| stem.ends_with(suffix))) {
                name.truncate(base.len());
                break;
            }
        }
    }
    name
}

fn parse(index: usize, physical: &Path, logical: &Path) -> Option<Entry> {
    let original = logical.file_name()?.to_str()?;
    let normalized = logical_name(original);
    let mut name = normalized.to_ascii_lowercase();
    // Media-extension disguises are accepted only for strongly named archive
    // parts. A generic picture.001.jpg remains an ordinary image.
    for ext in ["jpg", "jpeg", "png", "mp4"] {
        if let Some(base) = name.strip_suffix(&format!(".{ext}")) {
            if base.rsplit_once('.').is_some_and(|(stem, number)|
                (3..=4).contains(&number.len()) && number.bytes().all(|c| c.is_ascii_digit())
                    && [".zip", ".7z", ".rar"].iter().any(|suffix| stem.ends_with(suffix))) {
                name = base.to_owned();
                break;
            }
        }
    }
    let (archive, role, kind) = if let Some(base) = name.strip_suffix(".qesplit.json") {
        if base.is_empty() { return None; }
        (base.to_owned(), Role::Manifest, Kind::Unknown)
    } else if let Some((base, suffix)) = name.rsplit_once('.') {
        if (3..=4).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_digit()) {
            let number = suffix.parse::<usize>().ok()?;
            if number == 0 { return None; }
            let kind = if base.ends_with(".7z") { Kind::SevenZip }
                else if base.ends_with(".zip") { Kind::Zip }
                else { magic(physical) };
            (base.to_owned(), Role::Part(number), kind)
        } else if suffix.len() == 3 && suffix.starts_with('r') && suffix[1..].bytes().all(|b| b.is_ascii_digit()) {
            (format!("{base}.rar"), Role::Part(suffix[1..].parse::<usize>().ok()?.checked_add(2)?), Kind::Rar)
        } else if suffix.len() == 3 && suffix.starts_with('z') && suffix[1..].bytes().all(|b| b.is_ascii_digit()) {
            let number = suffix[1..].parse::<usize>().ok()?;
            if number == 0 { return None; }
            (format!("{base}.zip"), Role::Part(number), Kind::SplitZip)
        } else if suffix == "rar" {
            if let Some((base, digits)) = base.rsplit_once(".part") {
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    let number = digits.parse::<usize>().ok()?;
                    if number == 0 { return None; }
                    (format!("{base}.rar"), Role::Part(number), Kind::Rar)
                } else { (name.clone(), Role::End, Kind::Rar) }
            } else { (name.clone(), Role::End, Kind::Rar) }
        } else if suffix == "zip" { (name.clone(), Role::End, Kind::SplitZip) }
        else { return None }
    } else { return None };
    if archive.is_empty() { return None; }
    Some(Entry { index, physical: physical.to_path_buf(), logical: logical.to_path_buf(), name: archive.clone(), key: archive, role, kind })
}

fn digest(path: &Path) -> Option<[u8; 32]> {
    if !std::fs::symlink_metadata(path).ok()?.file_type().is_file() { return None; }
    let mut file = File::open(path).ok()?;
    let mut sha = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop { let n = file.read(&mut buffer).ok()?; if n == 0 { break; } sha.update(&buffer[..n]); }
    Some(sha.finalize().into())
}
fn logical_path(path: &Path) -> PathBuf { PathBuf::from(path.to_string_lossy().replace('\\', "/")) }
fn parent(entry: &Entry) -> PathBuf { entry.logical.parent().unwrap_or(Path::new("")).to_path_buf() }

fn complete_archive(entry: &Entry) -> bool {
    let Ok(mut file) = File::open(&entry.physical) else { return false; };
    if entry.kind == Kind::Zip {
        let Ok(len) = file.metadata().map(|m| m.len()) else { return false; };
        let size = len.min(65_557);
        if file.seek(SeekFrom::End(-(size as i64))).is_err() { return false; }
        let mut tail = vec![0u8; size as usize];
        if file.read_exact(&mut tail).is_err() { return false; }
        // ZIP EOCD must fit at the end, including its variable-length comment.
        return tail.windows(22).enumerate().any(|(i, v)| v.starts_with(b"PK\x05\x06")
            && i + 22 + u16::from_le_bytes([v[20], v[21]]) as usize == tail.len());
    }
    if entry.kind == Kind::SevenZip {
        let mut head = [0u8; 32];
        if file.read_exact(&mut head).is_err() || !head.starts_with(&[0x37,0x7a,0xbc,0xaf,0x27,0x1c]) { return false; }
        let offset = u64::from_le_bytes(head[12..20].try_into().unwrap());
        let size = u64::from_le_bytes(head[20..28].try_into().unwrap());
        return offset.checked_add(size).and_then(|n| n.checked_add(32)).is_some_and(|n| file.metadata().is_ok_and(|meta| n <= meta.len()));
    }
    false
}
fn common_parent(entries: &[&Entry]) -> PathBuf {
    let mut current = parent(entries[0]);
    for entry in entries.iter().skip(1) {
        let next = parent(entry);
        while !next.starts_with(&current) {
            if !current.pop() { break; }
        }
    }
    current
}
fn preferred(entry: &Entry, paths: &[PathBuf], logical_count: usize) -> bool {
    paths.iter().any(|candidate| {
        let preferred = logical_path(candidate);
        if preferred == entry.logical || candidate == &entry.physical { return true; }
        if std::fs::canonicalize(candidate).ok().zip(std::fs::canonicalize(&entry.physical).ok()).is_some_and(|(a, b)| a == b) { return true; }
        // A basename is meaningful only if it names one supplied logical candidate.
        logical_count == 1 && preferred.file_name() == entry.logical.file_name()
            && preferred.components().count() == 1
    })
}
fn group(entries: &[Entry], chosen: &[usize], kind: Kind, error: Option<(&'static str, String)>) -> Group {
    let selected: Vec<&Entry> = chosen.iter().map(|&n| &entries[n]).collect();
    Group {
        indices: selected.iter().map(|e| e.index).collect(),
        parts: selected.iter().filter(|e| matches!(e.role, Role::Part(_) | Role::End)).map(|e| e.index).collect(),
        name: entries[chosen[0]].name.clone(), parent: common_parent(&selected), kind, error,
    }
}

/// Group files by logical archive name. Neither candidate selection nor validation scans directories.
/// `preferred` is only a tie breaker among the supplied paths, never another file source.
pub(crate) fn plan(files: &[(PathBuf, PathBuf)], cross: bool, preferred_paths: &[PathBuf]) -> Vec<Group> {
    let mut buckets: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    for (i, (physical, logical)) in files.iter().enumerate() {
        let logical = logical_path(logical);
        if let Some(entry) = parse(i, physical, &logical) {
            buckets.entry(entry.key.clone()).or_default().push(entry);
        }
    }
    let mut output = Vec::new();
    let mut used = HashSet::new();
    for (_, entries) in buckets {
        let manifests: Vec<_> = entries.iter().enumerate().filter(|(_, e)| e.role == Role::Manifest).map(|(i, _)| i).collect();
        // A present but invalid manifest is a hard failure; never fall back to filename heuristics.
        for &m in &manifests {
            if used.contains(&entries[m].index) { continue; }
            let normalized_manifest = entries[m].logical.with_file_name(logical_name(entries[m].logical.file_name().and_then(|name| name.to_str()).unwrap_or_default()));
            let data = match split::load_logical_manifest(&entries[m].physical, &normalized_manifest) {
                Ok(data) => data,
                Err(err) => {
                    let code = "SPLIT_MANIFEST_INVALID";
                    let same_set: Vec<_> = entries.iter().enumerate().filter(|(_, e)| !used.contains(&e.index)).map(|(i, _)| i).collect();
                    let mut failed = group(&entries, &same_set, Kind::Unknown, Some((code, err.to_string())));
                    failed.parts.clear();
                    for i in &failed.indices { used.insert(*i); }
                    output.push(failed);
                    continue;
                }
            };
            let mut selected = Vec::new();
            let mut conflict = None;
            for part in &data.parts {
                let candidates: Vec<_> = entries.iter().enumerate().filter(|(_, e)| {
                    e.logical.file_name().and_then(|x| x.to_str()).map(logical_name).as_deref() == Some(part.name.as_str())
                        && !used.contains(&e.index)
                }).map(|(i, _)| i).collect();
                let mut matching = Vec::new();
                for i in candidates {
                    if split::verify_selected_part(&data, part.index, &entries[i].physical).is_ok() { matching.push(i); }
                    else { conflict = Some(("PART_MIXED", format!("{}: conflicting volume {:03}", data.archive_name, part.index))); }
                }
                matching.sort_by_key(|&i| (!preferred(&entries[i], preferred_paths, entries.iter().filter(|e| e.logical.file_name() == entries[i].logical.file_name()).count()), parent(&entries[i]) != parent(&entries[m]), entries[i].index));
                if let Some(&first) = matching.first() { selected.push(first); }
                else {
                    if conflict.is_none() { conflict = Some(("PART_MISSING", format!("{}: volume {:03} missing", data.archive_name, part.index))); }
                    break;
                }
            }
            let mut chosen = selected;
            chosen.push(m);
            let kind = match data.archive_format.as_str() { "7z" => Kind::SevenZip, "zip" => Kind::Zip, _ => Kind::Unknown };
            let mut result = group(&entries, &chosen, kind, conflict);
            // Every supplied candidate belongs to the protected set, including duplicates
            // that failed hash validation. Only selected, ordered data volumes are `parts`.
            result.indices = entries.iter().filter(|e| !used.contains(&e.index)).map(|e| e.index).collect();
            for i in &result.indices { used.insert(*i); }
            output.push(result);
        }
        if !manifests.is_empty() { continue; }
        let numbered: Vec<_> = entries.iter().enumerate().filter(|(_, e)| matches!(e.role, Role::Part(_))).map(|(i, _)| i).collect();
        if numbered.is_empty() { continue; }
        let first = numbered.iter().find(|&&i| matches!(entries[i].role, Role::Part(1)));
        let primary = first.map(|&i| entries[i].kind).unwrap_or_else(|| numbered.iter().map(|&i| entries[i].kind).find(|kind| *kind != Kind::Unknown).unwrap_or(Kind::Unknown));
        let end_marker = entries.iter().any(|e| e.role == Role::End && e.kind == primary);
        if primary == Kind::Unknown { continue; }
        if numbered.len() == 1 && !end_marker && matches!(entries[numbered[0]].role, Role::Part(1))
            && complete_archive(&entries[numbered[0]]) { continue; }
        let mut parents: Vec<_> = numbered.iter().map(|&i| parent(&entries[i])).collect();
        parents.sort(); parents.dedup();
        // Complete single-directory sets take precedence; the leftover parts can form another set.
        for scope in parents.iter().map(Some).chain(std::iter::once(None)) {
            let candidates: Vec<_> = entries.iter().enumerate().filter(|(_, e)| {
                !used.contains(&e.index) && (e.kind == primary || e.kind == Kind::Unknown && matches!(e.role, Role::Part(_)))
                    && !matches!(e.role, Role::Manifest) && scope.map_or(true, |p| parent(e) == *p)
            }).map(|(i, _)| i).collect();
            if candidates.is_empty() { continue; }
            let mut numbers: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            let mut terminal = Vec::new();
            for i in candidates {
                match entries[i].role { Role::Part(n) => numbers.entry(n).or_default().push(i), Role::End => terminal.push(i), Role::Manifest => {} }
            }
            // Old RAR sequences start with .rar, followed by .r00 (volume 2).
            if primary == Kind::Rar && !terminal.is_empty() {
                numbers.entry(1).or_default().extend(terminal.iter().copied());
            }
            if numbers.is_empty() { continue; }
            let max = *numbers.keys().max().unwrap();
            let marker_required = primary == Kind::SplitZip || (primary == Kind::Rar && entries.iter().any(|e| e.role == Role::End));
            let complete = numbers.contains_key(&1) && (1..=max).all(|n| numbers.contains_key(&n))
                && (numbers.len() >= 2 || marker_required && !terminal.is_empty())
                && (!marker_required || !terminal.is_empty());
            if scope.is_some() && !complete { continue; }
            if scope.is_none() && !cross && parents.len() > 1 { continue; }
            let mut chosen = Vec::new();
            let mut error = None;
            if !numbers.contains_key(&1) {
                error = Some(("VOLUME_FIRST_MISSING", format!("{}: volume 001 missing", entries[numbered[0]].name)));
            }
            for n in 1..=max {
                let Some(options) = numbers.get(&n) else {
                    if error.is_none() { error = Some(("VOLUME_MISSING", format!("{}: volume {:03} missing", entries[numbered[0]].name, n))); }
                    continue;
                };
                let mut distinct: Vec<([u8; 32], usize)> = Vec::new();
                for &i in options {
                    if let Some(hash) = digest(&entries[i].physical) {
                        if !distinct.iter().any(|(old, _)| old == &hash) { distinct.push((hash, i)); }
                    } else { error = Some(("VOLUME_AMBIGUOUS", format!("{}: unreadable volume {:03}", entries[i].name, n))); }
                }
                let mut options = options.clone();
                options.sort_by_key(|&i| (!preferred(&entries[i], preferred_paths, entries.iter().filter(|e| e.logical.file_name() == entries[i].logical.file_name()).count()), scope.map_or(false, |p| parent(&entries[i]) != *p), entries[i].index));
                let preferred_options: Vec<_> = options.iter().copied().filter(|&i| preferred(&entries[i], preferred_paths, entries.iter().filter(|e| e.logical.file_name() == entries[i].logical.file_name()).count())).collect();
                let preferred_hashes: HashSet<_> = preferred_options.iter().filter_map(|&i| digest(&entries[i].physical)).collect();
                if distinct.len() > 1 && preferred_hashes.len() != 1 {
                    let paths = options.iter().map(|&i| entries[i].logical.display().to_string()).collect::<Vec<_>>().join(", ");
                    error = Some(("VOLUME_AMBIGUOUS", format!("{}: conflicting volume {:03}: {paths}", entries[numbered[0]].name, n)));
                }
                chosen.push(preferred_options.first().copied().unwrap_or(options[0]));
            }
            if marker_required && terminal.is_empty() && error.is_none() {
                error = Some(("VOLUME_MISSING", format!("{}: final volume missing", entries[numbered[0]].name)));
            }
            if !terminal.is_empty() && primary != Kind::Rar {
                terminal.sort_by_key(|&i| (!preferred(&entries[i], preferred_paths, entries.iter().filter(|e| e.logical.file_name() == entries[i].logical.file_name()).count()), entries[i].index));
                chosen.push(terminal[0]);
            }
            if chosen.is_empty() { continue; }
            if error.is_none() && chosen.len() < 2 {
                error = Some(("VOLUME_INCOMPLETE", format!("{}: volume {:03} has no next volume", entries[numbered[0]].name, max)));
            }
            let mut result = group(&entries, &chosen, primary, error);
            // Identical candidates are the same supplied volume, not independent archives.
            // A conflicting duplicate is an error and must never be left to normal extraction.
            let selected_numbers: Vec<_> = chosen.iter().filter_map(|&i| match entries[i].role {
                Role::Part(n) => Some((n, i)), Role::End if primary == Kind::Rar => Some((1, i)), _ => None,
            }).collect();
            for entry in &entries {
                if used.contains(&entry.index) || result.indices.contains(&entry.index) { continue; }
                let number = match entry.role { Role::Part(n) => n, Role::End if primary == Kind::Rar => 1, _ => continue };
                if let Some((_, selected)) = selected_numbers.iter().find(|(n, _)| *n == number) {
                    if digest(&entry.physical).zip(digest(&entries[*selected].physical)).is_some_and(|(a, b)| a == b) {
                        result.indices.push(entry.index);
                    } else if scope.is_none() {
                        let selected_entry = &entries[*selected];
                        let selected_is_preferred = preferred(selected_entry, preferred_paths,
                            entries.iter().filter(|e| e.logical.file_name() == selected_entry.logical.file_name()).count());
                        if !selected_is_preferred {
                            result.error = Some(("VOLUME_AMBIGUOUS", format!("{}: conflicting volume {:03}: {}, {}",
                                result.name, number, selected_entry.logical.display(), entry.logical.display())));
                        }
                        result.indices.push(entry.index);
                    }
                }
            }
            for i in &result.indices { used.insert(*i); }
            output.push(result);
        }
    }
    output.sort_by_key(|g| g.indices.first().copied().unwrap_or(usize::MAX));
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn matches_cross_paths_and_reports_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.7z.001"); let b = dir.path().join("a.7z.002");
        fs::write(&a, [0x37,0x7a,0xbc,0xaf,0x27,0x1c]).unwrap(); fs::write(&b, b"tail").unwrap();
        let files = [(a, PathBuf::from("001/a.7z.001")), (b, PathBuf::from("a.7z.002"))];
        let groups = plan(&files, true, &[]);
        assert_eq!(groups.len(), 1); assert_eq!(groups[0].parts, vec![0,1]);
        assert_eq!(groups[0].kind, Kind::SevenZip); assert_eq!(groups[0].parent, PathBuf::new());
        assert_eq!(plan(&files, false, &[]).len(), 0);
        let c = dir.path().join("a.7z.003"); fs::write(&c,b"more").unwrap();
        let missing = plan(&[files[0].clone(), (c, PathBuf::from("a.7z.003"))], true, &[]);
        assert_eq!(missing[0].error.as_ref().unwrap().0, "VOLUME_MISSING");
    }
    #[test]
    fn single_first_is_incomplete_but_complete_zip_is_ordinary() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = dir.path().join("piece.zip.001");
        fs::write(&fragment, b"PK\x03\x04unfinished").unwrap();
        let result = plan(&[(fragment.clone(), PathBuf::from("A/piece.zip.001"))], true, &[]);
        assert_eq!(result[0].error.as_ref().unwrap().0, "VOLUME_INCOMPLETE");
        let zip = dir.path().join("whole.zip.001");
        let mut complete = b"PK\x03\x04whole".to_vec();
        complete.extend_from_slice(b"PK\x05\x06"); complete.extend_from_slice(&[0u8; 18]);
        fs::write(&zip, complete).unwrap();
        assert!(plan(&[(zip, PathBuf::from("whole.zip.001"))], true, &[]).is_empty());
        let later = dir.path().join("piece.zip.002"); fs::write(&later, b"later").unwrap();
        assert_eq!(plan(&[(later, PathBuf::from("piece.zip.002"))], true, &[])[0].error.as_ref().unwrap().0, "VOLUME_FIRST_MISSING");
    }

    #[test]
    fn explicit_preference_disambiguates_only_one_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..3).map(|n| { let p = dir.path().join(format!("p{n}")); fs::write(&p, [n as u8]).unwrap(); p }).collect();
        let files = vec![(paths[0].clone(), PathBuf::from("A/example.zip.001")),
            (paths[1].clone(), PathBuf::from("B/example.zip.002")),
            (paths[2].clone(), PathBuf::from("C/example.zip.002"))];
        let ambiguous = plan(&files, true, &[]);
        assert_eq!(ambiguous.len(), 1);
        assert_eq!(ambiguous[0].error.as_ref().unwrap().0, "VOLUME_AMBIGUOUS");
        let detail = &ambiguous[0].error.as_ref().unwrap().1;
        assert!(detail.contains("B/example.zip.002") && detail.contains("C/example.zip.002"));
        let picked = plan(&files, true, &[PathBuf::from("B\\example.zip.002")]);
        assert_eq!(picked[0].parts, vec![0, 1]);
        assert_eq!(picked[0].indices.len(), 3);
        assert!(picked[0].error.is_none(), "{:?}", picked[0].error);
        let picked_physical = plan(&files, true, &[paths[1].clone()]);
        assert_eq!(picked_physical[0].parts, vec![0, 1]);
        let picked_canonical = plan(&files, true, &[fs::canonicalize(&paths[1]).unwrap()]);
        assert_eq!(picked_canonical[0].parts, vec![0, 1]);
        let basename = plan(&files, true, &[PathBuf::from("example.zip.002")]);
        assert_eq!(basename[0].error.as_ref().unwrap().0, "VOLUME_AMBIGUOUS");
    }

    #[test]
    fn manifest_hashes_bind_cross_directory_parts_and_reject_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("sample.zip");
        let mut bytes = b"PK\x03\x04".to_vec();
        bytes.extend((0..(2 * 1024 * 1024 + 17)).map(|n| n as u8));
        fs::write(&archive, bytes).unwrap();
        let made = split::write_parts(&archive, 1024 * 1024).unwrap();
        let manifest = made.last().unwrap().clone();
        let mut files: Vec<_> = made[..made.len() - 1].iter().enumerate().map(|(n, p)|
            (p.clone(), PathBuf::from(format!("folder{n}/sample.zip.{:03}", n + 1)))).collect();
        files.push((manifest.clone(), PathBuf::from("sample.zip.qesplit.json")));
        let ok = plan(&files, true, &[]);
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].indices.len(), files.len());
        assert_eq!(ok[0].parts, vec![0, 1, 2]);
        assert!(ok[0].error.is_none(), "{:?}", ok[0].error);
        fs::write(&made[1], vec![7u8; 1024 * 1024]).unwrap();
        let invalid = plan(&files, true, &[]);
        assert_eq!(invalid.len(), 1);
        assert_eq!(invalid[0].error.as_ref().unwrap().0, "PART_MIXED");
        assert_eq!(invalid[0].indices.len(), files.len());
    }

    #[test]
    fn rejects_conflicting_duplicate_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..3).map(|n| { let p = dir.path().join(format!("f{n}")); fs::write(&p, [n as u8]).unwrap(); p }).collect();
        let files = vec![(paths[0].clone(), PathBuf::from("a/a.zip.001")), (paths[1].clone(), PathBuf::from("sub/a.zip.001")), (paths[2].clone(), PathBuf::from("a.zip.002"))];
        let groups = plan(&files, true, &[]);
        assert!(groups.iter().any(|g| g.error.as_ref().is_some_and(|e| e.0 == "VOLUME_AMBIGUOUS")));
    }
}
