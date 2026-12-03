//! Background load for the dropouts test: busy CPU threads and a disk that is kept writing and
//! reading. Both stop and clean up when their handle is dropped, also when a panic unwinds.
//!
//! Safety valves (this harness also runs on shared machines):
//! - [`cpu`] runs one busy thread per logical CPU unless `AIRED_LOAD_CPU_THREADS` says how
//!   many; on Linux and Windows each busy thread lowers its own priority (nice 19 / lowest),
//!   which needs no privilege.
//! - [`disk`] uses a 1 GB file unless `AIRED_LOAD_DISK_MB` says how many MB.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;

/// Overrides the number of busy threads [`cpu`] starts.
pub const CPU_THREADS_ENV: &str = "AIRED_LOAD_CPU_THREADS";
/// Overrides the size in MB of [`disk`]'s file.
pub const DISK_MB_ENV: &str = "AIRED_LOAD_DISK_MB";
/// [`disk`]'s default file size.
pub const DEFAULT_DISK_MB: u64 = 1024;
/// Unit of disk I/O, and how often the disk thread looks at its stop flag.
const CHUNK: usize = 1 << 20;

/// `setting` if it is a positive integer, else `default`.
fn positive_or(setting: Option<&str>, default: u64) -> u64 {
    setting.and_then(|s| s.trim().parse::<u64>().ok()).filter(|&n| n > 0).unwrap_or(default)
}

/// Busy threads for [`cpu`]: `AIRED_LOAD_CPU_THREADS` if set to a positive integer, else the
/// number of logical CPUs.
pub fn cpu_threads_setting() -> usize {
    let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
    let env = std::env::var(CPU_THREADS_ENV).ok();
    usize::try_from(positive_or(env.as_deref(), logical as u64)).unwrap_or(logical)
}

/// File size for [`disk`]: `AIRED_LOAD_DISK_MB` if set to a positive integer, else 1024.
pub fn disk_mb_setting() -> u64 {
    positive_or(std::env::var(DISK_MB_ENV).ok().as_deref(), DEFAULT_DISK_MB)
}

/// Busy threads; dropping the handle stops and joins them.
pub struct CpuLoad {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

/// One busy thread per logical CPU (or `AIRED_LOAD_CPU_THREADS`).
pub fn cpu() -> CpuLoad {
    cpu_with(cpu_threads_setting())
}

/// `threads` busy threads (at least one).
pub fn cpu_with(threads: usize) -> CpuLoad {
    let stop = Arc::new(AtomicBool::new(false));
    let handles = (0..threads.max(1))
        .filter_map(|i| {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name(format!("cpu-load-{i}"))
                .spawn(move || {
                    lower_own_priority();
                    let mut x = 0x9e37_79b9_7f4a_7c15u64 ^ i as u64;
                    while !stop.load(Ordering::Relaxed) {
                        for _ in 0..10_000 {
                            x = x.rotate_left(5).wrapping_mul(0x2545_f491_4f6c_dd1d) ^ 0x1234_5678;
                        }
                        std::hint::black_box(x);
                    }
                })
                .map_err(|e| eprintln!("aired-bakeoff: cannot start a CPU load thread: {e}"))
                .ok()
        })
        .collect();
    CpuLoad { stop, threads: handles }
}

impl CpuLoad {
    /// Busy threads actually running.
    pub fn threads(&self) -> usize {
        self.threads.len()
    }
}

impl Drop for CpuLoad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(target_os = "linux")]
fn lower_own_priority() {
    // On Linux the nice value belongs to the thread, so PRIO_PROCESS with this thread's id
    // changes only this thread. Raising one's own nice value needs no privilege.
    // SAFETY: the gettid syscall and setpriority take plain integers and touch no memory of
    // ours.
    let _ = unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 19)
    };
}

#[cfg(windows)]
fn lower_own_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
    // SAFETY: GetCurrentThread returns a pseudo-handle for this thread that needs no closing;
    // lowering one's own priority needs no privilege.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
}

