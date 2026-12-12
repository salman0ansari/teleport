use anyhow::{Context, Result, ensure};
use directories::ProjectDirs;
use rusqlite::{Connection, OpenFlags, params};
use std::{
    env, fmt, fs,
    path::{Path, PathBuf},
    time::Duration,
};

const DB: &str = "history.sqlite3";
const LIMIT: u32 = 1_000;
const APP_ID: i32 = 0x54504c54; // TPLT

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Sent,
    Received,
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sent => "sent",
            Self::Received => "received",
        })
    }
}

/// A completed transfer. Notably absent: file names, paths, peer identifiers,
/// tickets, hashes and network addresses. Never use this as a resume token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    /// Unix time in seconds, recorded locally.
    pub timestamp: i64,
    pub direction: Direction,
    pub files: u64,
    pub bytes: u64,
}

pub struct History(Connection);
impl History {
    /// Use the platform's per-user state directory, unless TELEPORT_STATE_DIR
    /// explicitly selects a separate directory.
    pub fn open() -> Result<Self> {
        if let Some(dir) = env::var_os("TELEPORT_STATE_DIR") {
            ensure!(!dir.is_empty(), "TELEPORT_STATE_DIR must not be empty");
            return Self::at(Path::new(&dir));
        }
        let dirs = ProjectDirs::from("", "", "Teleport")
            .context("no per-user state directory; set TELEPORT_STATE_DIR")?;
        Self::at(dirs.state_dir().unwrap_or_else(|| dirs.data_local_dir()))
    }
    pub fn at(directory: &Path) -> Result<Self> {
        let path = prepare(directory)?;
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        #[cfg(unix)]
        {
            flags |= OpenFlags::SQLITE_OPEN_NOFOLLOW;
        }
        #[cfg(not(unix))]
        {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let db = Connection::open_with_flags(path, flags).context("opening transfer history")?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON; BEGIN IMMEDIATE;")?;
        let app: i32 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let version: i32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if app == 0 && version == 0 {
            let count: i64 =
                db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
            ensure!(count == 0, "not a Teleport history database");
            db.execute_batch(
                "CREATE TABLE transfers (
                    id INTEGER PRIMARY KEY,
                    ts INTEGER NOT NULL DEFAULT(unixepoch()),
                    sent INTEGER NOT NULL CHECK (sent IN (0,1)),
                    files INTEGER NOT NULL CHECK (files>=0),
                    bytes INTEGER NOT NULL CHECK (bytes>=0)
                 ) STRICT;
                 PRAGMA user_version=1;",
            )?;
            db.pragma_update(None, "application_id", APP_ID)?;
        } else {
            ensure!(
                app == APP_ID && version == 1,
                "unsupported transfer history format"
            );
        }
        db.execute_batch("COMMIT;")?;
        Ok(Self(db))
    }
    /// Record only a successfully completed transfer. The cap is applied in
    /// the same transaction, including if CLI and desktop write concurrently.
    pub fn record(&self, direction: Direction, files: u64, bytes: u64) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO transfers (sent,files,bytes) VALUES (?1,?2,?3)",
            params![
                direction == Direction::Sent,
                i64::try_from(files)?,
                i64::try_from(bytes)?
            ],
        )?;
        tx.execute("DELETE FROM transfers WHERE id <= (SELECT id FROM transfers ORDER BY id DESC LIMIT 1 OFFSET ?1)",[LIMIT])?;
        tx.commit()?;
        Ok(())
    }
    /// Most recently recorded first. Retains at most 1,000 records.
    pub fn list(&self, limit: u32) -> Result<Vec<Transfer>> {
        let mut stmt = self
            .0
            .prepare("SELECT ts,sent,files,bytes FROM transfers ORDER BY id DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit.min(LIMIT)], |r| {
            let count = |index: usize| -> rusqlite::Result<u64> {
                let i = r.get::<_, i64>(index)?;
                u64::try_from(i).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, i))
            };
            Ok(Transfer {
                timestamp: r.get(0)?,
                direction: if r.get::<_, bool>(1)? {
                    Direction::Sent
                } else {
                    Direction::Received
                },
                files: count(2)?,
                bytes: count(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
    /// Remove history rows only; never touch transferred files or partial data.
    pub fn clear(&self) -> Result<usize> {
        Ok(self.0.execute("DELETE FROM transfers", [])?)
    }
}

fn prepare(dir: &Path) -> Result<PathBuf> {
    ensure!(!dir.as_os_str().is_empty(), "empty history directory");
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let meta = dir.symlink_metadata()?;
    ensure!(meta.is_dir(), "history directory must not be a symlink");
    let path = dir.canonicalize()?.join(DB);
    #[cfg(unix)]
    {
        use rustix::{fs::OFlags, process::geteuid};
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let uid = geteuid().as_raw();
        ensure!(
            meta.uid() == uid && meta.mode() & 0o022 == 0,
            "history directory must be owned by this user and not writable by other users"
        );
        let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(flags)
            .open(&path)?;
        let attrs = file.metadata()?;
        ensure!(
            attrs.is_file() && attrs.nlink() == 1 && attrs.uid() == uid,
            "expected a private history file"
        );
        if attrs.mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    if let Ok(attrs) = path.symlink_metadata() {
        ensure!(attrs.is_file(), "expected a regular history file");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn persistence_order_limits_clear_and_no_paths() -> Result<()> {
        let dir = tempdir()?;
        let state = dir.path().join("never-store-this-full-path");
        let h = History::at(&state)?;
        h.record(Direction::Sent, 3, 2048)?;
        h.record(Direction::Received, 0, 0)?;
        drop(h);
        let h = History::at(&state)?;
        let items = h.list(50)?;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].direction, Direction::Received);
        assert_eq!(items[1].bytes, 2048);
        assert!(items[1].timestamp > 0);
        assert_eq!(h.list(1)?, items[..1]);
        assert!(h.list(0)?.is_empty());
        assert!(h.record(Direction::Sent, u64::MAX, 1).is_err());
        assert!(!String::from_utf8_lossy(&fs::read(state.join(DB))?).contains("never-store-this"));
        assert_eq!(h.clear()?, 2);
        assert!(h.list(50)?.is_empty());
        Ok(())
    }

    #[test]
    fn shared_connections_and_retention() -> Result<()> {
        let dir = tempdir()?;
        let a = History::at(dir.path())?;
        let b = History::at(dir.path())?;
        // Fill a single transaction to exercise the retention boundary quickly.
        a.0.execute_batch("WITH RECURSIVE n(i) AS(SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000) INSERT INTO transfers(sent,files,bytes) SELECT 0,1,i FROM n;")?;
        b.record(Direction::Sent, 1, 1001)?;
        let rows = a.list(u32::MAX)?;
        assert_eq!(rows.len(), 1000);
        assert_eq!(rows[0].bytes, 1001);
        assert_eq!(rows[999].bytes, 2);
        Ok(())
    }

    #[test]
    fn refuses_unrelated_database_without_writing_tables() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join(DB);
        let external = Connection::open(&path)?;
        external.execute_batch(
            "CREATE TABLE unrelated (field INTEGER); INSERT INTO unrelated VALUES (42);",
        )?;
        assert!(History::at(dir.path()).is_err());
        let content: i32 =
            external.query_row("SELECT field FROM unrelated", [], |row| row.get(0))?;
        assert_eq!(content, 42);
        let tables: i32 = external.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(tables, 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn private_permissions_and_no_link_following() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempdir()?;
        let dir = root.path().join("state");
        drop(History::at(&dir)?);
        let db = dir.join(DB);
        assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
        assert_eq!(db.metadata()?.permissions().mode() & 0o777, 0o600);
        let victim = root.path().join("unrelated");
        fs::write(&victim, b"unchanged")?;
        fs::remove_file(&db)?;
        symlink(&victim, &db)?;
        assert!(History::at(&dir).is_err());
        assert_eq!(fs::read(&victim)?, b"unchanged");
        fs::remove_file(&db)?;
        fs::hard_link(&victim, &db)?;
        assert!(History::at(&dir).is_err());
        Ok(())
    }
}
