//! SQLite pool and platform repos. Repo conventions (the app's too): reads are scoped by
//! `UserId`; timestamps bind via `time::to_db`; lists are oldest first; read-then-write
//! transactions use `BEGIN IMMEDIATE`.

mod jobs;
mod ledger;
mod people;

pub use jobs::Jobs;
pub use ledger::{Audit, Usage};
pub use people::{Devices, Users};

use std::str::FromStr;

use sqlx::ConnectOptions;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

use crate::{Error, Result};

pub use sqlx::SqlitePool;

/// Schema for a dedicated platform database, embedded for downstream applications.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Clone)]
pub struct Store {
    pub users: Users,
    pub devices: Devices,
    pub jobs: Jobs,
    pub usage: Usage,
    pub audit: Audit,
}

impl Store {
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            users: Users(pool.clone()),
            devices: Devices(pool.clone()),
            jobs: Jobs(pool.clone()),
            usage: Usage(pool.clone()),
            audit: Audit(pool),
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match &e {
            sqlx::Error::RowNotFound => Error::not_found("row", ""),
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                Error::Conflict(d.message().to_string())
            }
            // The caller sent an id that doesn't exist: 422, not 500.
            sqlx::Error::Database(d) if d.is_foreign_key_violation() => {
                Error::Invalid(format!("a referenced row does not exist ({})", d.message()))
            }
            sqlx::Error::Database(d) if d.is_check_violation() => {
                Error::Invalid(format!("value rejected by the database ({})", d.message()))
            }
            _ => Error::Database(e.to_string()),
        }
    }
}

impl From<sqlx::migrate::MigrateError> for Error {
    fn from(e: sqlx::migrate::MigrateError) -> Self {
        Error::Database(format!("migrate: {e}"))
    }
}

/// `sqlite://data/platform.db` or `sqlite::memory:`; creates the file if missing.
pub async fn connect(url: &str) -> Result<SqlitePool> {
    let opts = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal);
    if let Some(dir) = opts.get_filename().parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)
            .map_err(|e| Error::Database(format!("create {}: {e}", dir.display())))?;
    }
    if !(url.contains(":memory:") || url.contains("mode=memory")) {
        return Ok(SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts)
            .await?);
    }
    // An in-memory DB dies with its last connection, and the pool drops connections whose
    // query was cancelled; this one keeps it alive for the rest of the runtime.
    let keeper = opts.connect().await?;
    tokio::spawn(async move {
        let _keeper = keeper;
        std::future::pending::<()>().await
    });
    Ok(SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await?)
}
