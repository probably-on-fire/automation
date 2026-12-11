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

fn files_in(store: &Path, tick: &mut dyn FnMut()) -> io::Result<Vec<(PathBuf, String)>> {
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
        tick();
        for f in fs::read_dir(sub.path())? {
            tick();
            let f = f?;
            if f.file_type()?.is_file() {
                out.push((f.path(), format!("{dir}/{}", f.file_name().to_string_lossy())));
            }
        }
    }
    Ok(out)
}

/// What a look at the store files the index names found.
struct StoreLook {
    /// Paths whose newest row is ok and whose store file is certainly not there.
    missing: Vec<String>,
    /// How many of the named files are there.
    present: usize,
    /// How many could not be looked at (an error other than "not there").
    unknown: usize,
}

fn look_at_store(
    station_dir: &Path,
    index: &Index,
    stop_at_first_present: bool,
    tick: &mut dyn FnMut(),
) -> io::Result<StoreLook> {
    let store = station_dir.join(STORE_DIR);
    let mut look = StoreLook { missing: Vec::new(), present: 0, unknown: 0 };
    index
        .each_store_file(|path, file| {
            tick();
            match fs::metadata(store.join(file)) {
                Ok(_) => {
                    look.present += 1;
                    if stop_at_first_present {
                        return false;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => look.missing.push(path.to_string()),
                // Cannot tell (a share that is away): not "missing".
                Err(_) => look.unknown += 1,
            }
            true
        })
        .map_err(io::Error::other)?;
    Ok(look)
}

/// Whether the folder of converted audio is away: the index names
/// [`crate::MASS_REMOVAL_MIN`] converted files or more and the store folder holds **none of
/// them** (an unmounted disk shows as a missing folder, or as its bare mount point). That is
/// taken for a disk that is not there, never for that many files lost at once.
///
/// While the store is away **nothing is converted** (see `scan`) and nothing is reported
/// missing ([`missing_store_files`]). That is what makes the check hold on every pass, with
/// no marker file: the library itself never puts a file the index names into a folder that
/// holds none, so a bare mount point stays recognisable however many passes run and whatever
/// else lies in it. (A store emptied or replaced for good is "away" until any one of its
/// files is back in it, or the index file is deleted too and everything is converted
/// afresh: the supervisor's `store-away` alarm says so.)
///
/// A library of fewer than [`crate::MASS_REMOVAL_MIN`] converted files is never "away": its
/// lost files are converted again, as before. Cheap enough for every pass of a watch over a
/// large library: when the store is there it reads index rows one at a time and stops at the
/// first file it finds (usually the first row: one row and one `stat`). Only while the store
/// is away (or nearly all its files are lost) does it look at every row.
pub fn store_is_away(station_dir: &Path, index: &Index) -> io::Result<bool> {
    store_is_away_with(station_dir, index, &mut || {})
}

/// [`store_is_away`], calling `tick` at every row it looks at (so a caller can show it is
/// alive while a store that is away makes it look at every row).
pub fn store_is_away_with(station_dir: &Path, index: &Index, tick: &mut dyn FnMut()) -> io::Result<bool> {
    let look = look_at_store(station_dir, index, true, tick)?;
    Ok(look.present == 0 && look.missing.len() + look.unknown >= crate::MASS_REMOVAL_MIN)
}

/// The paths whose newest row is ok but whose store file is not there (lost in a power cut
/// between the conversion's rename and the row being committed, or deleted from outside). The
/// engines cannot play such a file; a scan told about it converts the source again as a new
/// version ([`crate::WatchMemory::convert_again`]; a one-shot scan looks for itself).
///
/// Nothing is reported while the store is away ([`store_is_away`]: the index names
/// [`crate::MASS_REMOVAL_MIN`] files or more and none of them is in the folder), nor when the
/// folder cannot be read at all, so the whole library is not converted again into the wrong
/// place.
pub fn missing_store_files(station_dir: &Path, index: &Index) -> io::Result<Vec<String>> {
    missing_store_files_with(station_dir, index, &mut || {})
}

/// [`missing_store_files`], calling `tick` at every row it looks at.
pub fn missing_store_files_with(station_dir: &Path, index: &Index, tick: &mut dyn FnMut()) -> io::Result<Vec<String>> {
    let store = station_dir.join(STORE_DIR);
    if fs::read_dir(&store).is_err() {
        // Not there, or cannot be read: cannot tell.
        return Ok(Vec::new());
    }
    let look = look_at_store(station_dir, index, false, tick)?;
    if look.present == 0 && look.missing.len() + look.unknown >= crate::MASS_REMOVAL_MIN {
        return Ok(Vec::new());
    }
    Ok(look.missing)
}

/// Deletes the store files of rows superseded or removed more than [`KEEP_OLD_NS`] before
/// `now_ns`, and any file in `store/` that no row names and is older than [`KEEP_OLD_NS`] (a
/// conversion in progress is younger). A file is never deleted while a row that is not yet
/// superseded for that long names it, nor if it is the file of a path's newest row (when ok). Returns the number of files deleted.
pub fn sweep(station_dir: &Path, index: &Index, now_ns: u64) -> io::Result<u64> {
    sweep_with(station_dir, index, now_ns, &mut || {})
}

/// [`sweep`], calling `tick` at every row, file deleted and store entry it looks at.
pub fn sweep_with(station_dir: &Path, index: &Index, now_ns: u64, tick: &mut dyn FnMut()) -> io::Result<u64> {
    let store = station_dir.join(STORE_DIR);
    let rows = index.all_rows().map_err(io::Error::other)?;

    let mut named: HashSet<&str> = HashSet::new();
    // Files something may still look up as playable: named by a row not yet superseded for
    // KEEP_OLD_NS, or by a path's newest row when that row is ok. A removed path's last file
    // is not alive once its "removed" row is old.
    let mut alive: HashSet<&str> = HashSet::new();
    let mut expired: Vec<&str> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        tick();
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
        tick();
        match fs::remove_file(store.join(file)) {
            Ok(()) => deleted += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    for (path, rel) in files_in(&store, tick)? {
        tick();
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
