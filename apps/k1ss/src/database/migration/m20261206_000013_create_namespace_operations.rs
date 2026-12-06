use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE namespace_operations (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                cluster_id BLOB NOT NULL REFERENCES clusters (id) ON DELETE CASCADE,
                name TEXT NOT NULL,
                target_uid TEXT,
                phase TEXT NOT NULL CHECK (phase IN ('pending', 'succeeded', 'failed')),
                created_at INTEGER NOT NULL
             );
             CREATE UNIQUE INDEX namespace_operation_pending ON namespace_operations(cluster_id, name) WHERE phase = 'pending';
             CREATE INDEX namespace_operation_cluster ON namespace_operations(cluster_id, created_at);",
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE namespace_operations;")
            .await?;
        Ok(())
    }
}
