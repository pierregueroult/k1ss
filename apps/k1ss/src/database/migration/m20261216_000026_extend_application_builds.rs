use sea_orm_migration::prelude::*;

/// Queues builds: SQLite cannot widen a CHECK constraint, so the table is
/// copied into its new shape. Existing rows keep their values and get no
/// component, environment, error or timestamps.
#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE application_builds_next (
                    id TEXT NOT NULL PRIMARY KEY,
                    application_id BLOB NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
                    repository TEXT NOT NULL,
                    commit_hash TEXT NOT NULL,
                    phase TEXT NOT NULL CHECK (phase IN ('queued', 'building', 'ready', 'failed')),
                    image TEXT,
                    updated_at TEXT NOT NULL,
                    component_id BLOB,
                    environment_id BLOB,
                    error TEXT,
                    started_at TEXT,
                    finished_at TEXT
                 );
                 INSERT INTO application_builds_next
                    (id, application_id, repository, commit_hash, phase, image, updated_at)
                 SELECT id, application_id, repository, commit_hash, phase, image, updated_at
                 FROM application_builds;
                 DROP TABLE application_builds;
                 ALTER TABLE application_builds_next RENAME TO application_builds;
                 CREATE INDEX application_builds_history ON application_builds (application_id, updated_at);
                 CREATE INDEX application_builds_queue ON application_builds (phase, updated_at);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE application_builds_previous (
                    id TEXT NOT NULL PRIMARY KEY,
                    application_id BLOB NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
                    repository TEXT NOT NULL,
                    commit_hash TEXT NOT NULL,
                    phase TEXT NOT NULL CHECK (phase IN ('building', 'ready', 'failed')),
                    image TEXT,
                    updated_at TEXT NOT NULL
                 );
                 INSERT INTO application_builds_previous
                 SELECT id, application_id, repository, commit_hash,
                    CASE phase WHEN 'queued' THEN 'failed' ELSE phase END, image, updated_at
                 FROM application_builds;
                 DROP TABLE application_builds;
                 ALTER TABLE application_builds_previous RENAME TO application_builds;
                 CREATE INDEX application_builds_history ON application_builds (application_id, updated_at);",
            )
            .await?;
        Ok(())
    }
}
