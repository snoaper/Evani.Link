//! The receiver's transfer journal (SPEC 6.4 "Receiving" and "Resume", SPEC 5.7
//! "Surviving restarts"; BUILD-PLAN M6).
//!
//! One small append-only file per transfer, in the transfer's staging folder:
//!
//! ```text
//! header   8 bytes  "ELXJRNL1"
//!         32 bytes  manifest digest (crate::manifest::digest)
//! record  10 bytes  tag (1 chunk ok, 2 chunk bad, 3 file done), file u32 LE,
//!                   chunk u32 LE, check byte (xor of the 9 bytes, then ^ 0x5A)
//! ```
//!
//! A chunk is recorded only after its bytes were written to the partial file, so
//! after a crash the journal never claims more than the disk holds (the OS keeps
//! both writes when the process dies). A torn or zeroed tail after a power cut is
//! dropped at the first record whose check byte is wrong, and whatever the journal
//! still gets wrong is caught by the whole-file check before a file is used.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use link_proto::Hash32;

const MAGIC: &[u8; 8] = b"ELXJRNL1";
const HEADER: usize = 8 + 32;
const RECORD: usize = 10;

/// One journal record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Record {
    /// The chunk was written and its hash matched.
    ChunkOk { file: u32, chunk: u32 },
    /// The chunk failed a later check (the whole-file read-back) and is not held.
    ChunkBad { file: u32, chunk: u32 },
    /// The file passed its whole-file check and was moved into place.
    FileDone { file: u32 },
}

impl Record {
    fn encode(&self) -> [u8; RECORD] {
        let (tag, file, chunk) = match *self {
            Record::ChunkOk { file, chunk } => (1u8, file, chunk),
            Record::ChunkBad { file, chunk } => (2u8, file, chunk),
            Record::FileDone { file } => (3u8, file, 0),
        };
        let mut b = [0u8; RECORD];
        b[0] = tag;
        b[1..5].copy_from_slice(&file.to_le_bytes());
        b[5..9].copy_from_slice(&chunk.to_le_bytes());
        b[9] = check(&b[..9]);
        b
    }

    fn decode(b: &[u8]) -> Option<Record> {
        if b.len() != RECORD || b[9] != check(&b[..9]) {
            return None;
        }
        let file = u32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        let chunk = u32::from_le_bytes([b[5], b[6], b[7], b[8]]);
        match b[0] {
            1 => Some(Record::ChunkOk { file, chunk }),
            2 => Some(Record::ChunkBad { file, chunk }),
            3 => Some(Record::FileDone { file }),
            _ => None,
        }
    }
}

fn check(b: &[u8]) -> u8 {
    b.iter().fold(0u8, |a, x| a ^ x) ^ 0x5A
}

/// An open journal, appending.
pub(crate) struct Journal {
    out: BufWriter<File>,
    path: PathBuf,
}

