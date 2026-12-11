//! Pid files: `<runtime-dir>/<station>/<kind>.pid`, for the processes that publish their pid
//! nowhere else (the fallback player and the library watcher), so a restarted supervisor can
//! find and adopt them instead of starting second copies.
//!
//! The file holds two lines, `pid\nstart-wall-ms\n`, and is written whole (a temporary file in
//! the same folder, then a rename), so a reader never sees half of one. The process removes it
//! on a clean stop ([`PidFile`]'s drop), and only while it still holds its own pid: a newer
//! copy of the process that already replaced it keeps its file. A crashed process leaves its
//! file behind; whoever reads it checks that the pid is alive (and is the right program).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// `<runtime_dir>/<station>/<kind>.pid`. The caller checks the station id (the station id
/// rule keeps it free of path characters); `kind` is `fallback` or `library`.
pub fn pid_file_path(runtime_dir: &Path, station: &str, kind: &str) -> PathBuf {
    runtime_dir.join(station).join(format!("{kind}.pid"))
}

/// What a pid file says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PidRecord {
    pub pid: u32,
    /// Wall-clock milliseconds when the process wrote the file (at its start).
    pub start_wall_ms: u64,
}

/// Reads a pid file. None when it is missing or not two numbers.
pub fn read_pid_file(path: &Path) -> Option<PidRecord> {
    let text = fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    let pid = lines.next()?.trim().parse().ok()?;
    let start_wall_ms = lines.next()?.trim().parse().ok()?;
    Some(PidRecord { pid, start_wall_ms })
}

/// This process's pid file; removed on drop if it still names this process.
#[derive(Debug)]
pub struct PidFile {
    path: PathBuf,
}

impl PidFile {
    /// Writes `path` (making its folder) with this process's pid and the wall clock now.
    pub fn write(path: &Path) -> io::Result<PidFile> {
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir)?;
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let written = (|| {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(format!("{}\n{now_ms}\n", std::process::id()).as_bytes())?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(PidFile { path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        if read_pid_file(&self.path).is_some_and(|r| r.pid == std::process::id()) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_read_and_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = pid_file_path(dir.path(), "wtst", "fallback");
        assert_eq!(path, dir.path().join("wtst").join("fallback.pid"));
        let f = PidFile::write(&path).unwrap();
        let r = read_pid_file(&path).unwrap();
        assert_eq!(r.pid, std::process::id());
        assert!(r.start_wall_ms > 1_700_000_000_000);
        // Nothing but the file itself is left in the folder (no temporary file).
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        drop(f);
        assert!(!path.exists());
    }

    #[test]
    fn a_file_another_process_replaced_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = pid_file_path(dir.path(), "wtst", "library");
        let f = PidFile::write(&path).unwrap();
        fs::write(&path, "4000000\n1\n").unwrap();
        drop(f);
        assert_eq!(read_pid_file(&path), Some(PidRecord { pid: 4_000_000, start_wall_ms: 1 }));
    }

    #[test]
    fn junk_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.pid");
        assert_eq!(read_pid_file(&path), None);
        fs::write(&path, "12\n").unwrap();
        assert_eq!(read_pid_file(&path), None);
        fs::write(&path, "abc\n5\n").unwrap();
        assert_eq!(read_pid_file(&path), None);
    }
}
