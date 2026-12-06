use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE applications (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                generation INTEGER NOT NULL CHECK (generation > 0),
                created_at TEXT NOT NULL
             );
             CREATE TABLE application_revisions (
                application_id BLOB NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
                number INTEGER NOT NULL CHECK (number > 0),
                snapshot TEXT NOT NULL,
                author_id TEXT REFERENCES user (id) ON DELETE SET NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (application_id, number)
             );
             CREATE TABLE application_environments (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                application_id BLOB NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
                cluster_id BLOB NOT NULL REFERENCES clusters (id) ON DELETE RESTRICT,
                namespace TEXT NOT NULL,
                UNIQUE (cluster_id, namespace)
             );
             CREATE INDEX application_environments_application ON application_environments (application_id);"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "DROP TABLE application_environments; DROP TABLE application_revisions; DROP TABLE applications;"
        ).await?;
        Ok(())
    }
}
