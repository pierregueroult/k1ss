use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE clusters (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                name TEXT NOT NULL UNIQUE,
                network_slot INTEGER NOT NULL UNIQUE CHECK (network_slot BETWEEN 0 AND 7),
                version TEXT NOT NULL,
                created_at TEXT NOT NULL
             );
             CREATE TABLE cluster_nodes (
                node_id BLOB NOT NULL PRIMARY KEY REFERENCES nodes (id) ON DELETE RESTRICT,
                cluster_id BLOB NOT NULL REFERENCES clusters (id) ON DELETE CASCADE,
                role TEXT NOT NULL CHECK (role IN ('server', 'worker')),
                phase TEXT NOT NULL CHECK (phase IN ('queued', 'provisioning', 'installed', 'failed')),
                ready BOOLEAN NOT NULL DEFAULT 0,
                agent_token TEXT,
                error TEXT,
                dedicated BOOLEAN NOT NULL DEFAULT 0
             );
             CREATE UNIQUE INDEX cluster_standard_server ON cluster_nodes (cluster_id) WHERE role = 'server';
             CREATE INDEX cluster_nodes_cluster ON cluster_nodes (cluster_id);"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE cluster_nodes; DROP TABLE clusters;")
            .await?;
        Ok(())
    }
}
