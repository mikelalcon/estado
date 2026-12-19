//! SQLite WAL connection management: serialized `BEGIN IMMEDIATE` writer + bounded read-only pool.

use estado_core::clock;
use estado_core::error::{StorageError, StorageResult};
use rusqlite::{Connection, OpenFlags};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const SLOW_QUERY_THRESHOLD: Duration = Duration::from_millis(100);

const MIGRATION_0001: &str = include_str!("../migrations/0001_init.sql");
const MIGRATION_0002: &str = include_str!("../migrations/0002_phase2_identity_party.sql");
const MIGRATION_0003: &str = include_str!("../migrations/0003_awaiting_approval.sql");
const MIGRATION_0004: &str = include_str!("../migrations/0004_agent_spawner_git_remote.sql");
const MIGRATION_0005: &str = include_str!("../migrations/0005_telemetry_composite_pk.sql");
const MIGRATION_0006: &str = include_str!("../migrations/0006_artifacts.sql");

pub fn map_sql_err(e: rusqlite::Error) -> StorageError {
    match e {
        rusqlite::Error::QueryReturnedNoRows => StorageError::NotFound("row not found".into()),
        rusqlite::Error::SqliteFailure(err, msg) => {
            let detail = msg.unwrap_or_else(|| err.to_string());
            if matches!(
                err.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) {
                tracing::warn!(
                    code = ?err.code,
                    extended_code = err.extended_code,
                    error = %detail,
                    "sqlite database busy or locked"
                );
            }
            match err.extended_code {
                2067 | 1555 => StorageError::AlreadyExists(detail),
                275 => StorageError::Validation(detail),
                _ => StorageError::Backend(detail),
            }
        }
        other => StorageError::Backend(other.to_string()),
    }
}

fn apply_common_pragmas(conn: &Connection, read_only: bool) -> StorageResult<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16000;",
    )
    .map_err(map_sql_err)?;
    if read_only {
        conn.execute_batch("PRAGMA query_only = ON;")
            .map_err(map_sql_err)?;
    } else {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA wal_autocheckpoint = 1000;",
        )
        .map_err(map_sql_err)?;
    }
    Ok(())
}

fn run_migrations(conn: &mut Connection) -> StorageResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version       INTEGER PRIMARY KEY,
             name          TEXT NOT NULL,
             applied_at_ms INTEGER NOT NULL
         );",
    )
    .map_err(map_sql_err)?;

    let migrations: &[(i64, &str, &str)] = &[
        (1, "0001_init", MIGRATION_0001),
        (2, "0002_phase2_identity_party", MIGRATION_0002),
        (3, "0003_awaiting_approval", MIGRATION_0003),
        (4, "0004_agent_spawner_git_remote", MIGRATION_0004),
        (5, "0005_telemetry_composite_pk", MIGRATION_0005),
        (6, "0006_artifacts", MIGRATION_0006),
    ];

    for &(version, name, sql) in migrations {
        let applied: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
                [version],
                |r| r.get(0),
            )
            .map_err(map_sql_err)?;
        if !applied {
            let started = Instant::now();
            tracing::info!(version, name, "applying sqlite schema migration");
            // SQLite table-rebuild migrations require foreign_keys OFF outside the transaction.
            conn.execute_batch("PRAGMA foreign_keys = OFF;")
                .map_err(map_sql_err)?;
            let res = (|| -> StorageResult<()> {
                let tx = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(map_sql_err)?;
                tx.execute_batch(sql).map_err(map_sql_err)?;
                tx.execute(
                    "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
                    rusqlite::params![version, name, clock::now_ms()],
                )
                .map_err(map_sql_err)?;
                tx.commit().map_err(map_sql_err)?;
                Ok(())
            })();
            let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
            match res {
                Ok(()) => {
                    tracing::info!(
                        version,
                        name,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "applied sqlite schema migration"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        version,
                        name,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        error = %err,
                        "sqlite schema migration failed"
                    );
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

pub struct ReadPool {
    idle: Mutex<Vec<Connection>>,
    ready: Condvar,
}

impl ReadPool {
    fn open(path: &Path, size: usize) -> StorageResult<Self> {
        let mut conns = Vec::with_capacity(size.max(1));
        for _ in 0..size.max(1) {
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(map_sql_err)?;
            apply_common_pragmas(&conn, true)?;
            conns.push(conn);
        }
        Ok(Self {
            idle: Mutex::new(conns),
            ready: Condvar::new(),
        })
    }

    pub fn get(&self) -> ReadGuard<'_> {
        let mut guard = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        while guard.is_empty() {
            guard = self.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        let conn = guard.pop().expect("non-empty read pool");
        ReadGuard {
            pool: self,
            conn: Some(conn),
        }
    }
}

pub struct ReadGuard<'a> {
    pool: &'a ReadPool,
    conn: Option<Connection>,
}

impl Deref for ReadGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        self.conn.as_ref().expect("connection active")
    }
}

