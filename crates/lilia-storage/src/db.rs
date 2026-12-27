//! One shared SQLite handle per database file, plus an idempotent migration
//! runner.
//!
//! Domains used to open the same `product.db` independently, which multiplied
//! WAL writers, made `PRAGMA foreign_keys` per-connection state and left schema
//! creation implicit in each store's constructor. A single [`Db`] removes all
//! three: one connection, one place that configures it, and one ordered ledger
//! of applied migrations.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};

use crate::HomeWriter;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const LEDGER: &str = r#"
CREATE TABLE IF NOT EXISTS lilia_migrations (
  id         TEXT PRIMARY KEY,
  applied_at INTEGER NOT NULL
);
"#;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database failed during {operation}: {message}")]
    Storage {
        operation: &'static str,
        message: String,
    },

    /// The disk is full, or its files cannot be written or created.
    #[error("cannot write the database during {operation}: {message}")]
    Unwritable {
        operation: &'static str,
        message: String,
    },

    #[error("database integrity check failed: {message}")]
    Integrity { message: String },

    #[error("migration {id} failed: {message}")]
    Migration { id: &'static str, message: String },

    #[error("数据由更新版本的 LiliaCode 创建，当前版本无法打开。请升级 LiliaCode 后再试。")]
    SchemaTooNew {
        database: PathBuf,
        found: i64,
        supported: i64,
    },

    #[error("数据仍是旧版本的格式。请先启动一次 LiliaCode 完成升级。")]
    SchemaOutdated {
        database: PathBuf,
        found: i64,
        required: i64,
    },

    #[error(
        "数据所在的位置是只读的，并且上次没有正常关闭，暂时无法读取。请把数据放到可以写入的位置，再启动一次 LiliaCode。"
    )]
    ReadOnlyLocation { database: PathBuf },

    #[error("上次保存数据时意外中断，暂时无法读取。请启动一次 LiliaCode，数据会自动恢复。")]
    UnfinishedWrite { database: PathBuf },
}

impl DbError {
    pub(crate) fn storage(operation: &'static str, error: rusqlite::Error) -> Self {
        let message = error.to_string();
        match error.sqlite_error_code() {
            Some(
                ErrorCode::DiskFull
                | ErrorCode::ReadOnly
                | ErrorCode::CannotOpen
                | ErrorCode::PermissionDenied
                | ErrorCode::SystemIoFailure,
            ) => Self::Unwritable { operation, message },
            _ => Self::Storage { operation, message },
        }
    }

    pub(crate) fn unwritable(operation: &'static str, error: std::io::Error) -> Self {
        Self::Unwritable {
            operation,
            message: error.to_string(),
        }
    }
}

/// One ordered, idempotent schema step. `id` is a stable name recorded in
/// `lilia_migrations`; `sql` is applied inside a single transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Migration {
    pub id: &'static str,
    pub sql: &'static str,
}

impl Migration {
    pub const fn new(id: &'static str, sql: &'static str) -> Self {
        Self { id, sql }
    }
}

/// Shared owner of one SQLite connection.
#[derive(Clone)]
pub struct Db {
    inner: Arc<DbInner>,
}

struct DbInner {
    path: Option<PathBuf>,
    connection: Mutex<Connection>,
    /// Set when the file is writable. Declared last: the home is released after the file is closed.
    _writer: Option<HomeWriter>,
}

