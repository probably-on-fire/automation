//! The library index: `<station-dir>/library.sqlite`, one table of rows that are only ever
//! appended. A lookup for a given (path, as-of time) gives the same answer forever, which is
//! what lets two engines agree without talking to each other.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aired_media::{Analysis, CueSource, Tags};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

/// The index file inside a station directory.
pub const INDEX_FILE: &str = "library.sqlite";
/// The reason text of the row appended when a file disappears.
pub const REMOVED: &str = "removed";

const SCHEMA_VERSION: i64 = 1;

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
    PRIMARY KEY (path, version)
) WITHOUT ROWID;
CREATE INDEX files_by_category ON files (category, path);
CREATE TRIGGER files_no_update BEFORE UPDATE ON files
    BEGIN SELECT RAISE(ABORT, 'library index rows are never changed'); END;
CREATE TRIGGER files_no_delete BEFORE DELETE ON files
    BEGIN SELECT RAISE(ABORT, 'library index rows are never deleted'); END;
";

const COLUMNS: &str = "path, version, effective_ns, status, reason, size, mtime_ns, category, \
     frames, cue_in, segue_at, cue_out, intro_end, cue_source, loudness_lufs, peak, title, artist";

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
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IndexError::Sql(e) => write!(f, "library index: {e}"),
            IndexError::Schema(m) => write!(f, "library index: {m}"),
            IndexError::NotAppendable(m) => write!(f, "library index: cannot append: {m}"),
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
pub struct Index {
    conn: Connection,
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
        let mut ix = Index { conn };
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
        let ix = Index { conn };
        ix.check_version()?;
        Ok(ix)
    }

    fn check_version(&self) -> Result<(), IndexError> {
        let v: i64 = self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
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

    /// Appends `row`. It must be the next version of its path (1 for a new path) with an
    /// effective time later than that path's newest row; an ok row carries an analysis and a
    /// rejected row none. Nothing is ever updated or deleted.
    pub fn append(&mut self, row: &Row) -> Result<(), IndexError> {
        let refuse = |why: String| Err(IndexError::NotAppendable(format!("{}: {why}", row.path)));
        let analysis = match (&row.status, &row.analysis) {
            (Status::Ok, Some(a)) => Some(a),
            (Status::Rejected(_), None) => None,
            _ => return refuse("an ok row needs an analysis and a rejected row has none".into()),
        };
        if analysis.is_some_and(|a| !a.loudness_lufs.is_finite() || !a.peak.is_finite()) {
            return refuse("loudness and peak must be finite".into());
        }
        let version = to_sql("version", row.version)?;
        let effective = to_sql("effective_ns", row.effective_ns)?;

        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let newest: Option<(i64, i64)> = tx
            .query_row(
                "SELECT version, effective_ns FROM files WHERE path = ?1 \
                 ORDER BY version DESC LIMIT 1",
                [&row.path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (next, after) = newest.map_or((1, -1), |(v, e)| (v + 1, e));
        if version != next {
            return refuse(format!("version {} given, the next is {next}", row.version));
        }
        if effective <= after {
            return refuse(format!("effective_ns {} is not after {after}", row.effective_ns));
        }

        let (status, reason) = match &row.status {
            Status::Ok => ("ok", None),
            Status::Rejected(r) => ("rejected", Some(r.as_str())),
        };
        let a = analysis;
        let opt = |what: &str, v: Option<u64>| v.map(|v| to_sql(what, v)).transpose();
        tx.execute(
            &format!(
                "INSERT INTO files ({COLUMNS}) VALUES \
                 (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)"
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
                    CueSource::Detected => "detected",
                }),
                a.map(|a| a.loudness_lufs),
                // Widening f32 to f64 is exact, so the value reads back bit for bit.
                a.map(|a| f64::from(a.peak)),
                a.and_then(|a| a.tags.title.as_deref()),
                a.and_then(|a| a.tags.artist.as_deref()),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Appends a `Rejected("removed")` row for `path`, effective at `now_ns` or, if that is not
    /// later than the path's newest row, one nanosecond after it.
    pub fn mark_removed(&mut self, path: &str, now_ns: u64) -> Result<(), IndexError> {
        let Some(newest) = self.lookup(path, u64::MAX)? else {
            return Err(IndexError::NotAppendable(format!("{path}: not in the index")));
        };
        self.append(&Row {
            path: path.to_string(),
            version: newest.version + 1,
            effective_ns: now_ns.max(newest.effective_ns + 1),
            status: Status::Rejected(REMOVED.to_string()),
            size: 0,
            mtime_ns: 0,
            category: newest.category,
            analysis: None,
        })
    }
}
