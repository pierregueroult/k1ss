use sea_orm_migration::{
    prelude::*,
    sea_orm::{DbBackend, Statement},
};
use uuid::Uuid;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let connection = manager.get_connection();
        connection
            .execute_unprepared(
                "CREATE TABLE fleets (
                    id BLOB NOT NULL PRIMARY KEY CHECK (typeof(id) = 'blob' AND length(id) = 16),
                    name TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                 );
                 CREATE UNIQUE INDEX fleets_singleton ON fleets ((1));
                 CREATE TABLE sites (
                    id BLOB NOT NULL PRIMARY KEY CHECK (typeof(id) = 'blob' AND length(id) = 16),
                    fleet_id BLOB NOT NULL REFERENCES fleets (id) ON DELETE RESTRICT,
                    name TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                 );
                 CREATE INDEX sites_fleet ON sites (fleet_id);
                 CREATE TABLE nodes (
                    id BLOB NOT NULL PRIMARY KEY CHECK (typeof(id) = 'blob' AND length(id) = 16),
                    site_id BLOB NOT NULL REFERENCES sites (id) ON DELETE RESTRICT,
                    name TEXT NOT NULL,
                    hostname TEXT NOT NULL,
                    status TEXT NOT NULL CHECK (status IN ('pending', 'online', 'offline')),
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    revoked_at TEXT
                 );
                 CREATE INDEX nodes_site ON nodes (site_id);
                 CREATE TABLE node_roles (
                    node_id BLOB NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
                    role TEXT NOT NULL CHECK (role IN ('control_plane', 'worker')),
                    PRIMARY KEY (node_id, role)
                 );",
            )
            .await?;

        let fleet_id = Uuid::new_v4();
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO fleets (id, name, created_at, updated_at) VALUES (?, 'Fleet', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
                [fleet_id.into()],
            ))
            .await?;
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO sites (id, fleet_id, name, created_at, updated_at) VALUES (?, ?, 'Default', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
                [Uuid::new_v4().into(), fleet_id.into()],
            ))
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE node_roles;
                 DROP TABLE nodes;
                 DROP TABLE sites;
                 DROP TABLE fleets;",
            )
            .await?;
        Ok(())
    }
}