impl Db {
    /// Opens or creates `path`, a file of the home `writer` owns. The home stays owned for as long
    /// as any clone of the returned handle exists.
    pub(crate) fn open(path: &Path, writer: &HomeWriter) -> Result<Self, DbError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| DbError::unwritable("create database directory", error))?;
        }
        let connection =
            Connection::open(path).map_err(|error| DbError::storage("open database", error))?;
        configure(&connection)?;
        verify_integrity(&connection)?;
        connection
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(|error| DbError::storage("configure database journal", error))?;
        Ok(Self::from_parts(
            Some(path.to_path_buf()),
            connection,
            Some(writer.clone()),
        ))
    }

    /// Opens an existing database without migrating it. See [`open_read_only_connection`].
    pub(crate) fn open_read_only(path: &Path) -> Result<Self, DbError> {
        Ok(Self::from_parts(
            Some(path.to_path_buf()),
            open_read_only_connection(path)?,
            None,
        ))
    }

    pub fn in_memory() -> Result<Self, DbError> {
        let connection = Connection::open_in_memory()
            .map_err(|error| DbError::storage("open in-memory database", error))?;
        configure(&connection)?;
        Ok(Self::from_parts(None, connection, None))
    }

    fn from_parts(
        path: Option<PathBuf>,
        connection: Connection,
        writer: Option<HomeWriter>,
    ) -> Self {
        Self {
            inner: Arc::new(DbInner {
                path,
                connection: Mutex::new(connection),
                _writer: writer,
            }),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.inner.path.as_deref()
    }

    pub fn is_persistent(&self) -> bool {
        self.inner.path.is_some()
    }

    /// Applies every migration not yet recorded, in the given order, and returns
    /// the ids newly applied.
    pub fn migrate(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, DbError> {
        let mut guard = self.lock();
        guard
            .execute_batch(LEDGER)
            .map_err(|error| DbError::storage("create migration ledger", error))?;
        let applied = read_applied(&guard)?;

        let mut newly = Vec::new();
        for migration in migrations {
            if applied.contains(migration.id) {
                continue;
            }
            let transaction = guard.transaction().map_err(|error| DbError::Migration {
                id: migration.id,
                message: error.to_string(),
            })?;
            transaction
                .execute_batch(migration.sql)
                .map_err(|error| DbError::Migration {
                    id: migration.id,
                    message: error.to_string(),
                })?;
            transaction
                .execute(
                    "INSERT INTO lilia_migrations (id, applied_at) VALUES (?1, ?2)",
                    rusqlite::params![migration.id, now_ms()],
                )
                .map_err(|error| DbError::Migration {
                    id: migration.id,
                    message: error.to_string(),
                })?;
            transaction.commit().map_err(|error| DbError::Migration {
                id: migration.id,
                message: error.to_string(),
            })?;
            newly.push(migration.id);
        }
        Ok(newly)
    }

    pub fn applied_migrations(&self) -> Result<Vec<String>, DbError> {
        let guard = self.lock();
        let exists = guard
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'lilia_migrations')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|error| DbError::storage("inspect migration ledger", error))?;
        if !exists {
            return Ok(Vec::new());
        }
        Ok(read_applied(&guard)?.into_iter().collect())
    }

    pub fn has_table(&self, name: &str) -> Result<bool, DbError> {
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                rusqlite::params![name],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|error| DbError::storage("inspect table", error))
    }

    /// Exclusive access to the one connection behind this handle.
    ///
    /// Poisoning is recovered rather than reported: a panic in one domain must
    /// not take the shared database down for every other domain.
    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl std::fmt::Debug for Db {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Db")
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

/// Opens an existing SQLite file so that no statement on the connection can change its contents.
///
/// Reading a database in WAL mode may still create its `-wal` and `-shm` files. Where the location
/// is not writable, the file is read without them. A transaction cut short by a crash has to be
/// rolled back first, which only [`open_owned_for_reading`] can do.
pub fn open_read_only_connection(path: &Path) -> Result<Connection, DbError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let failed = |error| DbError::storage("open database read-only", error);

    let connection = Connection::open_with_flags(path, flags).map_err(failed)?;
    configure(&connection)?;
    match probe(&connection) {
        Ok(()) => return Ok(connection),
        Err(error)
            if matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly)
            ) => {}
        Err(error) => return Err(failed(error)),
    }

    let has_unmerged = |suffix| {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        std::fs::metadata(file).is_ok_and(|file| file.len() > 0)
    };
    if has_unmerged("-journal") {
        return Err(DbError::UnfinishedWrite {
            database: path.to_path_buf(),
        });
    }
    if has_unmerged("-wal") {
        return Err(DbError::ReadOnlyLocation {
            database: path.to_path_buf(),
        });
    }
    // The owner may have finished a recovery since the first probe; its file is not immutable.
    if probe(&connection).is_ok() {
        return Ok(connection);
    }
    let connection =
        Connection::open_with_flags(immutable_uri(path), flags | OpenFlags::SQLITE_OPEN_URI)
            .map_err(failed)?;
    configure(&connection)?;
    probe(&connection).map_err(failed)?;
    Ok(connection)
}

