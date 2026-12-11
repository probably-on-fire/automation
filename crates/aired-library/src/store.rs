//! The library's own converted copies of its audio: `<station-dir>/store/<2 hex>/<16 hex>.wav`,
//! one per ok row. Old copies are kept for [`KEEP_OLD_NS`] after the row that named them is
//! superseded or removed, so an engine that looked a file up a moment ago can still open it.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::index::{Index, Row, Status};

/// The folder of converted files inside a station directory.
pub const STORE_DIR: &str = "store";
/// How long a superseded or removed row's file (and any file no row names) is kept: 8 days,
/// a day more than the longest a stretch can stay on air (the planner's 7-day look-back), so
/// a stretch that can still be on air can open every file it resolved when it started.
pub const KEEP_OLD_NS: u64 = 8 * 24 * 3600 * 1_000_000_000;
/// Free space that must remain after a conversion, on top of 12 times the source's size.
pub const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The store file name for version `version` of `path`: FNV-1a 64 of `"path\0version"`, as 16
/// hex digits, in a folder named by the first two.
pub fn store_name(path: &str, version: u64) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: u8| {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    };
    path.bytes().for_each(&mut eat);
    eat(0);
    version.to_string().bytes().for_each(&mut eat);
    let hex = format!("{h:016x}");
    format!("{}/{hex}.wav", &hex[..2])
}

/// Bytes available to this process on the volume holding `dir`.
#[cfg(unix)]
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(dir.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c` is a valid NUL-terminated path and `st` is a properly sized out-parameter.
    if unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs returned 0, so it filled the structure.
    let st = unsafe { st.assume_init() };
    Ok((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// Bytes available to this process on the volume holding `dir`.
#[cfg(windows)]
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::PCWSTR;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call; `free` is a valid out-parameter.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(free)
}

fn files_in(store: &Path) -> io::Result<Vec<(PathBuf, String)>> {
    let mut out = Vec::new();
    let top = match fs::read_dir(store) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for sub in top {
        let sub = sub?;
        if !sub.file_type()?.is_dir() {
            continue;
        }
        let dir = sub.file_name().to_string_lossy().into_owned();
        for f in fs::read_dir(sub.path())? {
            let f = f?;
            if f.file_type()?.is_file() {
                out.push((f.path(), format!("{dir}/{}", f.file_name().to_string_lossy())));
            }
        }
    }
    Ok(out)
}

/// The paths whose newest row is ok but whose store file is not there (lost in a power cut
/// between the conversion's rename and the row being committed, or deleted from outside). The
/// engines cannot play such a file; a scan told about it converts the source again as a new
/// version ([`crate::WatchMemory::convert_again`]; a one-shot scan looks for itself).
///
/// A store folder that is not there, or that holds nothing at all while the index names
/// [`crate::MASS_REMOVAL_MIN`] files or more, is taken for a disk that is away (an unmounted
/// disk shows as a missing or an empty folder), not for that many lost files: nothing is
/// reported, so the whole library is not converted again into the wrong place. (A store
/// emptied on purpose is filled again once any one file is back in it, or after the index
/// file is deleted too.)
pub fn missing_store_files(station_dir: &Path, index: &Index) -> io::Result<Vec<String>> {
    let store = station_dir.join(STORE_DIR);
    let empty = match fs::read_dir(&store) {
        Ok(mut entries) => entries.next().is_none(),
        // Not there, or cannot be read: cannot tell.
        Err(_) => return Ok(Vec::new()),
    };
    let rows = index.rows(u64::MAX).map_err(io::Error::other)?;
    let mut missing = Vec::new();
    for row in rows {
        let (Status::Ok, Some(file)) = (&row.status, &row.store_file) else { continue };
        match fs::metadata(store.join(file)) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing.push(row.path),
            // Cannot tell (a share that is away): not "missing".
            Err(_) => {}
        }
    }
    if empty && missing.len() >= crate::MASS_REMOVAL_MIN {
        return Ok(Vec::new());
    }
    Ok(missing)
}

/// Deletes the store files of rows superseded or removed more than [`KEEP_OLD_NS`] before
/// `now_ns`, and any file in `store/` that no row names and is older than [`KEEP_OLD_NS`] (a
/// conversion in progress is younger). A file is never deleted while a row that is not yet
/// superseded for that long names it, nor if it is the file of a path's newest row (when ok). Returns the number of files deleted.
pub fn sweep(station_dir: &Path, index: &Index, now_ns: u64) -> io::Result<u64> {
    let store = station_dir.join(STORE_DIR);
    let rows = index.all_rows().map_err(io::Error::other)?;

    let mut named: HashSet<&str> = HashSet::new();
    // Files something may still look up as playable: named by a row not yet superseded for
    // KEEP_OLD_NS, or by a path's newest row when that row is ok. A removed path's last file
    // is not alive once its "removed" row is old.
    let mut alive: HashSet<&str> = HashSet::new();
    let mut expired: Vec<&str> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let Some(file) = row.store_file.as_deref() else { continue };
        named.insert(file);
        // Rows are ordered by path then version: the next row of the same path ended this one.
        let ended_by: Option<&Row> = rows.get(i + 1).filter(|n| n.path == row.path);
        let old = ended_by.is_some_and(|n| now_ns.saturating_sub(n.effective_ns) > KEEP_OLD_NS);
        if !matches!(row.status, Status::Ok) {
            continue;
        }
        // The current playable version: the path's newest row, and ok.
        let current = ended_by.is_none();
        if old && !current {
            expired.push(file);
        } else {
            alive.insert(file);
        }
    }
    let doomed: Vec<&str> = expired.into_iter().filter(|f| !alive.contains(f)).collect();
    let mut deleted = 0;
    for file in doomed {
        match fs::remove_file(store.join(file)) {
            Ok(()) => deleted += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    for (path, rel) in files_in(&store)? {
        if named.contains(rel.as_str()) {
            continue;
        }
        let mtime_ns = fs::metadata(&path)?
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        if now_ns.saturating_sub(mtime_ns) > KEEP_OLD_NS {
            match fs::remove_file(&path) {
                Ok(()) => deleted += 1,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(deleted)
}
