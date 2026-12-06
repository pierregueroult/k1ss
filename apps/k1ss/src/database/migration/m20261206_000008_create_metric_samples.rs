use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE metric_samples (
                node_id BLOB NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
                recorded_at INTEGER NOT NULL,
                sample TEXT NOT NULL CHECK (json_valid(sample)),
                PRIMARY KEY (node_id, recorded_at)
             ) WITHOUT ROWID;
             CREATE INDEX metric_samples_expiry ON metric_samples (recorded_at);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE metric_samples;")
            .await?;
        Ok(())
    }
}
