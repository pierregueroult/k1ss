use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE node_roles RENAME TO legacy_node_roles;
                 CREATE TABLE node_roles (
                    node_id BLOB NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
                    role TEXT NOT NULL CHECK (role IN ('controller', 'relay', 'gateway')),
                    PRIMARY KEY (node_id, role)
                 );
                 INSERT INTO node_roles (node_id, role)
                 SELECT node_id, CASE role WHEN 'control_plane' THEN 'controller' ELSE role END
                 FROM legacy_node_roles
                 WHERE role <> 'worker';",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE node_roles;
                 ALTER TABLE legacy_node_roles RENAME TO node_roles;",
            )
            .await?;
        Ok(())
    }
}
