//! A bounded, transactional, linear multi-layer archive planner.
//! Inputs are never opened for writing; delivery never replaces an existing file.
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::{BTreeMap, HashMap, HashSet}, fs::{self, File}, io::Read, path::{Component, Path, PathBuf}};
use tempfile::TempDir;
use walkdir::WalkDir;

const MAX_ENTRIES: usize = 100_000;
const MAX_SOURCE_BYTES: u64 = 80 * 1024 * 1024 * 1024;
const MAX_PARTS: u64 = 9_999;
const MIN_PART_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    sources: Vec<Source>,
    projects: Vec<Project>,
    #[serde(default)] retain_intermediates: bool,
    #[serde(default)] part_bytes: u64,
}
#[derive(Deserialize)]
struct Source { id: String, path: PathBuf }
#[derive(Deserialize)]
struct Project { name: String, layers: Vec<Layer> }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Layer {
    name: String,
    format: String,
    compression: String,
    password: Option<String>,
    #[serde(default)] encrypt_header: bool,
    entries: Vec<Entry>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    source_id: Option<String>,
    #[serde(default)] previous_layer: bool,
    #[serde(default)] target: String,
}
#[derive(Clone)]
struct PlannedEntry { source: EntrySource, target: String }
#[derive(Clone)]
enum EntrySource { File(PathBuf), Directory(PathBuf), Previous }
struct PlannedLayer { entries: Vec<PlannedEntry>, name: String }
struct PlannedProject { layers: Vec<PlannedLayer> }

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)] {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))] { meta.file_type().is_symlink() }
}

fn checked_ancestors(path: &Path) -> Result<()> {
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let meta = fs::symlink_metadata(ancestor).context("input/output path unavailable")?;
        if is_link(&meta) { bail!("symlink or reparse point in input/output path") }
    }
    Ok(())
}

fn valid_segment(segment: &str) -> Result<()> {
    if segment.is_empty() || segment == "." || segment == ".."
        || segment.ends_with(['.', ' '])
        || segment.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    { bail!("unsafe archive name or target") }
    let base = segment.split('.').next().unwrap_or_default();
    let reserved = matches!(base.to_ascii_uppercase().as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit() && base.as_bytes()[3] != b'0');
    if reserved || segment.eq_ignore_ascii_case(".quickextract-result")
        || segment.eq_ignore_ascii_case(".quickextract-generated-v1")
    { bail!("reserved archive path") }
    Ok(())
}

fn safe_target(raw: &str, empty_ok: bool) -> Result<String> {
    if raw.is_empty() && empty_ok { return Ok(String::new()) }
    if raw.is_empty() || raw.len() > 4096 || raw.starts_with(['/', '\\']) || raw.ends_with('\\')
        || raw.contains('\\') { bail!("invalid archive target") }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() { bail!("invalid archive target") }
    for part in trimmed.split('/') { valid_segment(part)?; }
    Ok(trimmed.to_owned())
}

fn file_name(path: &Path) -> Result<String> {
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| anyhow!("invalid input filename"))?;
    valid_segment(name)?;
    Ok(name.to_owned())
}

fn checked_source(path: &Path, output: &Path) -> Result<fs::Metadata> {
    if !path.is_absolute() { bail!("source path must be absolute") }
    checked_ancestors(path)?;
    let meta = fs::symlink_metadata(path).context("source is unavailable")?;
    if !meta.is_file() && !meta.is_dir() { bail!("source must be a regular file or directory") }
    let canonical = fs::canonicalize(path)?;
    if canonical == output || (meta.is_dir() && output.starts_with(&canonical)) {
        bail!("output must not be an input source")
    }
    Ok(meta)
}

