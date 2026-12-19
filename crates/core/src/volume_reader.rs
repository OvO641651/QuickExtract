//! Bounded concatenated reader for ordered archive volumes.
//! It keeps at most one physical file handle open and never enumerates files.
use crate::ExtractError;
use anyhow::Result;
use crc32fast::{hash, Hasher};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    len: u64,
    modified: Option<SystemTime>,
}

fn code(code: &'static str, kind: io::ErrorKind) -> io::Error {
    io::Error::new(kind, ExtractError(code))
}

fn anyhow_code(code: &'static str) -> anyhow::Error {
    anyhow::Error::new(ExtractError(code))
}

fn is_reparse(metadata: &Metadata) -> bool {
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

fn snapshot(path: &Path) -> Result<Snapshot> {
    let mut result = None;
    for ancestor in path.ancestors().filter(|part| !part.as_os_str().is_empty()) {
        let metadata = fs::symlink_metadata(ancestor).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                anyhow_code("VOLUME_ACCESS_DENIED")
            } else {
                anyhow_code("VOLUME_INCOMPLETE")
            }
        })?;
        if is_reparse(&metadata) {
            return Err(anyhow_code("VOLUME_ACCESS_DENIED"));
        }
        if ancestor == path {
            if !metadata.is_file() {
                return Err(anyhow_code("VOLUME_ACCESS_DENIED"));
            }
            result = Some(Snapshot { len: metadata.len(), modified: metadata.modified().ok() });
        } else if !metadata.is_dir() {
            return Err(anyhow_code("VOLUME_ACCESS_DENIED"));
        }
    }
    result.ok_or_else(|| anyhow_code("VOLUME_INCOMPLETE"))
}

fn open_file(path: &Path) -> io::Result<File> {
    File::open(path).map_err(|error| {
        if error.kind() == io::ErrorKind::PermissionDenied {
            code("VOLUME_ACCESS_DENIED", io::ErrorKind::PermissionDenied)
        } else {
            code("VOLUME_INCOMPLETE", io::ErrorKind::UnexpectedEof)
        }
    })
}

/// A logical byte stream made by concatenating the supplied physical files.
/// Paths are consumed in the supplied order; no directory scan or implicit part
/// discovery is performed.
pub(crate) struct VolumeReader {
    paths: Vec<PathBuf>,
    snapshots: Vec<Snapshot>,
    offsets: Vec<u64>,
    total_len: u64,
    position: u64,
    active_index: Option<usize>,
    active: Option<File>,
}

impl VolumeReader {
    pub(crate) fn open(paths: &[PathBuf]) -> Result<Self> {
        if paths.is_empty() {
            return Err(anyhow_code("VOLUME_INCOMPLETE"));
        }
        let mut snapshots = Vec::with_capacity(paths.len());
        let mut offsets = Vec::with_capacity(paths.len());
        let mut total_len = 0u64;
        for path in paths {
            let current = snapshot(path)?;
            offsets.push(total_len);
            total_len = total_len.checked_add(current.len)
                .ok_or_else(|| anyhow_code("VOLUME_INCOMPLETE"))?;
            snapshots.push(current);
        }
        Ok(Self {
            paths: paths.to_vec(), snapshots, offsets, total_len, position: 0,
            active_index: None, active: None,
        })
    }

    fn check_unchanged(&self, index: usize) -> io::Result<()> {
        let current = snapshot(&self.paths[index]).map_err(|error| {
            let kind = error.downcast_ref::<ExtractError>()
                .map(|e| if e.0 == "VOLUME_ACCESS_DENIED" { io::ErrorKind::PermissionDenied } else { io::ErrorKind::UnexpectedEof })
                .unwrap_or(io::ErrorKind::UnexpectedEof);
            io::Error::new(kind, error)
        })?;
        if current != self.snapshots[index] {
            return Err(code("VOLUME_CHECKSUM_FAILED", io::ErrorKind::InvalidData));
        }
        Ok(())
    }

    fn locate(&self, position: u64) -> usize {
        // At a boundary, select the last part starting there; this skips
        // empty parts and selects the next readable part.
        self.offsets.partition_point(|offset| *offset <= position).saturating_sub(1)
    }

