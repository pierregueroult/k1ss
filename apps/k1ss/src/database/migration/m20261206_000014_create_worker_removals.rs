use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE worker_removals (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                cluster_id BLOB NOT NULL REFERENCES clusters (id) ON DELETE CASCADE,
                node_id BLOB NOT NULL REFERENCES nodes (id) ON DELETE RESTRICT,
                kubernetes_name TEXT NOT NULL,
                kubernetes_uid TEXT NOT NULL,
                stage TEXT NOT NULL CHECK (stage IN ('drain', 'stop', 'forget', 'succeeded')),
                error TEXT
             );
             CREATE UNIQUE INDEX worker_removals_active ON worker_removals(node_id) WHERE stage <> 'succeeded';
             CREATE INDEX worker_removals_cluster ON worker_removals(cluster_id);",
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE worker_removals;")
            .await?;
        Ok(())
    }
}
