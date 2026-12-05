use super::*;
use crate::database::entity::setting;
use sea_orm::{ActiveValue::Set, EntityTrait, sqlx};

#[tokio::test]
async fn pool_configures_each_sqlite_connection() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let database = open(&directory.path().join("k1ss.db")).await?;
    let pool = database.get_sqlite_connection_pool();
    assert_eq!(pool.options().get_min_connections(), 1);
    assert_eq!(pool.options().get_max_connections(), 4);

    let mut connections = Vec::new();
    for _ in 0..4 {
        let mut connection = pool.acquire().await?;
        let (journal, foreign_keys, busy_timeout, synchronous): (String, i64, i64, i64) =
            sqlx::query_as(
                "SELECT journal_mode, foreign_keys, timeout, synchronous
                 FROM pragma_journal_mode(), pragma_foreign_keys(),
                      pragma_busy_timeout(), pragma_synchronous()",
            )
            .fetch_one(&mut *connection)
            .await?;
        assert_eq!(
            (journal.as_str(), foreign_keys, busy_timeout, synchronous),
            ("wal", 1, 5000, 2)
        );
        connections.push(connection);
    }

    drop(connections);
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn migration_creates_database_and_preserves_settings_on_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let database = open(&path).await?;
    assert!(path.is_file());
    setting::Entity::insert(setting::ActiveModel {
        key: Set("test".to_owned()),
        value: Set("persisted".to_owned()),
    })
    .exec(&database)
    .await?;
    database.close().await?;

    let database = open(&path).await?;
    let setting = setting::Entity::find_by_id("test")
        .one(&database)
        .await?
        .context("Setting missing after reopening database")?;
    assert_eq!(setting.value, "persisted");
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn connection_fails_when_database_path_is_a_directory() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let error = open(directory.path())
        .await
        .expect_err("Expected SQLite to reject a directory");
    assert!(error.to_string().contains("Failed to open SQLite database"));
    Ok(())
}