    fn activate(&mut self, index: usize) -> io::Result<()> {
        self.check_unchanged(index)?;
        if self.active_index == Some(index) && self.active.is_some() {
            return Ok(());
        }
        self.active = None;
        self.active_index = None;
        let file = open_file(&self.paths[index])?;
        let opened = file.metadata()?;
        if opened.len() != self.snapshots[index].len
            || opened.modified().ok() != self.snapshots[index].modified
        {
            return Err(code("VOLUME_CHECKSUM_FAILED", io::ErrorKind::InvalidData));
        }
        self.active = Some(file);
        self.active_index = Some(index);
        Ok(())
    }

    fn seek_inner(&mut self, position: u64) -> io::Result<()> {
        if position > self.total_len {
            return Err(code("VOLUME_INCOMPLETE", io::ErrorKind::InvalidInput));
        }
        if position == self.total_len {
            self.position = position;
            self.active = None;
            self.active_index = None;
            return Ok(());
        }
        let index = self.locate(position);
        self.activate(index)?;
        let local = position.checked_sub(self.offsets[index])
            .ok_or_else(|| code("VOLUME_INCOMPLETE", io::ErrorKind::InvalidInput))?;
        self.active.as_mut().expect("activated volume").seek(SeekFrom::Start(local))
            .map_err(|error| if error.kind() == io::ErrorKind::PermissionDenied { code("VOLUME_ACCESS_DENIED", error.kind()) } else { code("VOLUME_INCOMPLETE", error.kind()) })?;
        self.position = position;
        Ok(())
    }

    /// Validate a 7z start header, next-header CRC, and exact logical length.
    /// The reader is rewound to position zero after successful validation.
    pub(crate) fn validate_7z(&mut self) -> Result<()> {
        self.seek_inner(0).map_err(anyhow::Error::from)?;
        let mut header = [0u8; 32];
        self.read_exact(&mut header).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                anyhow_code("VOLUME_INCOMPLETE")
            } else {
                error.into()
            }
        })?;
        if header[..6] != [0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c] {
            return Err(anyhow_code("VOLUME_INCOMPLETE"));
        }
        let start_crc = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if hash(&header[12..32]) != start_crc {
            return Err(anyhow_code("VOLUME_CHECKSUM_FAILED"));
        }
        let next_offset = u64::from_le_bytes(header[12..20].try_into().unwrap());
        let next_size = u64::from_le_bytes(header[20..28].try_into().unwrap());
        let next_end = 32u64.checked_add(next_offset).and_then(|v| v.checked_add(next_size))
            .ok_or_else(|| anyhow_code("VOLUME_INCOMPLETE"))?;
        if next_end != self.total_len {
            return Err(anyhow_code("VOLUME_INCOMPLETE"));
        }
        self.seek_inner(32u64.checked_add(next_offset).ok_or_else(|| code("VOLUME_INCOMPLETE", io::ErrorKind::InvalidInput))?)
            .map_err(anyhow::Error::from)?;
        let mut crc = Hasher::new();
        let mut remaining = next_size;
        let mut buffer = [0u8; 65536];
        while remaining != 0 {
            let amount = remaining.min(buffer.len() as u64) as usize;
            self.read_exact(&mut buffer[..amount]).map_err(|error| {
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    anyhow_code("VOLUME_INCOMPLETE")
                } else {
                    error.into()
                }
            })?;
            crc.update(&buffer[..amount]);
            remaining -= amount as u64;
        }
        let next_crc = u32::from_le_bytes(header[28..32].try_into().unwrap());
        if crc.finalize() != next_crc {
            return Err(anyhow_code("VOLUME_CHECKSUM_FAILED"));
        }
        self.seek_inner(0).map_err(anyhow::Error::from)?;
        Ok(())
    }
}

