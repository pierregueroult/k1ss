use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE UNIQUE INDEX application_environments_owner ON application_environments (id, application_id);
             CREATE TABLE application_secrets (
                id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
                application_id BLOB NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
                environment_id BLOB,
                name TEXT NOT NULL,
                version INTEGER NOT NULL CHECK (version > 0),
                ciphertext TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                FOREIGN KEY (environment_id, application_id) REFERENCES application_environments (id, application_id) ON DELETE CASCADE
             );
             CREATE UNIQUE INDEX application_secret_names ON application_secrets (application_id, name) WHERE environment_id IS NULL;
             CREATE UNIQUE INDEX environment_secret_names ON application_secrets (environment_id, name) WHERE environment_id IS NOT NULL;"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE application_secrets; DROP INDEX application_environments_owner;",
            )
            .await?;
        Ok(())
    }
}
