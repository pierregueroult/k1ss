use sea_orm_migration::prelude::*;

/// What the public routes need beyond their configuration: the routes each
/// deployment operation applied, the certificates the server Agent of each
/// cluster reports, and the outcome of the last HTTPS probe of each route.
#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE application_deployment_operations ADD COLUMN public_routes TEXT
                    CHECK (public_routes IS NULL OR json_valid(public_routes));
                 ALTER TABLE clusters ADD COLUMN certificates TEXT
                    CHECK (certificates IS NULL OR json_valid(certificates));
                 CREATE TABLE public_route_probes (
                    route_id BLOB NOT NULL PRIMARY KEY,
                    environment_id BLOB NOT NULL
                        REFERENCES application_environments (id) ON DELETE CASCADE,
                    reachable INTEGER NOT NULL CHECK (reachable IN (0, 1)),
                    message TEXT,
                    checked_at TEXT NOT NULL
                 );
                 CREATE INDEX public_route_probes_environment
                    ON public_route_probes (environment_id);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE public_route_probes;
                 ALTER TABLE clusters DROP COLUMN certificates;
                 ALTER TABLE application_deployment_operations DROP COLUMN public_routes;",
            )
            .await?;
        Ok(())
    }
}
