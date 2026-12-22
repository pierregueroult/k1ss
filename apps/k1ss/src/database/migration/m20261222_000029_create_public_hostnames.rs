use sea_orm_migration::prelude::*;

/// The hostnames the public routes reserve: a hostname belongs to one
/// environment of the fleet and goes away with it. A domain cannot be deleted
/// while a hostname uses it.
#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE public_hostnames (
                    hostname TEXT NOT NULL PRIMARY KEY
                        CHECK (hostname = lower(hostname) AND length(hostname) BETWEEN 3 AND 253),
                    application_id BLOB NOT NULL REFERENCES applications (id) ON DELETE CASCADE,
                    environment_id BLOB NOT NULL
                        REFERENCES application_environments (id) ON DELETE CASCADE,
                    domain_id BLOB REFERENCES domains (id),
                    status TEXT NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending', 'verified', 'error')),
                    message TEXT,
                    checked_at TEXT
                 );
                 CREATE INDEX public_hostnames_application ON public_hostnames (application_id);
                 CREATE INDEX public_hostnames_environment ON public_hostnames (environment_id);
                 CREATE INDEX public_hostnames_domain ON public_hostnames (domain_id);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE public_hostnames;")
            .await?;
        Ok(())
    }
}
