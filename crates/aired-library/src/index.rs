//! The library index: `<station-dir>/library.sqlite`, one table of rows that are only ever
//! appended. A lookup for a given (path, as-of time) gives the same answer forever, which is
//! what lets two engines agree without talking to each other.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aired_media::{Analysis, CueSource, Tags};
use crate::scan::DISK_FULL;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

/// The index file inside a station directory.
pub const INDEX_FILE: &str = "library.sqlite";
/// The reason text of the row appended when a file disappears.
pub const REMOVED: &str = "removed";

const SCHEMA_VERSION: i64 = 2;

const SCHEMA: &str = "
CREATE TABLE files (
    path          TEXT    NOT NULL,
    version       INTEGER NOT NULL,
    effective_ns  INTEGER NOT NULL,
    status        TEXT    NOT NULL CHECK (status IN ('ok', 'rejected')),
    reason        TEXT,
    size          INTEGER NOT NULL,
    mtime_ns      INTEGER NOT NULL,
    category      TEXT    NOT NULL,
    frames        INTEGER,
    cue_in        INTEGER,
    segue_at      INTEGER,
    cue_out       INTEGER,
    intro_end     INTEGER,
    cue_source    TEXT,
    loudness_lufs REAL,
    peak          REAL,
    title         TEXT,
    artist        TEXT,
    store_file    TEXT,
    PRIMARY KEY (path, version)
) WITHOUT ROWID;
CREATE INDEX files_by_category ON files (category, path);
CREATE TRIGGER files_no_update BEFORE UPDATE ON files
    BEGIN SELECT RAISE(ABORT, 'library index rows are never changed'); END;
CREATE TRIGGER files_no_delete BEFORE DELETE ON files
    BEGIN SELECT RAISE(ABORT, 'library index rows are never deleted'); END;
";

const COLUMNS: &str = "path, version, effective_ns, status, reason, size, mtime_ns, category, \
     frames, cue_in, segue_at, cue_out, intro_end, cue_source, loudness_lufs, peak, title, artist, \
     store_file";

/// Whether a file may be played.
#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Ok,
    /// Not playable; the text says why (`"removed"` when the file is gone).
    Rejected(String),
}

/// One version of one file, as committed to the index.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Relative to `<station-dir>/audio`, forward slashes.
    pub path: String,
    /// 1, 2, ... per path.
    pub version: u64,
    /// Wall clock (Unix nanoseconds) when this row was committed; a lookup "as of" a time sees
    /// only rows at or before it. Strictly increasing with `version` for a path.
    pub effective_ns: u64,
    pub status: Status,
    pub size: u64,
    pub mtime_ns: u64,
    /// The first folder of `path`, `""` for a file directly in `audio/`.
    pub category: String,
    /// `None` when rejected.
    pub analysis: Option<Analysis>,
    /// The converted copy, relative to `<station-dir>/store`, forward slashes; `None` when
    /// rejected.
    pub store_file: Option<String>,
}

impl Row {
    /// True for the row appended when the file disappeared.
    pub fn is_removed(&self) -> bool {
        matches!(&self.status, Status::Rejected(r) if r == REMOVED)
    }
}

#[derive(Debug)]
pub enum IndexError {
    Sql(rusqlite::Error),
    /// The file is not an index this program understands.
    Schema(String),
    /// The row would change history (wrong version, effective time not later than the newest
    /// row), does not fit (a number too large to store), or has nothing to follow.
    NotAppendable(String),
    /// An index written by an older version of this program (schema 1).
    OldSchema,
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::Sql(e) => write!(f, "library index: {e}"),
            IndexError::Schema(m) => write!(f, "library index: {m}"),
            IndexError::NotAppendable(m) => write!(f, "library index: cannot append: {m}"),
            IndexError::OldSchema => write!(
                f,
                "library index: this library.sqlite was written by an older version; delete library.sqlite \
                 (and library.sqlite-wal / library.sqlite-shm) in the station folder and rescan. Do this \
                 only while the station is off air: every file then counts as new from that moment, so \
                 the stretch on air would play stand-ins until its next fixed-time item"
            ),
        }
    }
}