impl DerefMut for ReadGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn.as_mut().expect("connection active")
    }
}

impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let mut guard = self.pool.idle.lock().unwrap_or_else(|e| e.into_inner());
            guard.push(conn);
            self.pool.ready.notify_one();
        }
    }
}

pub struct SqlitePool {
    path: PathBuf,
    writer: Mutex<Connection>,
    readers: ReadPool,
}

impl SqlitePool {
    pub fn open(path: &Path, read_pool_size: usize) -> StorageResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageError::Backend(format!("create db dir: {e}")))?;
        }
        let mut writer = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_sql_err)?;
        apply_common_pragmas(&writer, false)?;
        let journal_mode: String = writer
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap_or_else(|_| "unknown".to_string());
        run_migrations(&mut writer)?;

        let readers = ReadPool::open(path, read_pool_size)?;
        tracing::info!(
            path = %path.display(),
            journal_mode = %journal_mode,
            read_pool_size = read_pool_size.max(1),
            "opened sqlite database"
        );
        Ok(Self {
            path: path.to_path_buf(),
            writer: Mutex::new(writer),
            readers,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read<F, T>(&self, f: F) -> StorageResult<T>
    where
        F: FnOnce(&Connection) -> StorageResult<T>,
    {
        let started = Instant::now();
        let conn = self.readers.get();
        let out = f(&conn);
        let elapsed = started.elapsed();
        if elapsed >= SLOW_QUERY_THRESHOLD {
            tracing::debug!(
                op = "read",
                elapsed_ms = elapsed.as_millis() as u64,
                "slow sqlite query"
            );
        }
        out
    }

    pub fn read_mut<F, T>(&self, f: F) -> StorageResult<T>
    where
        F: FnOnce(&mut Connection) -> StorageResult<T>,
    {
        let started = Instant::now();
        let mut conn = self.readers.get();
        let out = f(&mut conn);
        let elapsed = started.elapsed();
        if elapsed >= SLOW_QUERY_THRESHOLD {
            tracing::debug!(
                op = "read_mut",
                elapsed_ms = elapsed.as_millis() as u64,
                "slow sqlite query"
            );
        }
        out
    }

    /// Execute an atomic `BEGIN IMMEDIATE` write transaction on the serialized writer connection.
    pub fn write_tx<F, T>(&self, f: F) -> StorageResult<T>
    where
        F: FnOnce(&rusqlite::Transaction<'_>) -> StorageResult<T>,
    {
        let started = Instant::now();
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let tx = guard
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(map_sql_err)?;
        let out = f(&tx)?;
        tx.commit().map_err(map_sql_err)?;
        let elapsed = started.elapsed();
        if elapsed >= SLOW_QUERY_THRESHOLD {
            tracing::debug!(
                op = "write_tx",
                elapsed_ms = elapsed.as_millis() as u64,
                "slow sqlite write transaction"
            );
        }
        Ok(out)
    }

    pub fn with_writer<F, T>(&self, f: F) -> StorageResult<T>
    where
        F: FnOnce(&mut Connection) -> StorageResult<T>,
    {
        let started = Instant::now();
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut guard);
        let elapsed = started.elapsed();
        if elapsed >= SLOW_QUERY_THRESHOLD {
            tracing::debug!(
                op = "with_writer",
                elapsed_ms = elapsed.as_millis() as u64,
                "slow sqlite writer operation"
            );
        }
        out
    }
}
