//! Open-or-create a fixed-size file, map it, and run the init handshake on its magic word.
//!
//! Every shared field is read and written through atomics created with `from_ptr` on the
//! mapping, never through plain loads or stores, because other processes touch the same bytes.

use crate::RingError;
use crate::files::FileId;
use memmap2::{MmapMut, MmapOptions};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Magic value while a process is writing the header fields.
const MAGIC_INITIALISING: u64 = 1;
/// How long to wait for another process to finish initialising before doing it ourselves.
const INIT_TAKEOVER: Duration = Duration::from_secs(1);

/// A shared mapping. Only atomics are ever handed out, so it is safe to share across threads.
pub(crate) struct MapFile {
    // Field order: the mapping is dropped (unmapped) before the file is closed.
    _map: MmapMut,
    _file: File,
    base: *mut u8,
    len: usize,
    /// Which file was mapped, to tell later whether its path still names it.
    id: Option<FileId>,
}

// SAFETY: `base` points into `_map`, which lives as long as `self` and never moves. All access
// to the mapped bytes goes through atomic types, which are safe to use from any thread.
unsafe impl Send for MapFile {}
// SAFETY: as above; `&MapFile` only yields `&AtomicU32`/`&AtomicU64`.
unsafe impl Sync for MapFile {}

impl MapFile {
    /// Opens or creates `path` with exactly `size` bytes and makes sure its header is initialised.
    ///
    /// `magic` is the ready value of the u64 at offset 0. `init` writes the header fields of a
    /// fresh file (the magic itself is stored afterwards with `Release`). The caller checks the
    /// version and geometry once this returns.
    pub(crate) fn open(
        path: &Path,
        size: u64,
        magic: u64,
        init: impl Fn(&MapFile),
    ) -> Result<MapFile, RingError> {
        MapFile::open_with(path, size, magic, init, true)
    }

    /// As [`MapFile::open`], but a missing file (or folder) is an error (`Io`, `NotFound`), never
    /// created: for a process that uses a file only another one makes.
    pub(crate) fn open_existing(
        path: &Path,
        size: u64,
        magic: u64,
        init: impl Fn(&MapFile),
    ) -> Result<MapFile, RingError> {
        MapFile::open_with(path, size, magic, init, false)
    }

    fn open_with(
        path: &Path,
        size: u64,
        magic: u64,
        init: impl Fn(&MapFile),
        create: bool,
    ) -> Result<MapFile, RingError> {
        let len = usize::try_from(size).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "mapping too large")
        })?;
        if create {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // A new file is created full of real zeros (written, not a hole) and only then put
            // in place, so a full disk is an error now, never a SIGBUS at a later store.
            crate::files::create_zeroed(path, size)?;
        }
        // Never truncate: another process may have this file mapped.
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let check_len = |file: &File| -> Result<(), RingError> {
            let found = file.metadata()?.len();
            if found != size {
                return Err(RingError::SizeMismatch { expected: size, found });
            }
            Ok(())
        };
        // An empty file at the path was not made by `create_zeroed` (an older version, or
        // another program): fill it in place. This keeps one narrow window: a second opener
        // that saw it empty could write its zeros after the first had already set the header
        // up. It needs an empty file left by something else and two first openers within
        // microseconds; the version and size checks then catch most of what it could do.
        if file.metadata()?.len() == 0 {
            crate::files::fill_with_zeros(&mut file, size)?;
        }
        check_len(&file)?;
        let id = FileId::of_file(&file).ok();

        // SAFETY: the file is open read-write and was just checked to be `size` bytes long, and
        // the mapping covers exactly `size` bytes. This code never shrinks a non-empty file.
        // Other processes may modify the contents concurrently, so the mapping is never exposed
        // as a byte slice; all access goes through atomics (see `u32_at`/`u64_at`).
        let mut map = unsafe { MmapOptions::new().len(len).map_mut(&file)? };
        // Re-check after mapping, in case another opener resized the file in between.
        check_len(&file)?;
        let base = map.as_mut_ptr();
        let mf = MapFile { _map: map, _file: file, base, len, id };
        mf.handshake(magic, init)?;
        Ok(mf)
    }

    /// Whether `path` still names the mapped file. False once the file (or its folder) was
    /// removed or replaced; the caller should then open the path again.
    pub(crate) fn still_at(&self, path: &Path) -> bool {
        crate::files::still_at(self.id, path)
    }

    fn handshake(&self, magic: u64, init: impl Fn(&MapFile)) -> Result<(), RingError> {
        let word = self.u64_at(0);
        match word.compare_exchange(0, MAGIC_INITIALISING, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => {
                init(self);
                word.store(magic, Ordering::Release);
                return Ok(());
            }
            Err(m) if m == magic => return Ok(()),
            Err(MAGIC_INITIALISING) => {}
            Err(_) => return Err(RingError::BadMagic),
        }
        // Another process is initialising: wait for it, and take over if it seems to have died.
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(1));
            match word.load(Ordering::Acquire) {
                m if m == magic => return Ok(()),
                MAGIC_INITIALISING => {}
                _ => return Err(RingError::BadMagic),
            }
            if start.elapsed() >= INIT_TAKEOVER {
                init(self);
                word.store(magic, Ordering::Release);
                return Ok(());
            }
        }
    }

    /// The u32 at byte offset `off` of the mapping.
    pub(crate) fn u32_at(&self, off: usize) -> &AtomicU32 {
        debug_assert!(off % 4 == 0 && off + 4 <= self.len);
        // SAFETY: callers pass offsets from the fixed layouts, which are in bounds and 4-byte
        // aligned from a page-aligned mapping base. The mapping lives as long as `self`, which
        // bounds the returned reference. Every access to these bytes, in this and every other
        // process, is atomic and of this same size, so there is no data race or mixed-size access.
        unsafe { AtomicU32::from_ptr(self.base.add(off).cast::<u32>()) }
    }

    /// The u64 at byte offset `off` of the mapping.
    pub(crate) fn u64_at(&self, off: usize) -> &AtomicU64 {
        debug_assert!(off % 8 == 0 && off + 8 <= self.len);
        // SAFETY: as for `u32_at`, with 8-byte alignment.
        unsafe { AtomicU64::from_ptr(self.base.add(off).cast::<u64>()) }
    }
}