impl std::error::Error for IndexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            IndexError::Sql(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for IndexError {
    fn from(e: rusqlite::Error) -> IndexError {
        IndexError::Sql(e)
    }
}

/// An open index. Engines open it read-only; only the library process writes.
///
/// `effective_ns` rises strictly across the whole table, in commit order: every row is stamped
/// inside its write transaction with `max(clock, newest effective_ns in the table + 1)`, so a
/// clock that steps backwards can never place a row before one already committed. A row is
/// visible to readers from its COMMIT, a moment after the time it is stamped with; a reader
/// that wants an answer that never changes must look up as-of times at least a few seconds in
/// the past (the engines use a 60 s margin).
pub struct Index {
    conn: Connection,
    clock: Box<dyn Fn() -> u64 + Send>,
}

/// The wall clock in Unix nanoseconds (0 before 1970, saturating far in the future).
pub fn wall_clock_ns() -> u64 {
    system_time_ns(SystemTime::now())
}

pub(crate) fn system_time_ns(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// The newest (version, effective_ns) of `path`, and the newest effective_ns in the table.
fn high_water(
    tx: &rusqlite::Transaction<'_>,
    path: &str,
) -> Result<(Option<(i64, i64)>, Option<i64>), IndexError> {
    let newest = tx
        .query_row(
            "SELECT version, effective_ns FROM files WHERE path = ?1 ORDER BY version DESC LIMIT 1",
            [path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let table: Option<i64> = tx.query_row("SELECT MAX(effective_ns) FROM files", [], |r| r.get(0))?;
    Ok((newest, table))
}

fn index_path(station_dir: &Path) -> PathBuf {
    station_dir.join(INDEX_FILE)
}

/// SQLite stores signed 64-bit integers; every stored count and time must fit.
fn to_sql(what: &str, v: u64) -> Result<i64, IndexError> {
    i64::try_from(v).map_err(|_| IndexError::NotAppendable(format!("{what} {v} is too large")))
}

fn from_sql(column: usize, v: i64) -> rusqlite::Result<u64> {
    u64::try_from(v).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, v))
}

/// An as-of time as stored: anything above the largest storable value means "newest".
fn as_of_sql(as_of_ns: u64) -> i64 {
    i64::try_from(as_of_ns).unwrap_or(i64::MAX)
}

fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let u = |i: usize| -> rusqlite::Result<u64> { from_sql(i, r.get(i)?) };
    let status: String = r.get(3)?;
    let (status, analysis) = if status == "ok" {
        let cue_source = match r.get::<_, String>(13)?.as_str() {
            "cart" => CueSource::Cart,
            "cue" => CueSource::CueChunk,
            "tags" => CueSource::Tags,
            "detected" => CueSource::Detected,
            other => {
                return Err(rusqlite::Error::InvalidColumnType(
                    13,
                    format!("cue_source {other:?}"),
                    rusqlite::types::Type::Text,
                ));
            }
        };
        let peak: f64 = r.get(15)?;
        let analysis = Analysis {
            frames: u(8)?,
            cue_in: u(9)?,
            segue_at: u(10)?,
            cue_out: u(11)?,
            intro_end: r.get::<_, Option<i64>>(12)?.map(|v| from_sql(12, v)).transpose()?,
            cue_source,
            loudness_lufs: r.get(14)?,
            // Stored widened from f32, so narrowing gives back the exact value.
            peak: peak as f32,
            tags: Tags { title: r.get(16)?, artist: r.get(17)? },
        };
        (Status::Ok, Some(analysis))
    } else {
        (Status::Rejected(r.get::<_, Option<String>>(4)?.unwrap_or_default()), None)
    };
    Ok(Row {
        path: r.get(0)?,
        version: u(1)?,
        effective_ns: u(2)?,
        status,
        size: u(5)?,
        mtime_ns: u(6)?,
        category: r.get(7)?,
        analysis,
        store_file: r.get(18)?,
    })
}

impl Index {
    /// Opens the station's index for writing, creating it if needed (WAL mode).
    pub fn open_rw(station_dir: &Path) -> Result<Index, IndexError> {
        let conn = Connection::open(index_path(station_dir))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(IndexError::Schema(format!("cannot use WAL mode (got {mode})")));
        }
        let mut ix = Index { conn, clock: Box::new(wall_clock_ns) };
        let tx = ix.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 0 {
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        tx.commit()?;
        ix.check_version()?;
        Ok(ix)
    }

    /// Opens an existing index read-only; every write through it fails.
    pub fn open_ro(station_dir: &Path) -> Result<Index, IndexError> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(index_path(station_dir), flags)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let ix = Index { conn, clock: Box::new(wall_clock_ns) };
        ix.check_version()?;
        Ok(ix)
    }

    fn check_version(&self) -> Result<(), IndexError> {
        let v: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v == 1 {
            return Err(IndexError::OldSchema);
        }
        if v != SCHEMA_VERSION {
            return Err(IndexError::Schema(format!("unknown index version {v}")));
        }
        Ok(())
    }

    /// The newest row for `path` with `effective_ns <= as_of_ns`, if any.
    pub fn lookup(&self, path: &str, as_of_ns: u64) -> Result<Option<Row>, IndexError> {
        let sql = format!(
            "SELECT {COLUMNS} FROM files WHERE path = ?1 AND effective_ns <= ?2 \
             ORDER BY version DESC LIMIT 1"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.query_row(params![path, as_of_sql(as_of_ns)], read_row).optional()?)
    }

    /// The newest ok row of `path` (whatever came after it), if it ever had one.
    pub fn last_ok(&self, path: &str) -> Result<Option<Row>, IndexError> {
        let sql = format!(
            "SELECT {COLUMNS} FROM files WHERE path = ?1 AND status = 'ok' ORDER BY version DESC LIMIT 1"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.query_row(params![path], read_row).optional()?)
    }

    /// Every row ever appended, by path then version (the sweep reads the store files they name).
    pub fn all_rows(&self) -> Result<Vec<Row>, IndexError> {
        let sql = format!("SELECT {COLUMNS} FROM files ORDER BY path, version");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt.query_map([], read_row)?.collect::<Result<_, _>>()?)
    }

    /// The paths whose newest row is rejected (not removed, nor for lack of room: those are
    /// [`Index::rejected_for`]`(DISK_FULL)`): at most `limit` of those rows, newest first, and
    /// how many there are in all. For the supervisor's `file-rejected` alarms, so it never
    /// reads every row of the library.
    pub fn rejected(&self, limit: usize) -> Result<(Vec<Row>, u64), IndexError> {
        const NEWEST_REJECTED: &str = "FROM files f WHERE f.status = 'rejected' AND f.reason IS NOT ?1 AND f.reason IS NOT ?2 \
             AND f.version = (SELECT MAX(g.version) FROM files g WHERE g.path = f.path)";
        let sql = format!("SELECT {COLUMNS} {NEWEST_REJECTED} ORDER BY f.effective_ns DESC, f.path LIMIT ?3");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map(params![REMOVED, DISK_FULL, limit], read_row)?.collect::<Result<_, _>>()?;
        let mut stmt = self.conn.prepare_cached(&format!("SELECT COUNT(*) {NEWEST_REJECTED}"))?;
        let count: i64 = stmt.query_row(params![REMOVED, DISK_FULL], |r| r.get(0))?;
        Ok((rows, u64::try_from(count).unwrap_or(0)))
    }

    /// How many paths' newest row is rejected for exactly `reason`.
    pub fn rejected_for(&self, reason: &str) -> Result<u64, IndexError> {
        let sql = "SELECT COUNT(*) FROM files f WHERE f.status = 'rejected' AND f.reason = ?1 \
             AND f.version = (SELECT MAX(g.version) FROM files g WHERE g.path = f.path)";
        let count: i64 = self.conn.prepare_cached(sql)?.query_row(params![reason], |r| r.get(0))?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Calls `f(path, store file)` for every path whose newest row is ok and names a store
    /// file, in path order, until `f` returns false. Rows are read one at a time, so a caller
    /// that stops early (the store check, at the first file it finds) reads a few rows, not the
    /// whole library.
    pub fn each_store_file(&self, mut f: impl FnMut(&str, &str) -> bool) -> Result<(), IndexError> {
        let sql = "SELECT f.path, f.store_file FROM files f WHERE f.status = 'ok' AND f.store_file IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM files g WHERE g.path = f.path AND g.version > f.version) ORDER BY f.path";
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let path: String = r.get(0)?;
            let file: String = r.get(1)?;
            if !f(&path, &file) {
                break;
            }
        }
        Ok(())
    }

    /// The newest row of every path as of `as_of_ns`, whatever its status, sorted by path.
    pub fn rows(&self, as_of_ns: u64) -> Result<Vec<Row>, IndexError> {
        self.newest(None, as_of_ns)
    }

    /// Ok rows in `category` as of `as_of_ns`, sorted by path (byte order).
    pub fn category(&self, category: &str, as_of_ns: u64) -> Result<Vec<Row>, IndexError> {
        self.newest(Some(category), as_of_ns)
    }

    /// Newest row per path as of `as_of_ns`; with a category, only that category's ok rows.
    fn newest(&self, category: Option<&str>, as_of_ns: u64) -> Result<Vec<Row>, IndexError> {
        let filter = if category.is_some() { "f.category = ?2 AND f.status = 'ok' AND" } else { "" };
        let sql = format!(
            "SELECT {COLUMNS} FROM files f WHERE {filter} f.effective_ns <= ?1 \
             AND f.version = (SELECT MAX(g.version) FROM files g \
                              WHERE g.path = f.path AND g.effective_ns <= ?1) \
             ORDER BY f.path"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let as_of = as_of_sql(as_of_ns);
        let rows = match category {
            Some(c) => stmt.query_map(params![as_of, c], read_row)?.collect::<Result<_, _>>()?,
            None => stmt.query_map(params![as_of], read_row)?.collect::<Result<_, _>>()?,
        };
        Ok(rows)
    }

    /// Replaces the wall clock that [`Index::commit`] and [`Index::mark_removed`] stamp rows
    /// with (tests use it to make the clock step backwards or jump during a scan).
    pub fn set_clock(&mut self, clock: impl Fn() -> u64 + Send + 'static) {
        self.clock = Box::new(clock);
    }

    /// Appends `row` exactly as given, for a caller that has chosen its version and time. It
    /// must be the next version of its path (1 for a new path) and its effective time must be
    /// later than every row already in the table; an ok row carries an analysis and a rejected
    /// row none. Nothing is ever updated or deleted. The library process uses [`Index::commit`].
    pub fn append(&mut self, row: &Row) -> Result<(), IndexError> {
        let analysis = checked_analysis(row)?;
        let version = to_sql("version", row.version)?;
        let effective = to_sql("effective_ns", row.effective_ns)?;
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (newest, table) = high_water(&tx, &row.path)?;
        let next = newest.map_or(1, |(v, _)| v + 1);
        if version != next {
            return refuse(row, format!("version {} given, the next is {next}", row.version));
        }
        if let Some(t) = table.filter(|&t| effective <= t) {
            return refuse(row, format!("effective_ns {} is not after the newest row ({t})", row.effective_ns));
        }
        insert(&tx, row, analysis, version, effective)?;
        tx.commit()?;
        Ok(())
    }

    /// Appends `row` as the next version of its path, stamped inside the write transaction
    /// with `effective_ns = max(at, newest effective_ns in the table + 1)`, where `at` is the
    /// clock read after the write lock is taken, or the caller's override (the hidden
    /// `--effective-ns` option and tests; an override not later than the table's newest row is
    /// raised the same way). `row.version` and `row.effective_ns` are ignored. Returns the row
    /// as committed.
    pub fn commit(&mut self, row: &Row, at: Option<u64>) -> Result<Row, IndexError> {
        let analysis = checked_analysis(row)?;
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (newest, table) = high_water(&tx, &row.path)?;
        let version = newest.map_or(1, |(v, _)| v + 1);
        let at = at.unwrap_or_else(|| (self.clock)());
        let floor = table.map_or(0, |t| t.saturating_add(1));
        let effective = i64::try_from(at).unwrap_or(i64::MAX).max(floor);
        if effective == i64::MAX {
            return refuse(row, "effective_ns has reached the largest storable time".into());
        }
        insert(&tx, row, analysis, version, effective)?;
        tx.commit()?;
        Ok(Row { version: version as u64, effective_ns: effective as u64, ..row.clone() })
    }

    /// Appends a `Rejected("removed")` row for `path`, stamped as [`Index::commit`] does.
    pub fn mark_removed(&mut self, path: &str, at: Option<u64>) -> Result<(), IndexError> {
        let Some(newest) = self.lookup(path, u64::MAX)? else {
            return Err(IndexError::NotAppendable(format!("{path}: not in the index")));
        };
        let row = Row {
            path: path.to_string(),
            version: 0,
            effective_ns: 0,
            status: Status::Rejected(REMOVED.to_string()),
            size: 0,
            mtime_ns: 0,
            category: newest.category,
            analysis: None,
            store_file: None,
        };
        self.commit(&row, at).map(|_| ())
    }
}

