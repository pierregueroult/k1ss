use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "ALTER TABLE clusters ADD COLUMN deletion_mode TEXT CHECK (deletion_mode IN ('preserve', 'destroy'));
             ALTER TABLE cluster_nodes ADD COLUMN deletion_state TEXT CHECK (deletion_state IN ('done', 'failed'));"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE cluster_nodes DROP COLUMN deletion_state;
             ALTER TABLE clusters DROP COLUMN deletion_mode;",
            )
            .await?;
        Ok(())
    }
}
