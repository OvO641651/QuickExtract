//! Native streaming ZIP/7z archive creation. No password is ever passed to a process.
use anyhow::{anyhow, bail, Context, Result};
use sevenz_rust2::{encoder_options::{AesEncoderOptions, Lzma2Options}, ArchiveEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, fs::{self, File}, io::Read, path::{Component, Path, PathBuf}};
use zip::{write::SimpleFileOptions, AesMode, CompressionMethod, ZipArchive, ZipWriter};

struct Source {
    path: PathBuf,
    name: String,
    directory: bool,
    len: u64,
    digest: Option<[u8; 32]>,
}

fn digest(mut reader: impl Read) -> Result<(u64, [u8; 32])> {
    let mut hash = Sha256::new();
    let mut len = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 { break; }
        len = len.checked_add(n as u64).ok_or_else(|| anyhow!("file size overflow"))?;
        hash.update(&buf[..n]);
    }
    Ok((len, hash.finalize().into()))
}

fn archive_name(value: &str) -> Result<String> {
    // Explicitly reject backslashes even on Unix: archive names are portable slash paths.
    if value.contains('\\') || value.contains('\0') { bail!("invalid archive member name"); }
    let path = Path::new(value.trim_end_matches('/'));
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| anyhow!("non-UTF8 archive member name"))?;
                if part.is_empty() || part.ends_with(' ') || part.ends_with('.') || part.contains(':') || part.chars().any(char::is_control) ||
                    ["CON", "PRN", "AUX", "NUL", "COM1", "LPT1"].iter().any(|reserved| part.eq_ignore_ascii_case(reserved)) {
                    bail!("unsafe archive member name");
                }
                parts.push(part);
            }
            _ => bail!("absolute or non-canonical archive member name"),
        }
    }
    if parts.is_empty() { bail!("empty archive member name"); }
    Ok(parts.join("/"))
}

fn compressed_already(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "zip" | "7z" | "rar" | "gz" | "bz2" | "xz" | "zst" | "png" | "jpg" | "jpeg" | "webp" | "gif" | "heic" | "mp3" | "aac" | "ogg" | "mp4" | "mkv" | "webm" | "mov" | "pdf")
}

fn level(compression: &str) -> Result<u32> {
    match compression {
        "smart" | "normal" => Ok(6),
        "store" => Ok(0),
        "fast" => Ok(1),
        "high" => Ok(8),
        "max" => Ok(9),
        _ => bail!("unsupported compression preset"),
    }
}

fn prepare(entries: &[(PathBuf, String)], dest: &Path) -> Result<Vec<Source>> {
    let mut sources = Vec::with_capacity(entries.len());
    let mut seen = std::collections::HashSet::new();
    for (path, name) in entries {
        if !path.is_absolute() { bail!("source path must be absolute"); }
        let clean = archive_name(name)?;
        if !seen.insert(clean.clone()) { bail!("duplicate archive member: {clean}"); }
        let metadata = fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?;
        if metadata.file_type().is_symlink() || !(metadata.is_file() || metadata.is_dir()) { bail!("source must be an ordinary file or directory"); }
        if metadata.is_file() && fs::canonicalize(path)? == fs::canonicalize(dest).unwrap_or_default() { bail!("destination cannot be a source"); }
        let (len, digest) = if metadata.is_file() {
            let (len, digest) = digest(File::open(path)?)?;
            (len, Some(digest))
        } else { (0, None) };
        sources.push(Source { path: path.clone(), name: clean, directory: metadata.is_dir(), len, digest });
    }
    Ok(sources)
}

fn write_zip(file: File, sources: &[Source], compression: &str, level: u32, password: Option<&str>) -> Result<()> {
    let mut archive = ZipWriter::new(file);
    for source in sources {
        if source.directory {
            archive.add_directory(format!("{}/", source.name), SimpleFileOptions::default())?;
            continue;
        }
        let store = level == 0 || (compression == "smart" && compressed_already(&source.name));
        let options = SimpleFileOptions::default()
            .compression_method(if store { CompressionMethod::Stored } else { CompressionMethod::Deflated })
            .compression_level(if store { None } else { Some(level as i64) })
            // Reserve ZIP64 headers even when the compressed stream grows past 4 GiB.
            .large_file(true);
        if let Some(password) = password {
            archive.start_file(&source.name, options.with_aes_encryption(AesMode::Aes256, password))?;
        } else {
            archive.start_file(&source.name, options)?;
        }
        std::io::copy(&mut File::open(&source.path)?, &mut archive)?;
    }
    archive.finish()?.sync_all()?;
    Ok(())
}

fn methods(store: bool, level: u32, password: Option<&str>) -> Vec<EncoderConfiguration> {
    let mut methods = Vec::new();
    if let Some(password) = password {
        methods.push(AesEncoderOptions::new(Password::new(password)).into());
    }
    methods.push(if store { EncoderMethod::COPY.into() } else { Lzma2Options::from_level(level).into() });
    methods
}

fn write_7z(file: File, sources: &[Source], compression: &str, level: u32, password: Option<&str>, encrypt_header: bool) -> Result<()> {
    let mut archive = ArchiveWriter::new(file)?;
    archive.set_encrypt_header(encrypt_header);
    for source in sources {
        if source.directory {
            archive.push_archive_entry::<File>(ArchiveEntry::new_directory(&source.name), None)?;
        } else {
            let store = level == 0 || (compression == "smart" && compressed_already(&source.name));
            archive.set_content_methods(methods(store, level, password));
            archive.push_archive_entry(ArchiveEntry::from_path(&source.path, source.name.clone()), Some(File::open(&source.path)?))?;
        }
    }
    // With no file streams the writer otherwise has no AES method to encrypt its header.
    if password.is_some() && !sources.iter().any(|s| !s.directory) {
        archive.set_content_methods(methods(level == 0, level, password));
    }
    archive.finish()?.sync_all()?;
    Ok(())
}