/// Like [`open_read_only_connection`] for a file of the home `_owner` owns. A transaction cut short
/// by a crash is rolled back first, which restores the last committed state and changes nothing
/// else.
pub fn open_owned_for_reading(path: &Path, _owner: &HomeWriter) -> Result<Connection, DbError> {
    match open_read_only_connection(path) {
        Err(DbError::UnfinishedWrite { .. }) => {
            let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let failed = |error| DbError::storage("recover database", error);
            let connection = Connection::open_with_flags(path, flags).map_err(failed)?;
            configure(&connection)?;
            // SQLite rolls back before the first read.
            probe(&connection).map_err(failed)?;
            drop(connection);
            open_read_only_connection(path)
        }
        opened => opened,
    }
}

/// SQLite opens the file and its WAL only at the first read.
fn probe(connection: &Connection) -> rusqlite::Result<()> {
    connection.query_row("SELECT COUNT(*) FROM sqlite_master", [], |_| Ok(()))
}

fn immutable_uri(path: &Path) -> String {
    let mut uri = String::from("file:");
    let path = path.to_string_lossy().replace('\\', "/");
    if path.starts_with("//") {
        uri.push_str("//");
    } else if !path.starts_with('/') && path.contains(':') {
        uri.push('/');
    }
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b':' | b'-' | b'_' | b'.' => {
                uri.push(char::from(byte));
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri.push_str("?immutable=1");
    uri
}

fn configure(connection: &Connection) -> Result<(), DbError> {
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| DbError::storage("configure database busy timeout", error))?;
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|error| DbError::storage("configure database foreign keys", error))
}

fn verify_integrity(connection: &Connection) -> Result<(), DbError> {
    let result = connection
        .query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))
        .map_err(|error| DbError::storage("check database integrity", error))?;
    if result == "ok" {
        return Ok(());
    }
    Err(DbError::Integrity { message: result })
}

