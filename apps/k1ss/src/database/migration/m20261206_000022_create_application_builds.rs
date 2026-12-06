use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE application_builds (
                id TEXT NOT NULL PRIMARY KEY,
                application_id BLOB NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
                repository TEXT NOT NULL,
                commit_hash TEXT NOT NULL,
                phase TEXT NOT NULL CHECK (phase IN ('building', 'ready', 'failed')),
                image TEXT,
                updated_at TEXT NOT NULL
             );
             CREATE INDEX application_builds_history ON application_builds (application_id, updated_at);"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE application_builds;")
            .await?;
        Ok(())
    }
}
