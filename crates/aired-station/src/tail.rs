//! Following a JSON-lines file that another process appends to and rotates once, to
//! `<name>.1` (aired-output's and aired-engine's events files): [`LineTail`] remembers how far
//! it read and which file that was, so each look reads only what was appended, and a rotation
//! is seen by the file's identity, however long ago it happened.

use aired_ring::FileId;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Bytes read at a time.
const CHUNK: usize = 1 << 20;

/// Where the lines a [`LineTail`] reads go.
pub trait LineSink {
    /// One complete line, without its newline.
    fn line(&mut self, line: &[u8]);
    /// After each chunk of at most 1 MiB (a sink that keeps state may tidy it here).
    fn chunk_done(&mut self) {}
}

impl<F: FnMut(&[u8])> LineSink for F {
    fn line(&mut self, line: &[u8]) {
        self(line);
    }
}

/// A file followed line by line. A line still incomplete at the end of a read once it is
/// longer than `max_line` bytes is skipped whole (up to its newline), so a runaway line cannot
/// grow without bound: no line the readers care about is anywhere near that long.
pub struct LineTail {
    path: PathBuf,
    /// Bytes of the current file read so far, and which file that is (None: none read yet).
    offset: u64,
    file_id: Option<FileId>,
    /// The start of a line not yet complete.
    partial: Vec<u8>,
    /// Inside a line too long (or cut by where reading began): skipped up to its newline.
    skipping: bool,
    max_line: usize,
}

impl LineTail {
    /// A tail of `path` that has read nothing yet.
    pub fn new(path: PathBuf, max_line: usize) -> LineTail {
        LineTail { path, offset: 0, file_id: None, partial: Vec::new(), skipping: false, max_line }
    }

    /// The file followed.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn rotated(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".1");
        PathBuf::from(p)
    }

    /// Reads `<path>.1` and then `path`, each from its start.
    pub fn read_all(&mut self, sink: &mut dyn LineSink) -> io::Result<()> {
        self.read_file(&self.rotated(), 0, sink)?;
        self.partial.clear();
        self.skipping = false;
        (self.offset, self.file_id) = self.read_file(&self.path.clone(), 0, sink)?;
        Ok(())
    }

    /// Reads the last `back` bytes of `path` (not `.1`), the line cut by where that starts
    /// left out.
    pub fn read_last(&mut self, back: u64, sink: &mut dyn LineSink) -> io::Result<()> {
        let len = match fs::metadata(&self.path) {
            Ok(m) => m.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let from = len.saturating_sub(back);
        self.partial.clear();
        // Mid-file: read from the byte before, skipping up to the first newline, so a line that
        // starts exactly at `from` is read whole and one cut by it is left out.
        self.skipping = from > 0;
        (self.offset, self.file_id) = self.read_file(&self.path.clone(), from.saturating_sub(1), sink)?;
        Ok(())
    }

    /// Reads `path` from `from` to its end; returns where it stopped (`from` if missing) and
    /// which file it read.
    fn read_file(&mut self, path: &Path, from: u64, sink: &mut dyn LineSink) -> io::Result<(u64, Option<FileId>)> {
        let mut f = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((from, None)),
            Err(e) => return Err(e),
        };
        let id = FileId::of_file(&f).ok();
        f.seek(SeekFrom::Start(from))?;
        let mut buf = vec![0u8; CHUNK];
        let mut at = from;
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                return Ok((at, id));
            }
            at += n as u64;
            let mut rest = &buf[..n];
            while let Some(i) = rest.iter().position(|&b| b == b'\n') {
                if self.skipping {
                    self.skipping = false;
                } else if self.partial.is_empty() {
                    sink.line(&rest[..i]);
                } else {
                    let mut line = std::mem::take(&mut self.partial);
                    line.extend_from_slice(&rest[..i]);
                    sink.line(&line);
                }
                rest = &rest[i + 1..];
            }
            if !self.skipping {
                self.partial.extend_from_slice(rest);
                if self.partial.len() > self.max_line {
                    self.partial = Vec::new();
                    self.skipping = true;
                }
            }
            sink.chunk_done();
        }
    }

    /// Reads what was appended since the last look. A rotation (the path names another file,
    /// or a shorter one) is seen however long ago it happened: the rest of the file read
    /// before is read from `.1` when that is still it, then the new file from its start.
    pub fn read_new(&mut self, sink: &mut dyn LineSink) -> io::Result<()> {
        let (len, now_id) = match fs::metadata(&self.path) {
            Ok(m) => (m.len(), FileId::of_path(&self.path).ok()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (0, None),
            Err(e) => return Err(e),
        };
        let replaced = matches!((self.file_id, now_id), (Some(was), Some(now)) if was != now);
        if replaced || len < self.offset {
            let rotated = self.rotated();
            if self.file_id.is_none() || FileId::of_path(&rotated).ok() == self.file_id {
                self.read_file(&rotated, self.offset, sink)?;
            }
            self.partial.clear();
            self.skipping = false;
            self.offset = 0;
            self.file_id = None;
        }
        let (end, id) = self.read_file(&self.path.clone(), self.offset, sink)?;
        self.offset = end;
        if id.is_some() {
            self.file_id = id;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn append(path: &Path, text: &str) {
        fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
    }

    fn lines(t: &mut LineTail, how: impl FnOnce(&mut LineTail, &mut dyn LineSink) -> io::Result<()>) -> Vec<String> {
        let mut got = Vec::new();
        let mut sink = |l: &[u8]| got.push(String::from_utf8_lossy(l).into_owned());
        how(t, &mut sink).unwrap();
        got
    }

    #[test]
    fn follows_appends_and_a_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.events.jsonl");
        let mut t = LineTail::new(path.clone(), 1024);
        assert!(lines(&mut t, |t, s| t.read_all(s)).is_empty());
        append(&path, "one\ntw");
        assert_eq!(lines(&mut t, |t, s| t.read_new(s)), ["one"]);
        append(&path, "o\nthree\n");
        // Rotated: the rest of the old file is read from `.1`, then the new one.
        fs::rename(&path, dir.path().join("x.events.jsonl.1")).unwrap();
        append(&dir.path().join("x.events.jsonl.1"), "four\n");
        append(&path, "five\n");
        assert_eq!(lines(&mut t, |t, s| t.read_new(s)), ["two", "three", "four", "five"]);
        assert!(lines(&mut t, |t, s| t.read_new(s)).is_empty());
    }

    #[test]
    fn read_last_leaves_out_the_cut_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        append(&path, "aaaaaaaaaa\nbb\ncc\n");
        let mut t = LineTail::new(path.clone(), 8);
        assert_eq!(lines(&mut t, |t, s| t.read_last(5, s)), ["cc"]);
        let mut t = LineTail::new(path.clone(), 8);
        assert_eq!(lines(&mut t, |t, s| t.read_last(6, s)), ["bb", "cc"]);
        append(&path, "dd\n");
        assert_eq!(lines(&mut t, |t, s| t.read_new(s)), ["dd"]);
    }
}