fn expanded(source: &Path, target: &str, output: &Path, count: &mut usize, bytes: &mut u64) -> Result<Vec<(PathBuf, String, bool)>> {
    let meta = checked_source(source, output)?;
    let mut result = Vec::new();
    if meta.is_file() {
        *count += 1;
        *bytes = bytes.checked_add(meta.len()).ok_or_else(|| anyhow!("source size overflow"))?;
        result.push((source.to_owned(), target.to_owned(), false));
    } else {
        for item in WalkDir::new(source).follow_links(false).max_depth(64) {
            let item = item.context("cannot scan source directory")?;
            let path = item.path();
            if path == source { continue }
            let meta = fs::symlink_metadata(path)?;
            if is_link(&meta) || (!meta.is_file() && !meta.is_dir()) { bail!("unsafe directory member") }
            let rel = path.strip_prefix(source)?;
            let mut parts = Vec::new();
            for part in rel.components() {
                match part {
                    Component::Normal(name) => {
                        let name = name.to_str().ok_or_else(|| anyhow!("non-UTF8 input member"))?;
                        valid_segment(name)?;
                        parts.push(name);
                    }
                    _ => bail!("unsafe directory member"),
                }
            }
            let suffix = parts.join("/");
            let member = if target.is_empty() { suffix } else { format!("{target}/{suffix}") };
            *count += 1;
            if meta.is_file() {
                *bytes = bytes.checked_add(meta.len()).ok_or_else(|| anyhow!("source size overflow"))?;
            }
            result.push((path.to_owned(), member, meta.is_dir()));
            if *count > MAX_ENTRIES || *bytes > MAX_SOURCE_BYTES { bail!("RESOURCE_LIMIT") }
        }
        if result.is_empty() && !target.is_empty() {
            *count += 1;
            result.push((source.to_owned(), target.to_owned(), true));
        }
    }
    if *count > MAX_ENTRIES || *bytes > MAX_SOURCE_BYTES { bail!("RESOURCE_LIMIT") }
    Ok(result)
}

/// Detect file-to-directory, directory-to-file, case-folded and duplicate-node conflicts.
fn add_member(members: &mut BTreeMap<String, bool>, target: &str, directory: bool) -> Result<()> {
    let folded = target.to_lowercase();
    let mut parent = String::new();
    for component in folded.split('/').take(folded.split('/').count().saturating_sub(1)) {
        if !parent.is_empty() { parent.push('/') }
        parent.push_str(component);
        if members.get(&parent) == Some(&false) { bail!("archive member conflicts with file parent") }
    }
    if members.contains_key(&folded) { bail!("duplicate archive member") }
    if !directory {
        let child_prefix = format!("{folded}/");
        if members.range(child_prefix.clone()..).next().is_some_and(|(existing, _)| existing.starts_with(&child_prefix)) {
            bail!("archive file conflicts with child member")
        }
    }
    members.insert(folded, directory);
    Ok(())
}

