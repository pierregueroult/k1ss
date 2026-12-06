use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE repository_tokens (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                user_id TEXT NOT NULL REFERENCES user (id) ON DELETE CASCADE,
                repository TEXT NOT NULL,
                secret_hash BLOB NOT NULL UNIQUE CHECK (length(secret_hash) = 32),
                can_push BOOLEAN NOT NULL CHECK (can_push IN (0, 1)),
                created_at TEXT NOT NULL
             );
             CREATE INDEX repository_tokens_user ON repository_tokens (user_id);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE repository_tokens;")
            .await?;
        Ok(())
    }
}
