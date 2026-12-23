use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE nodes ADD COLUMN agent_version TEXT;
             ALTER TABLE nodes ADD COLUMN agent_architecture TEXT;
             ALTER TABLE nodes ADD COLUMN update_state TEXT;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE nodes DROP COLUMN update_state;
             ALTER TABLE nodes DROP COLUMN agent_architecture;
             ALTER TABLE nodes DROP COLUMN agent_version;",
            )
            .await?;
        Ok(())
    }
}