fn validate(request: &Request, output: &Path) -> Result<Vec<PlannedProject>> {
    if !output.is_absolute() || !output.is_dir() { bail!("output must be an existing absolute directory") }
    checked_ancestors(output)?;
    let output = fs::canonicalize(output)?;
    if request.projects.is_empty() || request.projects.len() > 1000 { bail!("RESOURCE_LIMIT: project count") }
    if request.part_bytes != 0 && request.part_bytes < MIN_PART_BYTES { bail!("RESOURCE_LIMIT: partBytes must be at least 1 MiB") }
    let mut sources = HashMap::new();
    for source in &request.sources {
        if source.id.is_empty() || sources.contains_key(source.id.as_str()) { bail!("duplicate/empty source id") }
        checked_source(&source.path, &output)?;
        sources.insert(source.id.as_str(), source.path.as_path());
    }
    let mut plans = Vec::new();
    let mut total_entries = 0;
    let mut total_bytes = 0;
    for project in &request.projects {
        if project.name.is_empty() || project.name.len() > 255 { bail!("invalid project name") }
        if !(1..=20).contains(&project.layers.len()) { bail!("RESOURCE_LIMIT: layers must be 1–20") }
        let mut layers = Vec::new();
        for (index, layer) in project.layers.iter().enumerate() {
            let name = safe_target(&layer.name, false)?;
            if name.contains('/') || name.len() > 255 { bail!("layer name must be a filename") }
            if !matches!(layer.format.as_str(), "zip" | "7z")
                || !matches!(layer.compression.as_str(), "smart" | "store" | "fast" | "normal" | "high" | "max")
            { bail!("invalid archive format or compression") }
            if layer.encrypt_header && (layer.format != "7z" || layer.password.as_deref().unwrap_or("").is_empty()) {
                bail!("header encryption requires a password-protected 7z archive")
            }
            let previous = layer.entries.iter().filter(|entry| entry.previous_layer).count();
            if previous != usize::from(index > 0) { bail!("each outer layer requires exactly one preceding archive") }
            let mut entries = Vec::new();
            let mut members = BTreeMap::new();
            for entry in &layer.entries {
                if entry.previous_layer == entry.source_id.is_some() { bail!("entry requires exactly one input") }
                let source = if entry.previous_layer {
                    EntrySource::Previous
                } else {
                    let id = entry.source_id.as_deref().unwrap();
                    EntrySource::File(sources.get(id).ok_or_else(|| anyhow!("unknown source id"))?.to_path_buf())
                };
                let is_dir = match &source {
                    EntrySource::File(path) => fs::symlink_metadata(path)?.is_dir(),
                    EntrySource::Previous => false,
                    EntrySource::Directory(_) => unreachable!(),
                };
                let target = safe_target(&entry.target, true)?;
                let target = if target.is_empty() && !is_dir {
                    match &source {
                        EntrySource::Previous => project.layers[index - 1].name.clone(),
                        EntrySource::File(path) => file_name(path)?,
                        EntrySource::Directory(_) => unreachable!(),
                    }
                } else { target };
                if is_dir {
                    let root = match &source { EntrySource::File(path) => path, _ => unreachable!() };
                    for (_, member, directory) in expanded(root, &target, &output, &mut total_entries, &mut total_bytes)? {
                        add_member(&mut members, &member, directory)?;
                    }
                    entries.push(PlannedEntry { source: EntrySource::Directory(root.clone()), target });
                } else {
                    if let EntrySource::File(ref path) = source {
                        let _ = expanded(path, &target, &output, &mut total_entries, &mut total_bytes)?;
                    } else { total_entries += 1; }
                    add_member(&mut members, &target, false)?;
                    entries.push(PlannedEntry { source, target });
                }
            }
            if entries.is_empty() || total_entries > MAX_ENTRIES { bail!("RESOURCE_LIMIT: empty archive or entry count") }
            layers.push(PlannedLayer { entries, name });
        }
        plans.push(PlannedProject { layers });
    }
    Ok(plans)
}

fn files_in_layer(layer: &PlannedLayer, previous: Option<&Path>, output: &Path) -> Result<Vec<(PathBuf, String)>> {
    let mut files = Vec::new();
    let mut count = 0;
    let mut bytes = 0;
    for entry in &layer.entries {
        match &entry.source {
            EntrySource::File(path) => {
                checked_source(path, output)?;
                files.push((path.clone(), entry.target.clone()));
            }
            EntrySource::Directory(path) => {
                for (src, target, _) in expanded(path, &entry.target, output, &mut count, &mut bytes)? {
                    files.push((src, target));
                }
            }
            EntrySource::Previous => files.push((previous.ok_or_else(|| anyhow!("missing preceding layer"))?.to_owned(), entry.target.clone())),
        }
    }
    Ok(files)
}

fn verify_archive(path: &Path, format: &str) -> Result<()> {
    let mut head = [0u8; 32];
    let mut file = File::open(path)?;
    let n = file.read(&mut head)?;
    let signature = match format {
        "zip" => head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06"),
        "7z" => n >= 32 && head.starts_with(b"7z\xbc\xaf'\x1c")
            && u32::from_le_bytes(head[8..12].try_into()?) == crc32fast::hash(&head[12..32]),
        _ => false,
    };
    if !signature || file.metadata()?.len() == 0 { bail!("ARCHIVE_CORRUPTED") }
    Ok(())
}

