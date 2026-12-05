//! Creating mapped files with real zero bytes, and telling whether a path still names the file
//! a process has open.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes `size` zero bytes at the current position of `file`.
fn write_zeros(file: &mut File, size: u64) -> io::Result<()> {
    let chunk = [0u8; 64 * 1024];
    let mut left = size;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        file.write_all(&chunk[..n])?;
        left -= n as u64;
    }
    Ok(())
}

/// Fills an empty `file` with `size` zero bytes written through `write`, so every page is
/// allocated now. A full disk is then an error here, never a SIGBUS at the first store into a
/// mapping of a hole (Linux ext4 with delayed allocation, tmpfs, macOS APFS).
pub fn fill_with_zeros(file: &mut File, size: u64) -> io::Result<()> {
    write_zeros(file, size)?;
    file.flush()
}

/// Creates `path` holding `size` zero bytes unless something already exists there. Returns
/// true if this call created it.
///
/// The zeros are written to a private file in the same folder first, which is then linked
/// into place, so no process ever sees (or maps) a half-filled file at `path`, and of two
/// processes creating the same file at once exactly one wins. Where hard links are not
/// supported, the private file is renamed into place instead; a racing creator may then
/// replace it, which readers notice through [`FileId`] and reopen.
pub fn create_zeroed(path: &Path, size: u64) -> io::Result<bool> {
    if fs::symlink_metadata(path).is_ok() {
        return Ok(false);
    }
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(
        ".{name}.new-{}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed),
        crate::wall_ns()
    ));
    let filled = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| fill_with_zeros(&mut f, size));
    if let Err(e) = filled {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let placed = match fs::hard_link(&tmp, path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => match fs::symlink_metadata(path) {
            Ok(_) => Ok(false),
            Err(_) => fs::rename(&tmp, path).map(|()| true),
        },
    };
    let _ = fs::remove_file(&tmp);
    placed
}

/// Which file an open handle or a path refers to: (device, inode) on Unix, (volume serial,
/// file index) on Windows. Two paths, or a handle and a path, with equal ids are the same file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    volume: u64,
    index: u64,
}

impl FileId {
    /// The id of an open file.
    pub fn of_file(file: &File) -> io::Result<FileId> {
        imp::of_file(file)
    }

    /// The id of the file `path` names now.
    pub fn of_path(path: &Path) -> io::Result<FileId> {
        imp::of_path(path)
    }
}

/// Whether `path` still names the file whose id is `id`. False when the path now names another
/// file or nothing (it, or a folder on the way to it, was removed); true when it cannot be told
/// (another error), so a passing permission problem never causes a reopen.
pub fn still_at(id: Option<FileId>, path: &Path) -> bool {
    let Some(id) = id else { return true };
    match FileId::of_path(path) {
        Ok(now) => now == id,
        Err(e) => !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory),
    }
}

#[cfg(unix)]
mod imp {
    use super::FileId;
    use std::fs::File;
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    fn id(m: &std::fs::Metadata) -> FileId {
        FileId { volume: m.dev(), index: m.ino() }
    }

    pub fn of_file(file: &File) -> io::Result<FileId> {
        file.metadata().map(|m| id(&m))
    }

    pub fn of_path(path: &Path) -> io::Result<FileId> {
        std::fs::metadata(path).map(|m| id(&m))
    }
}

#[cfg(windows)]
mod imp {
    use super::FileId;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

    pub fn of_file(file: &File) -> io::Result<FileId> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle is a live file handle owned by `file`, and `info` is a properly
        // sized out-parameter.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(FileId {
            volume: u64::from(info.dwVolumeSerialNumber),
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    pub fn of_path(path: &Path) -> io::Result<FileId> {
        // std opens with read, write and delete sharing, so this never gets in anyone's way.
        of_file(&File::open(path)?)
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::FileId;
    use std::fs::File;
    use std::io;
    use std::path::Path;

    pub fn of_file(_file: &File) -> io::Result<FileId> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "file ids are not supported here"))
    }

    pub fn of_path(_path: &Path) -> io::Result<FileId> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "file ids are not supported here"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_file_is_zero_filled_and_allocated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.ring");
        let size = 300_000u64;
        assert!(create_zeroed(&path, size).unwrap());
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len() as u64, size);
        assert!(bytes.iter().all(|&b| b == 0));
        // Real blocks, not a hole: a later store into a mapping cannot meet a full disk.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = fs::metadata(&path).unwrap();
            assert!(m.blocks() * 512 >= size, "only {} bytes allocated", m.blocks() * 512);
        }
        // Nothing left behind but the file itself.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn existing_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.ctl");
        fs::write(&path, b"keep").unwrap();
        assert!(!create_zeroed(&path, 64).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    #[test]
    fn concurrent_creators_produce_one_file() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("x.ring");
            let made: usize = std::thread::scope(|s| {
                let hs: Vec<_> = (0..4).map(|_| s.spawn(|| create_zeroed(&path, 4096).unwrap())).collect();
                hs.into_iter().map(|h| usize::from(h.join().unwrap())).sum()
            });
            assert_eq!(made, 1);
            assert_eq!(fs::metadata(&path).unwrap().len(), 4096);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn missing_folder_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(create_zeroed(&dir.path().join("no/x.ring"), 64).is_err());
    }

    #[test]
    fn ids_tell_files_apart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, b"1").unwrap();
        let f = File::open(&path).unwrap();
        let id = FileId::of_file(&f).unwrap();
        assert_eq!(FileId::of_path(&path).unwrap(), id);
        assert!(still_at(Some(id), &path));
        // Replaced by another file: no longer the same, though the old one is still open.
        fs::remove_file(&path).unwrap();
        assert!(!still_at(Some(id), &path));
        fs::write(&path, b"2").unwrap();
        assert!(!still_at(Some(id), &path));
        // Its folder gone.
        assert!(!still_at(Some(id), &dir.path().join("gone/a")));
        assert!(still_at(None, &path));
    }
}
