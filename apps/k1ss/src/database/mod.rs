pub(crate) mod entity;
mod migration;

use anyhow::{Context, Result};
use sea_orm::{
    ConnectOptions, Database, DatabaseConnection, TransactionTrait,
    sqlx::sqlite::{SqliteJournalMode, SqliteSynchronous},
};
use sea_orm_migration::MigratorTrait;
use std::{path::Path, time::Duration};

pub(crate) async fn open(path: &Path) -> Result<DatabaseConnection> {
    let filename = path.to_owned();
    let mut options = ConnectOptions::new("sqlite://k1ss.db");
    options
        .min_connections(1)
        .max_connections(4)
        .connect_timeout(Duration::from_secs(5))
        .acquire_timeout(Duration::from_secs(5))
        .sqlx_logging(false)
        .map_sqlx_sqlite_opts(move |options| {
            options
                .filename(&filename)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(5))
                .synchronous(SqliteSynchronous::Full)
        });

    let database = Database::connect(options)
        .await
        .with_context(|| format!("Failed to open SQLite database at {}", path.display()))?;
    let transaction = database
        .begin()
        .await
        .context("Failed to begin SQLite migration")?;
    migration::Migrator::up(&transaction, None)
        .await
        .context("Failed to apply SQLite migrations")?;
    transaction
        .commit()
        .await
        .context("Failed to commit SQLite migrations")?;
    Ok(database)
}

#[cfg(test)]
mod tests;
