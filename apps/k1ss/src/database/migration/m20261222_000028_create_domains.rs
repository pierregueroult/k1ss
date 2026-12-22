use sea_orm_migration::prelude::*;

/// Domains declared for public exposure. A domain goes away with its cluster.
#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE domains (
                    id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                    name TEXT NOT NULL UNIQUE
                        CHECK (name = lower(name) AND length(name) BETWEEN 3 AND 253),
                    cluster_id BLOB NOT NULL REFERENCES clusters (id) ON DELETE CASCADE,
                    status TEXT NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending', 'verified', 'error')),
                    message TEXT,
                    checked_at TEXT,
                    created_at TEXT NOT NULL
                 );
                 CREATE INDEX domains_cluster ON domains (cluster_id);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE domains;")
            .await?;
        Ok(())
    }
}
