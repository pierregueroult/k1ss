pub(crate) mod entity;
mod migration;

use anyhow::{Context, Result};
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, DbErr,
    SqliteTransactionMode, Statement, TransactionOptions, TransactionTrait,
    sqlx::sqlite::{SqliteJournalMode, SqliteSynchronous},
};
use sea_orm_migration::MigratorTrait;
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// Starts a transaction that reads then writes. A deferred `BEGIN` takes a
/// read snapshot first, and SQLite fails its first write at once with
/// `SQLITE_BUSY_SNAPSHOT` when another connection committed in between, with
/// no busy wait. `BEGIN IMMEDIATE` takes the write lock up front and waits for
/// it within the busy timeout.
pub(crate) async fn begin_write<C: TransactionTrait>(
    database: &C,
) -> Result<C::Transaction, DbErr> {
    database
        .begin_with_options(TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..TransactionOptions::default()
        })
        .await
}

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
    let transaction = begin_write(&database)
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

/// Writes a consistent copy of the database at `path` to `target`, mode 0600,
/// with `VACUUM INTO` on a read-only connection, so that nothing is migrated.
/// An older `target` is replaced. Meant for root: the `-wal` and `-shm` files of
/// the database keep the owner of the database.
pub(crate) fn backup(path: &Path, target: &Path) -> Result<()> {
    let partial = target.with_extension("partial");
    if let Err(error) = fs::remove_file(&partial)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    database_owner(path)?;
    let copied = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(vacuum_into(path, &partial));
    let owned = keep_owner(path).map(|skipped| {
        for name in skipped {
            eprintln!(
                "Warning: {} is not a regular file with a single link; its owner is left as it is",
                name.display()
            );
        }
    });
    if let Err(error) = copied.and(owned) {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    fs::set_permissions(&partial, fs::Permissions::from_mode(0o600))?;
    fs::File::open(&partial)?.sync_all()?;
    fs::rename(&partial, target)?;
    Ok(())
}

async fn vacuum_into(path: &Path, target: &Path) -> Result<()> {
    let filename = path.to_owned();
    let target = target
        .to_str()
        .context("The backup path is not valid UTF-8")?
        .to_owned();
    let mut options = ConnectOptions::new("sqlite://k1ss.db");
    options
        .min_connections(1)
        .max_connections(1)
        .connect_timeout(Duration::from_secs(5))
        .acquire_timeout(Duration::from_secs(5))
        .sqlx_logging(false)
        .map_sqlx_sqlite_opts(move |options| {
            options
                .filename(&filename)
                .read_only(true)
                .create_if_missing(false)
                .busy_timeout(Duration::from_secs(5))
        });
    let database = Database::connect(options)
        .await
        .with_context(|| format!("Failed to open SQLite database at {}", path.display()))?;
    let vacuumed = database
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "VACUUM INTO ?",
            [target.into()],
        ))
        .await
        .context("Failed to copy the SQLite database");
    database.close().await?;
    vacuumed?;
    Ok(())
}

/// The owner of the database at `path`, which must be a regular file: the
/// state directory belongs to the service, so a link there is not followed.
fn database_owner(path: &Path) -> Result<(u32, u32)> {
    let database = fs::symlink_metadata(path)
        .with_context(|| format!("Failed to inspect {}", path.display()))?;
    anyhow::ensure!(
        database.file_type().is_file(),
        "{} is not a regular file",
        path.display()
    );
    Ok((database.uid(), database.gid()))
}

/// Gives the `-wal` and `-shm` files of the database at `path` its owner back,
/// in case a connection made by root created them, and returns the files left
/// alone. Only a regular file with a single link is changed, with `lchown`,
/// which never follows a link even if the file is swapped for one meanwhile.
fn keep_owner(path: &Path) -> Result<Vec<PathBuf>> {
    let (uid, gid) = database_owner(path)?;
    let mut skipped = Vec::new();
    for suffix in ["-wal", "-shm"] {
        let mut name = OsString::from(path.as_os_str());
        name.push(suffix);
        let name = PathBuf::from(name);
        let file = match fs::symlink_metadata(&name) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if !file.file_type().is_file() || file.nlink() != 1 {
            skipped.push(name);
        } else if (file.uid(), file.gid()) != (uid, gid) {
            std::os::unix::fs::lchown(&name, Some(uid), Some(gid))?;
        }
    }
    Ok(skipped)
}

#[cfg(test)]
mod tests;