fn refuse<T>(row: &Row, why: String) -> Result<T, IndexError> {
    Err(IndexError::NotAppendable(format!("{}: {why}", row.path)))
}

/// The row's analysis, if it is a well-formed row to store.
fn checked_analysis(row: &Row) -> Result<Option<&Analysis>, IndexError> {
    let analysis = match (&row.status, &row.analysis) {
        (Status::Ok, Some(a)) => Some(a),
        (Status::Rejected(_), None) => None,
        _ => return refuse(row, "an ok row needs an analysis and a rejected row has none".into()),
    };
    if analysis.is_some_and(|a| !a.loudness_lufs.is_finite() || !a.peak.is_finite()) {
        return refuse(row, "loudness and peak must be finite".into());
    }
    Ok(analysis)
}

fn insert(
    tx: &rusqlite::Transaction<'_>,
    row: &Row,
    a: Option<&Analysis>,
    version: i64,
    effective: i64,
) -> Result<(), IndexError> {
    let (status, reason) = match &row.status {
        Status::Ok => ("ok", None),
        Status::Rejected(r) => ("rejected", Some(r.as_str())),
    };
    let opt = |what: &str, v: Option<u64>| v.map(|v| to_sql(what, v)).transpose();
    tx.execute(
        &format!(
            "INSERT INTO files ({COLUMNS}) VALUES \
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)"
        ),
        params![
            row.path,
            version,
            effective,
            status,
            reason,
            to_sql("size", row.size)?,
            to_sql("mtime_ns", row.mtime_ns)?,
            row.category,
            opt("frames", a.map(|a| a.frames))?,
            opt("cue_in", a.map(|a| a.cue_in))?,
            opt("segue_at", a.map(|a| a.segue_at))?,
            opt("cue_out", a.map(|a| a.cue_out))?,
            opt("intro_end", a.and_then(|a| a.intro_end))?,
            a.map(|a| match a.cue_source {
                CueSource::Cart => "cart",
                CueSource::CueChunk => "cue",
                CueSource::Tags => "tags",
                CueSource::Detected => "detected",
            }),
            a.map(|a| a.loudness_lufs),
            // Widening f32 to f64 is exact, so the value reads back bit for bit.
            a.map(|a| f64::from(a.peak)),
            a.and_then(|a| a.tags.title.as_deref()),
            a.and_then(|a| a.tags.artist.as_deref()),
            row.store_file,
        ],
    )?;
    Ok(())
}
