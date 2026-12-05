use super::*;
use crate::database::entity::user;
use sea_orm::{ActiveValue::Set, ConnectionTrait, EntityTrait, sqlx};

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
async fn migration_creates_database_and_preserves_users_on_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let database = open(&path).await?;
    assert!(path.is_file());
    let now = sea_orm::prelude::DateTimeUtc::UNIX_EPOCH;
    user::Entity::insert(user::ActiveModel {
        id: Set("test".to_owned()),
        name: Set("Test user".to_owned()),
        role: Set("member".to_owned()),
        email: Set("test@example.com".to_owned()),
        email_verified: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .exec(&database)
    .await?;
    database.close().await?;

    let database = open(&path).await?;
    let user = user::Entity::find_by_id("test")
        .one(&database)
        .await?
        .context("User missing after reopening database")?;
    assert_eq!(user.email, "test@example.com");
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

#[tokio::test]
async fn auth_migration_upgrades_and_rolls_back_an_existing_database() -> Result<()> {
    use crate::database::migration::Migrator;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let existing = Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await?;
    Migrator::up(&existing, Some(1)).await?;
    existing
        .execute_unprepared("INSERT INTO settings (key, value) VALUES ('test', 'persisted')")
        .await?;
    existing.close().await?;

    let database = open(&path).await?;
    let pool = database.get_sqlite_connection_pool();
    let settings_exist: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'settings')",
    )
    .fetch_one(pool)
    .await?;
    assert!(!settings_exist);

    for statement in [
        "INSERT INTO user (id, name, email, emailVerified, createdAt, updatedAt) VALUES ('u', 'User', 'test@example.com', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO session (id, userId, token, expiresAt, createdAt, updatedAt)
         VALUES ('s', 'u', 'token', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO account (id, userId, accountId, providerId, createdAt, updatedAt)
         VALUES ('a', 'u', 'u', 'credential', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO verification VALUES ('v', 'test@example.com', 'value', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    ] {
        sqlx::query(statement).execute(pool).await?;
    }

    let user = user::Entity::find_by_id("u")
        .one(&database)
        .await?
        .context("Auth user missing after insert")?;
    assert!(user.email_verified);

    for statement in [
        "INSERT INTO user (id, name, email, emailVerified, createdAt, updatedAt) VALUES ('other', 'User', 'test@example.com', 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO session (id, userId, token, expiresAt, createdAt, updatedAt)
         VALUES ('duplicate', 'u', 'token', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO session (id, userId, token, expiresAt, createdAt, updatedAt)
         VALUES ('orphan', 'missing', 'new', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO account (id, userId, accountId, providerId, createdAt, updatedAt)
         VALUES ('orphan', 'missing', 'missing', 'credential', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO account (id, userId, accountId, providerId, createdAt, updatedAt)
         VALUES ('invalid', 'u', 'other', 'credential', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    ] {
        let error = sqlx::query(statement)
            .execute(pool)
            .await
            .expect_err("Expected auth constraint violation");
        assert!(error.to_string().contains("constraint failed"), "{error}");
    }

    Migrator::down(&database, Some(2)).await?;
    let settings: i64 = sqlx::query_scalar("SELECT count(*) FROM settings")
        .fetch_one(pool)
        .await?;
    assert_eq!(settings, 0);
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM user")
        .fetch_one(pool)
        .await?;
    assert_eq!(users, 1);

    Migrator::down(&database, Some(1)).await?;
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE type = 'table'
         AND name IN ('user', 'session', 'account', 'verification')",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(tables, 0);
    database.close().await?;
    Ok(())
}
