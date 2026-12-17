//! In-process encrypted 7z extraction: never place a user's secret in a process argument.
use crate::{safe_rel, ExtractError};
use anyhow::{anyhow, Result};
use sevenz_rust2::{ArchiveReader, Error as SevenError, Password};
use std::{fs::File, io::Write, path::{Path, PathBuf}};

fn classify(error: SevenError, has_password: bool) -> anyhow::Error {
    match error {
        SevenError::PasswordRequired => ExtractError("PASSWORD_REQUIRED").into(),
        SevenError::MaybeBadPassword(_) if has_password => ExtractError("DECRYPTION_FAILED").into(),
        SevenError::MaybeBadPassword(_) => ExtractError("PASSWORD_REQUIRED").into(),
        SevenError::ChecksumVerificationFailed | SevenError::NextHeaderCrcMismatch if has_password =>
            ExtractError("DECRYPTION_FAILED").into(),
        SevenError::EntryLimitExceeded { .. }
        | SevenError::TotalSizeLimitExceeded { .. }
        | SevenError::MaxMemLimited { .. } => ExtractError("RESOURCE_LIMIT").into(),
        SevenError::UnsupportedCompressionMethod(_) | SevenError::Unsupported(_) => ExtractError("UNSUPPORTED_FORMAT").into(),
        SevenError::Io(io, _) => io.into(),
        _ => ExtractError("ARCHIVE_CORRUPTED").into(),
    }
}

/// Decode a 7z to an owned stage and validate all entries before publishing any result.
/// `remaining_bytes` and `remaining_entries` include previously unpacked archives.
pub(super) fn unpack(
    src: &Path,
    stage: &Path,
    password: Option<&str>,
    remaining_bytes: u64,
    remaining_entries: u64,
) -> Result<(Vec<(PathBuf, PathBuf)>, u64, bool)> {
    let secret = password.filter(|s| !s.is_empty());
    let mut reader = ArchiveReader::open(src, secret.map(Password::new).unwrap_or_else(Password::empty))
        .map_err(|e| classify(e, secret.is_some()))?;
    let archive = reader.archive();
    if archive.files.len() as u64 > remaining_entries
        || archive.files.iter().try_fold(0u64, |total, file| total.checked_add(file.size))
            .is_none_or(|total| total > remaining_bytes)
    {
        return Err(ExtractError("RESOURCE_LIMIT").into());
    }
    // The archive controls path names and attributes. Reject path traversal, symlinks,
    // Windows reparse points and POSIX symlinks even when extraction would ignore them.
    let mut paths = Vec::with_capacity(archive.files.len());
    let mut encrypted = false;
    for (index, entry) in archive.files.iter().enumerate() {
        let rel = safe_rel(Path::new(&entry.name))?;
        if entry.has_windows_attributes {
            let attributes = entry.windows_attributes;
            if attributes & 0x400 != 0 || ((attributes >> 16) & 0o170000) == 0o120000 {
                return Err(anyhow!("archive contains link or reparse point"));
            }
        }
        encrypted |= archive.is_file_encrypted(index);
        paths.push(rel);
    }
    let mut completed = Vec::new();
    let mut written = 0u64;
    let mut index = 0usize;
    let mut callback_error = None;
    let decoded = reader.for_each_entries(|entry, input| {
        let current = index;
        index += 1;
        if entry.is_anti_item || entry.is_directory {
            return Ok(true);
        }
        let operation = (|| -> Result<()> {
            let target = stage.join(format!("{current}.part"));
            let mut out = File::create(&target)?;
            let mut buffer = vec![0u8; 65536];
            loop {
                let count = input.read(&mut buffer)?;
                if count == 0 { break; }
                written = written.checked_add(count as u64).ok_or(ExtractError("RESOURCE_LIMIT"))?;
                if written > remaining_bytes { return Err(ExtractError("RESOURCE_LIMIT").into()); }
                out.write_all(&buffer[..count])?;
            }
            completed.push((target, paths[current].clone()));
            Ok(())
        })();
        if let Err(error) = operation {
            callback_error = Some(error);
            return Err(SevenError::from(std::io::Error::other("failed to stage 7z entry")));
        }
        Ok(true)
    });
    if let Some(error) = callback_error { return Err(error); }
    decoded.map_err(|e| classify(e, secret.is_some()))?;
    Ok((completed, written, encrypted && secret.is_some()))
}
