use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let database = manager.get_connection();

        database
            .execute_unprepared(
                "CREATE TABLE user (
                    id TEXT NOT NULL PRIMARY KEY,
                    name TEXT NOT NULL,
                    email TEXT NOT NULL UNIQUE,
                    emailVerified BOOLEAN NOT NULL,
                    createdAt DATETIME NOT NULL,
                    updatedAt DATETIME NOT NULL
                )",
            )
            .await?;

        database
            .execute_unprepared(
                "CREATE TABLE session (
                    id TEXT NOT NULL PRIMARY KEY,
                    userId TEXT NOT NULL,
                    token TEXT NOT NULL UNIQUE,
                    expiresAt DATETIME NOT NULL,
                    ipAddress TEXT,
                    userAgent TEXT,
                    createdAt DATETIME NOT NULL,
                    updatedAt DATETIME NOT NULL,
                    FOREIGN KEY (userId) REFERENCES user (id)
                )",
            )
            .await?;

        database
            .execute_unprepared(
                "CREATE TABLE account (
                    id TEXT NOT NULL PRIMARY KEY,
                    userId TEXT NOT NULL,
                    accountId TEXT NOT NULL,
                    providerId TEXT NOT NULL,
                    accessToken TEXT,
                    refreshToken TEXT,
                    accessTokenExpiresAt DATETIME,
                    refreshTokenExpiresAt DATETIME,
                    scope TEXT,
                    idToken TEXT,
                    password TEXT,
                    createdAt DATETIME NOT NULL,
                    updatedAt DATETIME NOT NULL,
                    FOREIGN KEY (userId) REFERENCES user (id),
                    CHECK (providerId <> 'credential' OR accountId = userId)
                )",
            )
            .await?;

        database
            .execute_unprepared(
                "CREATE TABLE verification (
                    id TEXT NOT NULL PRIMARY KEY,
                    identifier TEXT NOT NULL,
                    value TEXT NOT NULL,
                    expiresAt DATETIME NOT NULL,
                    createdAt DATETIME NOT NULL,
                    updatedAt DATETIME NOT NULL
                )",
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["verification", "account", "session", "user"] {
            manager
                .drop_table(Table::drop().table(Alias::new(table)).to_owned())
                .await?;
        }

        Ok(())
    }
}