impl Read for VolumeReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.position == self.total_len {
            return Ok(0);
        }
        let index = self.locate(self.position);
        self.activate(index)?;
        let local = self.position - self.offsets[index];
        let available = self.snapshots[index].len.saturating_sub(local);
        if available == 0 {
            return Err(code("VOLUME_INCOMPLETE", io::ErrorKind::UnexpectedEof));
        }
        let amount = output.len().min(usize::try_from(available).unwrap_or(usize::MAX));
        let count = self.active.as_mut().expect("activated volume").read(&mut output[..amount]).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied { code("VOLUME_ACCESS_DENIED", error.kind()) } else { code("VOLUME_INCOMPLETE", error.kind()) }
        })?;
        if count == 0 && amount != 0 {
            return Err(code("VOLUME_INCOMPLETE", io::ErrorKind::UnexpectedEof));
        }
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for VolumeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(value) => i128::from(value),
            SeekFrom::Current(delta) => i128::from(self.position) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.total_len) + i128::from(delta),
        };
        if target < 0 || target > i128::from(self.total_len) {
            return Err(code("VOLUME_INCOMPLETE", io::ErrorKind::InvalidInput));
        }
        self.seek_inner(target as u64)?;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn header(next: &[u8]) -> Vec<u8> {
        let mut value = vec![0u8; 32];
        value[..6].copy_from_slice(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]);
        value[20..28].copy_from_slice(&(next.len() as u64).to_le_bytes());
        value[28..32].copy_from_slice(&hash(next).to_le_bytes());
        let start_crc = hash(&value[12..32]);
        value[8..12].copy_from_slice(&start_crc.to_le_bytes());
        value.extend_from_slice(next);
        value
    }

    #[test]
    fn reads_across_volumes_and_validates_header() {
        let temp = tempfile::tempdir().unwrap();
        let bytes = header(b"next header");
        let split = 19;
        let a = temp.path().join("x.7z.001");
        let b = temp.path().join("x.7z.002");
        fs::write(&a, &bytes[..split]).unwrap();
        fs::write(&b, &bytes[split..]).unwrap();
        let mut reader = VolumeReader::open(&[a, b]).unwrap();
        reader.validate_7z().unwrap();
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        assert_eq!(got, bytes);
        reader.seek(SeekFrom::End(-1)).unwrap();
        let mut tail = [0];
        reader.read_exact(&mut tail).unwrap();
        assert_eq!(tail[0], b'r');
    }

    #[test]
    fn seek_bounds_empty_part_and_change_detection() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("x.7z.001");
        let empty = temp.path().join("x.7z.002");
        let last = temp.path().join("x.7z.003");
        fs::write(&first, b"abc").unwrap();
        fs::write(&empty, []).unwrap();
        fs::write(&last, b"def").unwrap();
        let mut reader = VolumeReader::open(&[first.clone(), empty, last.clone()]).unwrap();
        let mut content = Vec::new();
        reader.read_to_end(&mut content).unwrap();
        assert_eq!(content, b"abcdef");
        assert!(reader.seek(SeekFrom::End(1)).is_err());
        assert!(reader.seek(SeekFrom::Current(-7)).is_err());
        reader.seek(SeekFrom::Start(3)).unwrap();
        let mut one = [0];
        reader.read_exact(&mut one).unwrap();
        assert_eq!(one[0], b'd');
        fs::write(&last, b"changed length").unwrap();
        assert!(reader.seek(SeekFrom::Start(3)).is_err());
        fs::remove_file(&first).unwrap();
        assert!(reader.seek(SeekFrom::Start(0)).is_err());
    }

    #[test]
    fn rejects_truncated_and_bad_crc() {
        let temp = tempfile::tempdir().unwrap();
        let bytes = header(b"next");
        let path = temp.path().join("x.7z");
        fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        let mut reader = VolumeReader::open(&[path]).unwrap();
        assert!(reader.validate_7z().is_err());
        let path = temp.path().join("bad.7z");
        let mut bad = bytes;
        bad[8] ^= 1;
        let mut file = File::create(&path).unwrap();
        file.write_all(&bad).unwrap();
        drop(file);
        let mut reader = VolumeReader::open(&[path]).unwrap();
        let error = reader.validate_7z().unwrap_err();
        assert_eq!(error.downcast_ref::<ExtractError>().unwrap().0, "VOLUME_CHECKSUM_FAILED");
        let path = temp.path().join("bad-next.7z");
        let mut bad = header(b"next");
        *bad.last_mut().unwrap() ^= 1;
        fs::write(&path, bad).unwrap();
        let mut reader = VolumeReader::open(&[path]).unwrap();
        let error = reader.validate_7z().unwrap_err();
        assert_eq!(error.downcast_ref::<ExtractError>().unwrap().0, "VOLUME_CHECKSUM_FAILED");
    }
}