fn occupied(output: &Path, name: &str, reserved: &HashSet<String>) -> Result<bool> {
    let key = name.to_lowercase();
    if reserved.contains(&key) { return Ok(true) }
    for entry in fs::read_dir(output)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().to_lowercase() == key { return Ok(true) }
    }
    Ok(false)
}

fn unique_name(output: &Path, original: &str, reserved: &HashSet<String>) -> Result<String> {
    for index in 0..10_000 {
        let name = if index == 0 { original.to_owned() } else {
            match original.rfind('.') {
                Some(dot) if dot > 0 => format!("{}_{}{}", &original[..dot], index + 1, &original[dot..]),
                _ => format!("{original}_{}", index + 1),
            }
        };
        if name.len() > 255 { bail!("no safe archive filename remains") }
        if !occupied(output, &name, reserved)? { return Ok(name) }
    }
    bail!("OUTPUT_CONFLICT")
}

fn reserve_delivery_names(output: &Path, base: &str, split: bool, reserved: &HashSet<String>) -> Result<String> {
    for index in 0..10_000 {
        let candidate = if index == 0 { base.to_owned() } else {
            match base.rfind('.') {
                Some(dot) if dot > 0 => format!("{}_{}{}", &base[..dot], index + 1, &base[dot..]),
                _ => format!("{base}_{}", index + 1),
            }
        };
        if candidate.len() > 240 { bail!("no safe archive filename remains") }
        if !split {
            if !occupied(output, &candidate, reserved)? { return Ok(candidate) }
            continue;
        }
        // Any pre-existing volume of the group, not just .001, owns the whole
        // namespace. Rename the archive before splitting instead of failing late.
        let prefix = format!("{}.", candidate.to_lowercase());
        let matches_group = |name: &str| {
            let Some(suffix) = name.strip_prefix(&prefix) else { return false };
            suffix == "qesplit.json" || (suffix.len() >= 3 && suffix.len() <= 4
                && suffix.bytes().all(|c| c.is_ascii_digit()))
        };
        let mut conflict = reserved.iter().any(|name| matches_group(name));
        for entry in fs::read_dir(output)? {
            if matches_group(&entry?.file_name().to_string_lossy().to_lowercase()) { conflict = true; break }
        }
        if !conflict { return Ok(candidate) }
    }
    bail!("OUTPUT_CONFLICT")
}

fn deliver(staged: &[(PathBuf, String)], output: &Path) -> Result<Vec<PathBuf>> {
    let mut committed = Vec::new();
    let result = (|| -> Result<()> {
        for (source, name) in staged {
            let target = output.join(name);
            // Same-volume hard links create an indivisible, no-clobber directory entry.
            // The private staging directory keeps the bytes alive through rollback.
            fs::hard_link(source, &target).context("OUTPUT_CONFLICT: cannot publish staged archive")?;
            committed.push(target);
        }
        Ok(())
    })();
    if let Err(error) = result {
        for file in committed.iter().rev() { let _ = fs::remove_file(file); }
        return Err(error);
    }
    Ok(committed)
}

