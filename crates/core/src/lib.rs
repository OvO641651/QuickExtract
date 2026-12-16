use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};
use walkdir::WalkDir;
use zip::ZipArchive;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    pub max_bytes: u64,
    pub max_entries: u64,
    pub max_depth: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 10 * 1024 * 1024 * 1024,
            max_entries: 100_000,
            max_depth: 8,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Media {
    #[default]
    All,
    Image,
    Video,
}
fn default_true() -> bool {
    true
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub input: PathBuf,
    pub output: PathBuf,
    pub password: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub media: Media,
    #[serde(default = "default_true")]
    pub keep_other: bool,
    #[serde(default)]
    pub delete_source: bool,
    #[serde(default)]
    pub engine: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Report {
    pub entries: u64,
    pub bytes: u64,
    pub outputs: Vec<String>,
    pub archive_count: u64,
    pub source_count: u64,
    pub skipped: u64,
    pub engine: String,
}
fn safe_rel(p: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => {
                let s = s.to_string_lossy();
                if s.is_empty()
                    || s == "."
                    || s == ".."
                    || s.contains(':')
                    || s.ends_with(' ')
                    || s.ends_with('.')
                {
                    return Err(anyhow!("unsafe archive path"));
                }
                if ["CON", "PRN", "AUX", "NUL"]
                    .iter()
                    .any(|x| s.eq_ignore_ascii_case(x))
                {
                    return Err(anyhow!("reserved filename"));
                }
                out.push(s.as_ref())
            }
            Component::CurDir => {}
            _ => return Err(anyhow!("absolute or parent archive path")),
        }
    }
    if out.as_os_str().is_empty() {
        Err(anyhow!("empty archive path"))
    } else {
        Ok(out)
    }
}
fn media_ok(path: &Path, media: &Media) -> Result<bool> {
    let mut bytes = Vec::new();
    File::open(path)?.take(64).read_to_end(&mut bytes)?;
    let image = [
        b"GIF89a".as_slice(),
        b"GIF87a",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"II*\0",
        b"MM\0*",
        b"BM",
    ]
    .iter()
    .any(|magic| bytes.starts_with(magic))
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"));
    let video = (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"AVI "))
        || (bytes.get(4..8) == Some(b"ftyp")
            && matches!(
                bytes.get(8..12),
                Some(b"isom" | b"mp41" | b"mp42" | b"qt  " | b"avc1")
            ))
        || bytes.starts_with(b"\x1a\x45\xdf\xa3")
        || bytes.starts_with(b"FLV");
    Ok(match media {
        Media::All => image || video,
        Media::Image => image,
        Media::Video => video,
    })
}
fn is_zip(p: &Path) -> bool {
    File::open(p)
        .ok()
        .and_then(|f| ZipArchive::new(f).ok())
        .is_some()
}
fn checked_directory(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !parent.is_dir() {
            checked_directory(parent)?;
        }
    }
    fs::create_dir_all(path)?;
    for component in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = fs::symlink_metadata(component)?;
        if is_link(&metadata) {
            return Err(anyhow!("output directory contains a link or reparse point"));
        }
    }
    Ok(())
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}
fn resolved_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    while !existing.exists() {
        missing.push(
            existing
                .file_name()
                .ok_or_else(|| anyhow!("invalid path"))?
                .to_os_string(),
        );
        existing = existing.parent().ok_or_else(|| anyhow!("invalid path"))?;
    }
    let mut resolved = fs::canonicalize(existing)?;
    for part in missing.iter().rev() {
        resolved.push(part);
    }
    let original = resolved.to_string_lossy();
    if let Some(stripped) = original.strip_prefix(r"\\?\") {
        Ok(PathBuf::from(stripped))
    } else {
        Ok(resolved)
    }
}

