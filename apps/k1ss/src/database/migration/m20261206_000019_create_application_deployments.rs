use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE application_releases (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                environment_id BLOB NOT NULL REFERENCES application_environments (id) ON DELETE RESTRICT,
                application_id BLOB NOT NULL,
                revision INTEGER NOT NULL,
                plan TEXT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY (application_id, revision) REFERENCES application_revisions (application_id, number) ON DELETE RESTRICT
             );
             CREATE TABLE application_deployment_operations (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                environment_id BLOB NOT NULL REFERENCES application_environments (id) ON DELETE RESTRICT,
                application_id BLOB NOT NULL,
                revision INTEGER NOT NULL,
                release_id BLOB REFERENCES application_releases (id) ON DELETE RESTRICT,
                plan TEXT NOT NULL,
                phase TEXT NOT NULL CHECK (phase IN ('resolving', 'applying', 'verifying', 'succeeded', 'failed')),
                error TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY (application_id, revision) REFERENCES application_revisions (application_id, number) ON DELETE RESTRICT
             );
             CREATE UNIQUE INDEX application_active_deployment
             ON application_deployment_operations (environment_id)
             WHERE phase IN ('resolving', 'applying', 'verifying');
             CREATE INDEX application_deployment_history ON application_deployment_operations (environment_id, created_at);"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE application_deployment_operations; DROP TABLE application_releases;",
            )
            .await?;
        Ok(())
    }
}