impl Journal {
    /// The journal file in a staging folder.
    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join("journal.bin")
    }

    /// Reads the records of an earlier try, if the journal in `dir` belongs to a
    /// manifest with this digest. `None` if there is none or it is for another one.
    pub fn read_existing(dir: &Path, digest: &Hash32) -> Option<Vec<Record>> {
        let mut bytes = Vec::new();
        File::open(Self::path_in(dir))
            .ok()?
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() < HEADER || &bytes[..8] != MAGIC || &bytes[8..HEADER] != digest {
            return None;
        }
        let mut out = Vec::new();
        for rec in bytes[HEADER..].chunks(RECORD) {
            match Record::decode(rec) {
                Some(r) => out.push(r),
                None => break,
            }
        }
        Some(out)
    }

    /// Opens the journal in `dir` for appending. With `fresh`, any old journal is
    /// replaced by an empty one for `digest`. A journal whose tail was torn is cut
    /// back to its last whole record first.
    pub fn open(dir: &Path, digest: &Hash32, fresh: bool) -> io::Result<Journal> {
        let path = Self::path_in(dir);
        let keep = if fresh {
            None
        } else {
            Self::read_existing(dir, digest)
        };
        let file = match keep {
            Some(records) => {
                let f = OpenOptions::new().read(true).write(true).open(&path)?;
                f.set_len((HEADER + records.len() * RECORD) as u64)?;
                let mut f = f;
                use std::io::Seek;
                f.seek(io::SeekFrom::End(0))?;
                f
            }
            None => {
                let mut f = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&path)?;
                f.write_all(MAGIC)?;
                f.write_all(digest)?;
                f.sync_all()?;
                f
            }
        };
        Ok(Journal {
            out: BufWriter::with_capacity(64 * 1024, file),
            path,
        })
    }

    /// Appends records (buffered; see [`Journal::flush`]).
    pub fn append(&mut self, rec: Record) -> io::Result<()> {
        self.out.write_all(&rec.encode())
    }

    /// Hands buffered records to the OS (they survive the process being killed).
    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    /// Flushes and forces the journal to disk.
    pub fn sync(&mut self) -> io::Result<()> {
        self.out.flush()?;
        self.out.get_ref().sync_data()
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = crate::test_dir("journal").join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn records_round_trip_and_resume() {
        let d = dir("round-trip");
        let digest = [7u8; 32];
        let mut j = Journal::open(&d, &digest, true).unwrap();
        j.append(Record::ChunkOk { file: 0, chunk: 0 }).unwrap();
        j.append(Record::ChunkOk { file: 1, chunk: 5 }).unwrap();
        j.append(Record::ChunkBad { file: 1, chunk: 5 }).unwrap();
        j.append(Record::FileDone { file: 0 }).unwrap();
        j.flush().unwrap();
        drop(j);
        let recs = Journal::read_existing(&d, &digest).unwrap();
        assert_eq!(
            recs,
            vec![
                Record::ChunkOk { file: 0, chunk: 0 },
                Record::ChunkOk { file: 1, chunk: 5 },
                Record::ChunkBad { file: 1, chunk: 5 },
                Record::FileDone { file: 0 },
            ]
        );
        // Another manifest: not reused.
        assert!(Journal::read_existing(&d, &[8u8; 32]).is_none());
        // Reopen and append more.
        let mut j = Journal::open(&d, &digest, false).unwrap();
        j.append(Record::ChunkOk { file: 2, chunk: 1 }).unwrap();
        j.sync().unwrap();
        drop(j);
        assert_eq!(Journal::read_existing(&d, &digest).unwrap().len(), 5);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_torn_tail_is_dropped() {
        let d = dir("torn");
        let digest = [1u8; 32];
        let mut j = Journal::open(&d, &digest, true).unwrap();
        for c in 0..3 {
            j.append(Record::ChunkOk { file: 0, chunk: c }).unwrap();
        }
        j.flush().unwrap();
        drop(j);
        // A power cut leaves half a record and some zeros.
        let mut f = OpenOptions::new()
            .append(true)
            .open(Journal::path_in(&d))
            .unwrap();
        f.write_all(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
            .unwrap();
        drop(f);
        assert_eq!(Journal::read_existing(&d, &digest).unwrap().len(), 3);
        // Reopening cuts the tail, so new records follow the good ones.
        let mut j = Journal::open(&d, &digest, false).unwrap();
        j.append(Record::FileDone { file: 0 }).unwrap();
        j.flush().unwrap();
        drop(j);
        let recs = Journal::read_existing(&d, &digest).unwrap();
        assert_eq!(recs.len(), 4);
        assert_eq!(recs[3], Record::FileDone { file: 0 });
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_damaged_header_is_not_used() {
        let d = dir("header");
        std::fs::write(Journal::path_in(&d), b"not a journal at all, really not").unwrap();
        assert!(Journal::read_existing(&d, &[0u8; 32]).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
