//! A bounded logical ZIP view for archives embedded after long media prefixes.
use std::io::{self, Read, Seek, SeekFrom};
use zip::{result::{ZipError, ZipResult}, ZipArchive};

pub(crate) struct Window<R> {
    reader: R,
    start: u64,
    end: u64,
    position: u64,
}

impl<R: Read + Seek> Window<R> {
    fn new(mut reader: R, start: u64, end: u64) -> io::Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        if start >= end || end > len {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid ZIP bounds"));
        }
        reader.seek(SeekFrom::Start(start))?;
        Ok(Self { reader, start, end, position: 0 })
    }
}

impl<R: Read + Seek> Read for Window<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = (self.end - self.start).saturating_sub(self.position);
        let limit = remaining.min(buf.len() as u64) as usize;
        let count = self.reader.read(&mut buf[..limit])?;
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for Window<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let len = (self.end - self.start) as i128;
        let next = match pos {
            SeekFrom::Start(value) => value as i128,
            SeekFrom::Current(value) => self.position as i128 + value as i128,
            SeekFrom::End(value) => len + value as i128,
        };
        if !(0..=len).contains(&next) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "ZIP window seek out of bounds"));
        }
        self.position = next as u64;
        self.reader.seek(SeekFrom::Start(self.start + self.position))?;
        Ok(self.position)
    }
}

fn invalid() -> ZipError { ZipError::InvalidArchive("invalid ZIP window".into()) }

/// First try the normal ZIP reader; only a validated fallback scans for a long prefix.
pub(crate) fn open<R: Read + Seek>(mut reader: R) -> ZipResult<ZipArchive<Window<R>>> {
    let len = reader.seek(SeekFrom::End(0))?;
    if len == 0 { return Err(invalid()); }
    // Inspect the bounded tail first. Most extracted media have no EOCD; avoid
    // asking zip to scan their entire contents in search of a non-existent ZIP.
    // Trailing bytes are capped to avoid classifying arbitrary embedded data.
    let tail_len = len.min(1024 * 1024);
    reader.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    reader.read_exact(&mut tail)?;
    let ends: Vec<u64> = tail.windows(22).enumerate().filter_map(|(i, data)| {
        if !data.starts_with(b"PK\x05\x06") { return None; }
        let end = (len - tail_len) + i as u64 + 22 + u16::from_le_bytes([data[20], data[21]]) as u64;
        (end <= len && len - end <= 256 * 1024).then_some(end)
    }).collect();
    if ends.is_empty() { return Err(invalid()); }
    let mut normal = Window::new(&mut reader, 0, len)?;
    if let Ok(mut archive) = ZipArchive::new(&mut normal) {
        if (0..archive.len()).all(|i| archive.by_index_raw(i).is_ok()) {
            return ZipArchive::new(Window::new(reader, 0, len)?);
        }
    }
    let mut candidates = vec![0u64];
    let mut head = [0u8; 16];
    reader.seek(SeekFrom::Start(0))?;
    let count = reader.read(&mut head)?;
    // A large unrelated file with ZIP-shaped tail data is not a supported
    // archive unless a local header is present within our bounded prefix.
    if count == 0 { return Err(invalid()); }
    // Look for local ZIP headers in a streaming read. ZipArchive validates the
    // central directory; probing a signature alone never establishes a ZIP.
    let mut offset = 0u64;
    let mut block = vec![0u8; 65539];
    while offset < len.saturating_sub(4).min(128 * 1024 * 1024) {
        let size = (len - offset).min(block.len() as u64) as usize;
        reader.seek(SeekFrom::Start(offset))?;
        reader.read_exact(&mut block[..size])?;
        for (index, bytes) in block[..size].windows(4).enumerate() {
            if bytes == b"PK\x03\x04" && candidates.len() < 1024 {
                candidates.push(offset + index as u64);
            }
        }
        offset += size.saturating_sub(3) as u64;
        if candidates.len() >= 1024 || offset > 128 * 1024 * 1024 { break; }
    }
    for &end in ends.iter().rev() {
        for &start in &candidates {
            if start >= end { continue; }
            // Avoid consuming unrelated media: a nonzero candidate must start
            // at a genuine local header and its ZIP must contain a real entry.
            let mut probe = Window::new(&mut reader, start, end)?;
            if let Ok(mut archive) = ZipArchive::new(&mut probe) {
                if archive.len() == 0 && start != 0 { continue; }
                if (0..archive.len()).all(|i| archive.by_index_raw(i).is_ok()) {
                    return ZipArchive::new(Window::new(reader, start, end)?);
                }
            }
        }
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Write};
    #[test]
    fn long_prefix_and_comment_with_trailing_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("archive.bin");
        let inner = temp.path().join("inner.zip");
        let mut zip = zip::ZipWriter::new(File::create(&inner).unwrap());
        zip.start_file("file.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"payload").unwrap();
        zip.finish().unwrap();
        let mut file = File::create(&path).unwrap();
        file.write_all(&vec![b'X'; 8_000_000]).unwrap();
        file.write_all(&std::fs::read(&inner).unwrap()).unwrap();
        let mut archive = open(File::open(&path).unwrap()).unwrap();
        let mut member = archive.by_index(0).unwrap();
        let mut bytes = Vec::new();
        member.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"payload");
    }
}