fn validate_zip(path: &Path, sources: &[Source], password: Option<&str>) -> Result<()> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    if archive.len() != sources.len() { bail!("ZIP member count mismatch"); }
    for (index, source) in sources.iter().enumerate() {
        let mut entry = match password {
            Some(password) if !source.directory => archive.by_index_decrypt(index, password.as_bytes())?,
            _ => archive.by_index(index)?,
        };
        if entry.name().trim_end_matches('/') != source.name || entry.is_dir() != source.directory { bail!("ZIP member mismatch"); }
        if !source.directory {
            let (len, hash) = digest(&mut entry)?;
            if len != source.len || Some(hash) != source.digest { bail!("ZIP member content mismatch"); }
        }
    }
    Ok(())
}

fn validate_7z(path: &Path, sources: &[Source], password: Option<&str>) -> Result<()> {
    let mut expected: HashMap<_, _> = sources.iter().map(|s| (s.name.as_str(), s)).collect();
    let mut archive = ArchiveReader::open(path, password.map(Password::new).unwrap_or_else(Password::empty))?;
    archive.for_each_entries(|entry, reader| {
        let source = expected.remove(entry.name()).ok_or_else(|| sevenz_rust2::Error::from(std::io::Error::other("unexpected 7z member")))?;
        if entry.is_directory() != source.directory { return Err(std::io::Error::other("7z directory mismatch").into()); }
        if !source.directory {
            let (len, hash) = digest(reader).map_err(|e| std::io::Error::other(e.to_string()))?;
            if len != source.len || Some(hash) != source.digest { return Err(std::io::Error::other("7z member content mismatch").into()); }
        }
        Ok(true)
    })?;
    if !expected.is_empty() { bail!("7z members missing"); }
    Ok(())
}

/// Write and verify a ZIP or 7z archive using only native Rust codecs. `entries`
/// contain already-expanded regular files and empty directories; source paths must
/// be absolute. ZIP stores member names unencrypted even when AES-256 is enabled.
/// On failure the temporary archive is removed and an existing destination is untouched.
/// `encrypt_header` is supported only for password-protected 7z archives.
pub fn create(dest: &Path, format: &str, compression: &str, password: Option<&str>, encrypt_header: bool, entries: &[(PathBuf, String)]) -> Result<()> {
    if !matches!(format, "zip" | "7z") { bail!("unsupported archive format"); }
    let level = level(compression)?;
    if password.is_some_and(str::is_empty) { bail!("empty password is not allowed"); }
    if password.is_some() && !entries.iter().any(|(path, _)| path.is_file()) && !(format == "7z" && encrypt_header) {
        bail!("cannot encrypt a directory-only archive without encrypted headers");
    }
    if encrypt_header && (format != "7z" || password.is_none()) { bail!("header encryption requires a password-protected 7z archive"); }
    let parent = dest.parent().filter(|path| !path.as_os_str().is_empty()).ok_or_else(|| anyhow!("archive needs a parent directory"))?;
    let sources = prepare(entries, dest)?;
    if dest.exists() { bail!("archive destination already exists"); }
    let stage = tempfile::Builder::new().prefix(".qe-create-").tempfile_in(parent)?;
    let path = stage.path().to_path_buf();
    let file = stage.reopen()?;
    let result = (|| {
        match format {
            "zip" => { write_zip(file, &sources, compression, level, password)?; validate_zip(&path, &sources, password)?; }
            _ => { write_7z(file, &sources, compression, level, password, encrypt_header)?; validate_7z(&path, &sources, password)?; }
        }
        // Persist without replacing an unrelated archive that appeared during encoding.
        stage.persist_noclobber(dest).map_err(|error| error.error).with_context(|| format!("publish archive {}", dest.display()))?;
        Ok(())
    })();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_roundtrip_and_wrong_password() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("中文 空格.txt");
        fs::write(&file, "sample contents 中文".repeat(300))?;
        let media = temp.path().join("已压缩.png");
        fs::write(&media, b"\x89PNG\r\n\x1a\nhello")?;
        let empty = temp.path().join("空 文件夹");
        fs::create_dir(&empty)?;
        let entries = vec![(file, "文档/中文 空格.txt".into()), (media, "已压缩.png".into()), (empty, "文档/空 文件夹".into())];
        for format in ["zip", "7z"] {
            for password in [None, Some("强 密码🌟")] {
                let path = temp.path().join(format!("{format}-{}.custom", password.is_some()));
                create(&path, format, "smart", password, format == "7z" && password.is_some(), &entries)?;
                assert!(path.is_file());
                if password.is_some() {
                    assert!(match format {
                        "zip" => validate_zip(&path, &entries_to_sources(&entries)?, Some("wrong")),
                        _ => validate_7z(&path, &entries_to_sources(&entries)?, Some("wrong")),
                    }.is_err());
                }
            }
        }
        Ok(())
    }
    fn entries_to_sources(entries: &[(PathBuf, String)]) -> Result<Vec<Source>> { prepare(entries, Path::new("unrelated")) }

    #[test]
    fn rejects_invalid_or_unsupported_options_without_plaintext_fallback() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let input = temp.path().join("file");
        fs::write(&input, b"abc")?;
        let entries = [(input, "safe".into())];
        let dest = temp.path().join("out.bin");
        assert!(create(&dest, "zip", "normal", Some("pass"), true, &entries).is_err());
        assert!(create(&dest, "7z", "invalid", None, false, &entries).is_err());
        assert!(!dest.exists());
        Ok(())
    }
}