pub fn extract(req: &Request) -> Result<Report> {
    if let Some(e) = &req.engine {
        if !e.eq_ignore_ascii_case("auto") && !e.eq_ignore_ascii_case("rust-zip") {
            return Err(anyhow!("unsupported engine: {e}"));
        }
    }
    if !req.input.is_file() && !req.input.is_dir() {
        return Err(anyhow!("input does not exist"));
    }
    let input_canonical = resolved_path(&req.input)?;
    let output_absolute = resolved_path(&req.output)?;
    if input_canonical == output_absolute
        || output_absolute.starts_with(&input_canonical)
        || input_canonical.starts_with(&output_absolute)
    {
        return Err(anyhow!(
            "output must be separate, not inside or containing input"
        ));
    }
    fs::create_dir_all(&req.output)?;
    let mut r = Report {
        engine: "rust-zip".into(),
        ..Default::default()
    };
    let sources: Vec<PathBuf> = if req.input.is_file() {
        if !is_zip(&req.input) {
            return Err(anyhow!("input is not a ZIP archive"));
        }
        vec![req.input.clone()]
    } else {
        WalkDir::new(&req.input)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
            .map(|e| e.into_path())
            .filter(|p| p.is_file() && is_zip(p))
            .collect()
    };
    r.source_count = sources.len() as u64;
    for src in sources {
        let rel = if req.input.is_dir() {
            src.strip_prefix(&req.input)
                .map_err(|_| anyhow!("source path error"))?
                .to_path_buf()
        } else {
            src.file_name()
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("invalid source"))?
        };
        let dest = req.output.join(rel);
        let before = fs::metadata(&src)?;
        let before_len = before.len();
        let before_time = before.modified().ok();
        let skipped_before = r.skipped;
        let outputs_before = r.outputs.len();
        extract_archive(&src, &dest, req, 0, &mut r)?;
        let unchanged = fs::metadata(&src)
            .map(|m| m.len() == before_len && m.modified().ok() == before_time)
            .unwrap_or(false);
        if req.delete_source
            && r.skipped == skipped_before
            && r.outputs.len() > outputs_before
            && unchanged
        {
            fs::remove_file(src)?;
        }
    }
    Ok(r)
}
fn extract_archive(
    src: &Path,
    dest: &Path,
    req: &Request,
    depth: u32,
    r: &mut Report,
) -> Result<()> {
    if depth >= req.limits.max_depth {
        return Err(anyhow!("maximum archive depth exceeded"));
    }
    checked_directory(dest)?;
    let mut z = ZipArchive::new(File::open(src)?)?;
    r.archive_count += 1;
    let stage = tempfile::Builder::new()
        .prefix(".quickextract-")
        .tempdir_in(dest)?;
    let result = (|| -> Result<()> {
        for i in 0..z.len() {
            if r.entries >= req.limits.max_entries {
                return Err(anyhow!("maximum entries exceeded"));
            }
            let mut e = match &req.password {
                Some(p) => z
                    .by_index_decrypt(i, p.as_bytes())
                    .map_err(|x| anyhow!("decrypt entry: {x}"))?,
                None => z.by_index(i)?,
            };
            let rel = safe_rel(Path::new(e.name()))?;
            if e.is_dir() {
                fs::create_dir_all(dest.join(rel))?;
                continue;
            }
            let staged = stage.path().join(format!("{i}.part"));
            let mut w = File::create(&staged)?;
            let mut buf = [0u8; 65536];
            loop {
                let n = e.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                r.bytes = r
                    .bytes
                    .checked_add(n as u64)
                    .ok_or_else(|| anyhow!("byte limit overflow"))?;
                if r.bytes > req.limits.max_bytes {
                    return Err(anyhow!("maximum output bytes exceeded"));
                }
                w.write_all(&buf[..n])?;
            }
            drop(w);
            let out = dest.join(&rel);
            if is_zip(&staged) {
                if out.exists() && !out.is_dir() && !req.overwrite {
                    r.skipped += 1;
                    continue;
                }
                if out.exists() && !out.is_dir() && req.overwrite {
                    fs::remove_file(&out)?;
                }
                extract_archive(&staged, &out, req, depth + 1, r)?;
            } else {
                if !req.keep_other && !media_ok(&staged, &req.media)? {
                    r.skipped += 1;
                    continue;
                }
                if out.exists() && !req.overwrite {
                    r.skipped += 1;
                    continue;
                }
                if let Some(p) = out.parent() {
                    fs::create_dir_all(p)?;
                }
                if out.exists() {
                    fs::remove_file(&out)?;
                }
                fs::rename(&staged, &out)?;
                r.entries += 1;
                r.outputs.push(out.to_string_lossy().into_owned());
            }
        }
        Ok(())
    })();
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn request(input: &Path, output: &Path) -> Request {
        Request {
            input: input.to_path_buf(),
            output: output.to_path_buf(),
            password: None,
            overwrite: false,
            limits: Limits::default(),
            media: Media::Image,
            keep_other: true,
            delete_source: false,
            engine: Some("auto".into()),
        }
    }

    #[test]
    fn rejects_unsafe_paths() {
        assert!(safe_rel(Path::new("../x")).is_err());
        assert!(safe_rel(Path::new("C:/x")).is_err());
        assert!(safe_rel(Path::new("CON")).is_err());
    }

    #[test]
    fn recognizes_media_by_content_not_extension() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let file = File::create(input.join("disguised.mp4")).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("photo.jpg", options).unwrap();
        zip.write_all(b"not an image").unwrap();
        zip.start_file("nested/picture.mp4", options).unwrap();
        zip.write_all(b"GIF89a-image-body").unwrap();
        zip.finish().unwrap();
        let mut config = request(&input, &output);
        config.keep_other = false;
        let report = extract(&config).unwrap();
        assert_eq!(report.outputs.len(), 1);
        assert!(output.join("disguised.mp4/nested/picture.mp4").is_file());
        assert!(!output.join("disguised.mp4/photo.jpg").exists());
    }

    #[test]
    fn skip_and_overwrite_conflicts() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let archive = input.join("outer.png");
        let write = |value: &[u8]| {
            let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
            zip.start_file("first.png", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(value).unwrap();
            zip.finish().unwrap();
        };
        write(b"first value");
        let mut config = request(&input, &output);
        extract(&config).unwrap();
        write(b"replacement");
        let report = extract(&config).unwrap();
        assert_eq!(report.skipped, 1);
        assert_eq!(
            fs::read(output.join("outer.png/first.png")).unwrap(),
            b"first value"
        );
        config.overwrite = true;
        extract(&config).unwrap();
        assert_eq!(
            fs::read(output.join("outer.png/first.png")).unwrap(),
            b"replacement"
        );
    }

    #[test]
    fn deletes_source_only_after_successful_output() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let archive = input.join("source.123");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("note.txt", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"kept content").unwrap();
        zip.finish().unwrap();
        let mut config = request(&input, &output);
        config.delete_source = true;
        let report = extract(&config).unwrap();
        assert_eq!(report.outputs.len(), 1);
        assert!(output.join("source.123/note.txt").is_file());
        assert!(!archive.exists());
    }

    #[test]
    fn output_inside_input_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        fs::create_dir_all(&input).unwrap();
        let config = request(&input, &input.join("output"));
        assert!(extract(&config).is_err());
    }

    #[test]
    fn failed_nested_extraction_does_not_delete_source() {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("input");
        let output = temp.path().join("output");
        fs::create_dir_all(&input).unwrap();
        let mut inner_bytes = std::io::Cursor::new(Vec::new());
        {
            let mut inner = zip::ZipWriter::new(&mut inner_bytes);
            inner
                .start_file("image.png", SimpleFileOptions::default())
                .unwrap();
            inner.write_all(b"\x89PNG\r\n\x1a\nbody").unwrap();
            inner.finish().unwrap();
        }
        let archive = input.join("nested.123");
        {
            let mut outer = zip::ZipWriter::new(File::create(&archive).unwrap());
            outer
                .start_file("inner.bin", SimpleFileOptions::default())
                .unwrap();
            outer.write_all(inner_bytes.get_ref()).unwrap();
            outer.finish().unwrap();
        }
        let mut config = request(&input, &output);
        config.delete_source = true;
        config.limits.max_depth = 1;
        assert!(extract(&config).is_err());
        assert!(archive.is_file());
    }
}
