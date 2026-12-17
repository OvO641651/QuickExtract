//! A bounded logical view of a file starting at an embedded archive signature.
use std::{fs::File, io::{self, Read, Seek, SeekFrom}};

pub(super) struct OffsetReader {
    file: File,
    offset: u64,
    len: u64,
    position: u64,
}

impl OffsetReader {
    pub(super) fn new(mut file: File, offset: u64) -> io::Result<Self> {
        let total = file.metadata()?.len();
        if offset > total {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "archive offset beyond file"));
        }
        file.seek(SeekFrom::Start(offset))?;
        Ok(Self { file, offset, len: total - offset, position: 0 })
    }
}

impl Read for OffsetReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.len.saturating_sub(self.position);
        let limit = buf.len().min(remaining.min(usize::MAX as u64) as usize);
        let count = self.file.read(&mut buf[..limit])?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for OffsetReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(at) => i128::from(at),
            SeekFrom::Current(delta) => i128::from(self.position) + i128::from(delta),
            SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
        };
        if target < 0 || target > i128::from(self.len) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek outside embedded archive"));
        }
        let position = target as u64;
        self.file.seek(SeekFrom::Start(self.offset.checked_add(position)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "archive seek overflow"))?))?;
        self.position = position;
        Ok(position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn logical_seek_bounds_and_end() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"prefixbody").unwrap();
        let mut reader = OffsetReader::new(file, 6).unwrap();
        assert_eq!(reader.seek(SeekFrom::End(-1)).unwrap(), 3);
        let mut byte = [0];
        assert_eq!(reader.read(&mut byte).unwrap(), 1);
        assert_eq!(byte[0], b'y');
        assert_eq!(reader.read(&mut byte).unwrap(), 0);
        assert!(reader.seek(SeekFrom::Start(5)).is_err());
        assert!(reader.seek(SeekFrom::Current(-5)).is_err());
        assert_eq!(reader.seek(SeekFrom::Start(0)).unwrap(), 0);
        assert_eq!(reader.read(&mut byte).unwrap(), 1);
        assert_eq!(byte[0], b'b');
    }
    #[test]
    fn rejects_offset_past_eof() {
        let file = tempfile::tempfile().unwrap();
        assert!(OffsetReader::new(file, 1).is_err());
    }
}