/// Elsewhere (macOS) there is no simple per-thread equivalent; the threads run at normal
/// priority.
#[cfg(not(any(target_os = "linux", windows)))]
fn lower_own_priority() {}

/// A file being rewritten and read back in a loop; dropping the handle stops the thread and
/// deletes the file.
pub struct DiskLoad {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    path: PathBuf,
    mb: u64,
}

/// [`disk_with`] at 1 GB (or `AIRED_LOAD_DISK_MB`).
pub fn disk(dir: &Path) -> io::Result<DiskLoad> {
    disk_with(dir, disk_mb_setting())
}

/// Rewrites a `mb` MB file in `dir` (flushed to the disk after each pass), reads it back, and
/// again, until dropped.
pub fn disk_with(dir: &Path, mb: u64) -> io::Result<DiskLoad> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mb = mb.max(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("aired-disk-load-{}-{n}.tmp", std::process::id()));
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let spawned = std::thread::Builder::new().name("disk-load".into()).spawn(move || {
        let mut file = file;
        let mut pass = 0u8;
        while !flag.load(Ordering::Relaxed) {
            if let Err(e) = disk_pass(&mut file, mb, pass, &flag) {
                eprintln!("aired-bakeoff: disk load stopped: {e}");
                return;
            }
            pass = pass.wrapping_add(1);
        }
    });
    match spawned {
        Ok(t) => Ok(DiskLoad { stop, thread: Some(t), path, mb }),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

/// One write-flush-read pass; returns early (Ok) when `stop` is set.
fn disk_pass(file: &mut File, mb: u64, pass: u8, stop: &AtomicBool) -> io::Result<()> {
    let mut buf = vec![pass; CHUNK];
    file.seek(SeekFrom::Start(0))?;
    for _ in 0..mb {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        file.write_all(&buf)?;
    }
    file.flush()?;
    file.sync_data()?;
    file.seek(SeekFrom::Start(0))?;
    for _ in 0..mb {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        file.read_exact(&mut buf)?;
    }
    Ok(())
}

impl DiskLoad {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn mb(&self) -> u64 {
        self.mb
    }
}

impl Drop for DiskLoad {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Err(e) = std::fs::remove_file(&self.path) {
            if e.kind() != io::ErrorKind::NotFound {
                eprintln!("aired-bakeoff: cannot remove {}: {e}", self.path.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn cpu_load_starts_and_stops() {
        let load = cpu_with(2);
        assert_eq!(load.threads(), 2);
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        drop(load);
        assert!(t.elapsed() < Duration::from_secs(1), "threads took {:?} to stop", t.elapsed());
    }

    #[test]
    fn disk_load_writes_and_deletes_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let load = disk_with(dir.path(), 4).unwrap();
        let path = load.path().to_path_buf();
        assert!(path.starts_with(dir.path()));
        assert!(wait(|| std::fs::metadata(&path).is_ok_and(|m| m.len() > 0)), "nothing written");
        let t = Instant::now();
        drop(load);
        assert!(t.elapsed() < Duration::from_secs(2), "took {:?} to stop", t.elapsed());
        assert!(!path.exists(), "file left behind");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn disk_load_cleans_up_on_panic() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let r = std::panic::catch_unwind(move || {
            let _load = disk_with(&d, 2).unwrap();
            panic!("deliberate panic with the disk load running");
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn settings_fall_back_on_bad_values() {
        assert_eq!(positive_or(None, 7), 7);
        assert_eq!(positive_or(Some("3"), 7), 3);
        assert_eq!(positive_or(Some(" 12 "), 7), 12);
        assert_eq!(positive_or(Some("0"), 7), 7);
        assert_eq!(positive_or(Some("-1"), 7), 7);
        assert_eq!(positive_or(Some("lots"), 7), 7);
    }

    fn wait(mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}
