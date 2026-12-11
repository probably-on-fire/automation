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
    /// Lines were (or may have been) written that this tail could not read: the file read
    /// before was rotated away twice between two looks, or rotated while both files were
    /// being read from the start. The lines that follow do not follow the ones before. A sink
    /// whose lines build on one another must not join them across this.
    fn lost(&mut self) {}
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

    /// Reads `<path>.1` and then `path`, each from its start. If a rotation happened between
    /// the two (the `.1` there once `path` is open is not the one read), the file that was
    /// `path` in between may not have been read: the sink is told ([`LineSink::lost`]).
    pub fn read_all(&mut self, sink: &mut dyn LineSink) -> io::Result<()> {
        let rotated = self.rotated();
        let (_, read_id) = self.read_file(&rotated, 0, sink)?;
        self.partial.clear();
        self.skipping = false;
        let current = open(&self.path)?;
        if FileId::of_path(&rotated).ok() != read_id {
            sink.lost();
        }
        (self.offset, self.file_id) = match current {
            Some((f, id)) => (self.read_open(f, 0, sink)?, id),
            None => (0, None),
        };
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
        match open(path)? {
            Some((f, id)) => Ok((self.read_open(f, from, sink)?, id)),
            None => Ok((from, None)),
        }
    }

    /// Reads the open file `f` from `from` to its end; returns where it stopped.
    fn read_open(&mut self, mut f: File, from: u64, sink: &mut dyn LineSink) -> io::Result<u64> {
        f.seek(SeekFrom::Start(from))?;
        let mut buf = vec![0u8; CHUNK];
        let mut at = from;
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                return Ok(at);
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
            } else {
                // The file read before is no longer `.1` (rotated away twice since the last
                // look): its rest, and maybe a whole file after it, were never read.
                sink.lost();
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

/// Opens `path` for reading with its identity; None when it is not there.
fn open(path: &Path) -> io::Result<Option<(File, Option<FileId>)>> {
    match File::open(path) {
        Ok(f) => {
            let id = FileId::of_file(&f).ok();
            Ok(Some((f, id)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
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

    /// Two rotations between two looks: the rest of the file read before is gone. The sink is
    /// told before the new file's lines, so it cannot join them to the old ones.
    #[test]
    fn two_rotations_between_looks_are_reported_as_lost() {
        struct Sink(Vec<String>);
        impl LineSink for Sink {
            fn line(&mut self, l: &[u8]) {
                self.0.push(String::from_utf8_lossy(l).into_owned());
            }
            fn lost(&mut self) {
                self.0.push("LOST".into());
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.events.jsonl");
        let old = dir.path().join("x.events.jsonl.1");
        let mut t = LineTail::new(path.clone(), 1024);
        append(&path, "one
");
        let mut sink = Sink(Vec::new());
        t.read_all(&mut sink).unwrap();
        // One rotation: nothing lost.
        append(&path, "two
");
        fs::rename(&path, &old).unwrap();
        append(&path, "three
");
        t.read_new(&mut sink).unwrap();
        assert_eq!(sink.0, ["one", "two", "three"]);
        // Two: "four" (the rest of the file read before) and "five" were never read.
        append(&path, "four
");
        fs::rename(&path, &old).unwrap();
        append(&path, "five
");
        fs::rename(&path, &old).unwrap();
        append(&path, "six
");
        t.read_new(&mut sink).unwrap();
        assert_eq!(sink.0, ["one", "two", "three", "LOST", "six"]);
        t.read_new(&mut sink).unwrap();
        assert_eq!(sink.0.len(), 5);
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