/// Build and commit each project's outermost archive (plus optional independent inner archives).
/// Paths in `config` must already be authorized absolute source paths.
pub fn run(config: &Value, output: &Path) -> Result<Vec<PathBuf>> {
    let request: Request = serde_json::from_value(config.clone()).context("invalid compression request")?;
    let plans = validate(&request, output)?;
    let output_parent = output.to_path_buf();
    let output = fs::canonicalize(output)?;
    let stage: TempDir = tempfile::Builder::new().prefix(".qe-compress-").tempdir_in(&output)?;
    let mut delivery = Vec::new();
    let mut reserved = HashSet::new();
    for (project_index, project) in plans.iter().enumerate() {
        let project_dir = stage.path().join(format!("project-{project_index}"));
        fs::create_dir(&project_dir)?;
        let mut previous: Option<PathBuf> = None;
        for (layer_index, layer_plan) in project.layers.iter().enumerate() {
            let layer = &request.projects[project_index].layers[layer_index];
            let final_layer = layer_index + 1 == project.layers.len();
            // Delivery renaming must not change the archive name embedded in the next layer.
            let delivered_name = if final_layer {
                reserve_delivery_names(&output, &layer_plan.name, request.part_bytes != 0, &reserved)?
            } else if request.retain_intermediates {
                unique_name(&output, &layer_plan.name, &reserved)?
            } else { layer_plan.name.clone() };
            let layer_dir = project_dir.join(format!("layer-{layer_index}"));
            fs::create_dir(&layer_dir)?;
            let archive = layer_dir.join(if final_layer { &delivered_name } else { &layer_plan.name });
            let files = files_in_layer(layer_plan, previous.as_deref(), &output)?;
            crate::codec::create(&archive, &layer.format, &layer.compression,
                layer.password.as_deref().filter(|s| !s.is_empty()), layer.encrypt_header, &files)
                .context("archive creation failed")?;
            verify_archive(&archive, &layer.format)?;
            // Once this layer has verified its member hash, the previous layer is no
            // longer needed except when explicitly requested as a separate deliverable.
            if !request.retain_intermediates {
                if let Some(consumed) = previous.take() { fs::remove_file(consumed)?; }
            }
            if final_layer && request.part_bytes != 0 {
                let bytes = fs::metadata(&archive)?.len();
                let parts = bytes.div_ceil(request.part_bytes);
                if parts == 0 || parts > MAX_PARTS { bail!("RESOURCE_LIMIT: split volume count") }
                for part in 1..=parts {
                    let part_name = format!("{delivered_name}.{part:03}");
                    if occupied(&output, &part_name, &reserved)? { bail!("OUTPUT_CONFLICT: split volume exists") }
                }
                let generated = crate::split::write_parts(&archive, request.part_bytes)?;
                if generated.len() as u64 != parts + 1 { bail!("invalid split output set") }
                for path in generated {
                    let filename = file_name(&path)?;
                    if occupied(&output, &filename, &reserved)? { bail!("OUTPUT_CONFLICT: split output exists") }
                    reserved.insert(filename.to_lowercase());
                    delivery.push((path, filename));
                }
                // The verified set contains all bytes; no unsplit outer archive is delivered.
                fs::remove_file(&archive)?;
            } else if final_layer || request.retain_intermediates {
                if occupied(&output, &delivered_name, &reserved)? { bail!("OUTPUT_CONFLICT: archive exists") }
                reserved.insert(delivered_name.to_lowercase());
                delivery.push((archive.clone(), delivered_name));
            }
            previous = Some(archive);
        }
    }
    let published = deliver(&delivery, &output)?;
    // Preserve caller spelling (Windows C: versus canonical verbatim path)
    // so protocol consumers can strip the output prefix safely.
    Ok(published.into_iter().map(|path| {
        output_parent.join(path.file_name().expect("published file has name"))
    }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reject_escape_reparse_and_conflicts() {
        let stage = tempfile::tempdir().unwrap();
        let src = stage.path().join("A.txt");
        fs::write(&src, b"text").unwrap();
        let out = stage.path().join("result");
        fs::create_dir(&out).unwrap();
        let config = json!({"sources":[{"id":"a","path":src}],"projects":[{"name":"one","layers":[{"name":"first.zip","format":"zip","compression":"store","entries":[{"sourceId":"a","target":"../outside"}]}]}]});
        assert!(run(&config, &out).is_err());
        let conflict = json!({"sources":[{"id":"a","path":src}],"projects":[{"name":"one","layers":[{"name":"first.zip","format":"zip","compression":"store","entries":[{"sourceId":"a","target":"A.txt"},{"sourceId":"a","target":"a.TXT"}]}]}]});
        assert!(run(&conflict, &out).is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    }

    #[test]
    fn member_prefix_conflict_in_either_order() {
        let mut entries = BTreeMap::new();
        add_member(&mut entries, "A/B.txt", false).unwrap();
        assert!(add_member(&mut entries, "a", false).is_err());
        let mut entries = BTreeMap::new();
        add_member(&mut entries, "a", false).unwrap();
        assert!(add_member(&mut entries, "A/B.txt", false).is_err());
    }

    #[test]
    fn reject_missing_or_duplicate_predecessor() {
        let stage = tempfile::tempdir().unwrap();
        let src = stage.path().join("A.txt");
        fs::write(&src, b"text").unwrap();
        let out = stage.path().join("result");
        fs::create_dir(&out).unwrap();
        let first = json!({"name":"first.zip","format":"zip","compression":"store","entries":[{"sourceId":"a","target":"A.txt"}]});
        for entries in [json!([]), json!([{"previousLayer":true,"target":"a"},{"previousLayer":true,"target":"b"}])] {
            let request = json!({"sources":[{"id":"a","path":src}],"projects":[{"name":"one","layers":[first,{"name":"next.zip","format":"zip","compression":"store","entries":entries}]}]});
            assert!(run(&request, &out).is_err());
        }
    }

    #[test]
    fn two_layers_batch_and_existing_name() {
        let stage = tempfile::tempdir().unwrap();
        let src = stage.path().join("A.txt");
        fs::write(&src, b"text").unwrap();
        let out = stage.path().join("result");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("outer.zip"), b"original").unwrap();
        let config = json!({"sources":[{"id":"a","path":src}],"projects":[{"name":"one","layers":[
            {"name":"inner.zip","format":"zip","compression":"store","entries":[{"sourceId":"a","target":"A.txt"}]},
            {"name":"outer.zip","format":"zip","compression":"smart","entries":[{"previousLayer":true,"target":"nested/inner.zip"},{"sourceId":"a","target":"extra.txt"}]}
        ]},{"name":"two","layers":[{"name":"outer.zip","format":"zip","compression":"store","entries":[{"sourceId":"a","target":"A.txt"}]}]}]});
        let outputs = run(&config, &out).unwrap();
        assert_eq!(outputs.len(), 2);
        assert_ne!(outputs[0], outputs[1]);
        assert_eq!(fs::read(out.join("outer.zip")).unwrap(), b"original");
        let mut zip = zip::ZipArchive::new(File::open(&outputs[0]).unwrap()).unwrap();
        assert_eq!(zip.len(), 2);
        assert!(zip.by_name("nested/inner.zip").is_ok());
        assert!(zip.by_name("extra.txt").is_ok());
    }

    #[test]
    fn split_multivolume_and_manifest() {
        let stage = tempfile::tempdir().unwrap();
        let src = stage.path().join("source.bin");
        fs::write(&src, vec![42u8; 2_300_000]).unwrap();
        let out = stage.path().join("result");
        fs::create_dir(&out).unwrap();
        let request = json!({"sources":[{"id":"s","path":src}],"projects":[{"name":"one","layers":[{"name":"one.zip","format":"zip","compression":"store","entries":[{"sourceId":"s","target":"source.bin"}]}]}],"partBytes":1048576});
        let files = run(&request, &out).unwrap();
        assert_eq!(files.len(), 4);
        assert!(files.iter().any(|p| p.ends_with("one.zip.qesplit.json")));
        assert!(!out.join("one.zip").exists());
        assert!(files.iter().all(|p| p.starts_with(&out) && p.is_file()));
    }

    #[test]
    fn split_minimum_and_no_orphaned_files() {
        let stage = tempfile::tempdir().unwrap();
        let src = stage.path().join("A.txt");
        fs::write(&src, b"text").unwrap();
        let out = stage.path().join("result");
        fs::create_dir(&out).unwrap();
        let request = json!({"sources":[{"id":"a","path":src}],"projects":[{"name":"one","layers":[{"name":"one.zip","format":"zip","compression":"store","entries":[{"sourceId":"a","target":"A.txt"}]}]}],"partBytes":1});
        assert!(run(&request, &out).is_err());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
    }
}