fn read_applied(connection: &Connection) -> Result<BTreeSet<String>, DbError> {
    let mut statement = connection
        .prepare("SELECT id FROM lilia_migrations")
        .map_err(|error| DbError::storage("read migration ledger", error))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|error| DbError::storage("read migration ledger", error))?;
    let mut applied = BTreeSet::new();
    for row in rows {
        applied.insert(row.map_err(|error| DbError::storage("read migration ledger", error))?);
    }
    Ok(applied)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const FIRST: Migration = Migration::new(
        "test.first",
        "CREATE TABLE widgets (id TEXT PRIMARY KEY, label TEXT NOT NULL);",
    );
    const SECOND: Migration = Migration::new(
        "test.second",
        "ALTER TABLE widgets ADD COLUMN weight INTEGER NOT NULL DEFAULT 0;",
    );

    #[test]
    fn migrations_apply_once_and_are_skipped_on_reopen() {
        let db = Db::in_memory().unwrap();

        assert_eq!(
            db.migrate(&[FIRST, SECOND]).unwrap(),
            ["test.first", "test.second"]
        );
        assert!(db.migrate(&[FIRST, SECOND]).unwrap().is_empty());
        assert_eq!(
            db.applied_migrations().unwrap(),
            ["test.first", "test.second"]
        );
        assert!(db.has_table("widgets").unwrap());
    }

    #[test]
    fn a_later_migration_is_applied_to_an_already_migrated_database() {
        let db = Db::in_memory().unwrap();
        db.migrate(&[FIRST]).unwrap();

        assert_eq!(db.migrate(&[FIRST, SECOND]).unwrap(), ["test.second"]);
        db.lock()
            .execute(
                "INSERT INTO widgets (id, label, weight) VALUES ('a', 'A', 3)",
                [],
            )
            .unwrap();
        let weight: i64 = db
            .lock()
            .query_row("SELECT weight FROM widgets WHERE id = 'a'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(weight, 3);
    }

    #[test]
    fn a_failing_migration_is_not_recorded_and_leaves_no_partial_schema() {
        let db = Db::in_memory().unwrap();
        let broken = Migration::new(
            "test.broken",
            "CREATE TABLE good (id TEXT PRIMARY KEY); CREATE TABLE good (id TEXT PRIMARY KEY);",
        );

        assert!(matches!(
            db.migrate(&[broken]),
            Err(DbError::Migration {
                id: "test.broken",
                ..
            })
        ));
        assert!(db.applied_migrations().unwrap().is_empty());
        assert!(!db.has_table("good").unwrap());
    }

    #[test]
    fn clones_share_one_connection_and_therefore_one_transaction_scope() {
        let db = Db::in_memory().unwrap();
        db.migrate(&[FIRST]).unwrap();
        let mirror = db.clone();

        db.lock()
            .execute("INSERT INTO widgets (id, label) VALUES ('x', 'X')", [])
            .unwrap();
        let count: i64 = mirror
            .lock()
            .query_row("SELECT COUNT(*) FROM widgets", [], |row| row.get(0))
            .unwrap();

        assert_eq!(count, 1);
    }

    #[test]
    fn opening_a_corrupt_file_is_refused_without_rewriting_it() {
        let directory = tempfile::tempdir().unwrap();
        let writer = HomeWriter::acquire(
            &crate::LiliaDataPaths::from_home(directory.path()),
            crate::WriterRole::Desktop,
        )
        .unwrap();
        let path = directory.path().join("corrupt.db");
        let bytes = b"this is not a sqlite database";
        std::fs::File::create(&path)
            .unwrap()
            .write_all(bytes)
            .unwrap();

        assert!(Db::open(&path, &writer).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    /// Permissions do not bind root, for which this only covers the ordinary read-only path.
    #[cfg(unix)]
    #[test]
    fn a_database_in_a_read_only_directory_is_readable_unless_it_was_left_unfinished() {
        use std::os::unix::fs::PermissionsExt;

        let parent = tempfile::tempdir().unwrap();
        let set_mode = |directory: &Path, mode| {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let write_wal_database = |path: &Path| {
            let connection = Connection::open(path).unwrap();
            connection
                .execute_batch(
                    "PRAGMA journal_mode = WAL; CREATE TABLE t (v); INSERT INTO t VALUES (7);",
                )
                .unwrap();
            connection
        };

        let closed = parent.path().join("closed 100% #1?");
        std::fs::create_dir(&closed).unwrap();
        drop(write_wal_database(&closed.join("a.db")));
        set_mode(&closed, 0o555);
        let value: i64 = open_read_only_connection(&closed.join("a.db"))
            .unwrap()
            .query_row("SELECT v FROM t", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, 7);
        set_mode(&closed, 0o755);

        let unfinished = parent.path().join("unfinished");
        std::fs::create_dir(&unfinished).unwrap();
        let live = write_wal_database(&closed.join("b.db"));
        for suffix in ["", "-wal"] {
            std::fs::copy(
                closed.join(format!("b.db{suffix}")),
                unfinished.join(format!("b.db{suffix}")),
            )
            .unwrap();
        }
        drop(live);
        set_mode(&unfinished, 0o555);
        // Never the stale contents of the main file alone.
        match open_read_only_connection(&unfinished.join("b.db")) {
            Ok(connection) => {
                let value: i64 = connection
                    .query_row("SELECT v FROM t", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(value, 7);
            }
            Err(error) => assert!(matches!(error, DbError::ReadOnlyLocation { .. })),
        }
        set_mode(&unfinished, 0o755);
    }

    #[test]
    fn foreign_keys_are_enforced_on_the_shared_connection() {
        let db = Db::in_memory().unwrap();
        db.migrate(&[Migration::new(
            "test.fk",
            "CREATE TABLE parents (id TEXT PRIMARY KEY);
             CREATE TABLE children (
               id TEXT PRIMARY KEY,
               parent_id TEXT NOT NULL REFERENCES parents(id) ON DELETE CASCADE
             );",
        )])
        .unwrap();

        let rejected = db.lock().execute(
            "INSERT INTO children (id, parent_id) VALUES ('c', 'missing')",
            [],
        );

        assert!(rejected.is_err());
    }
}
