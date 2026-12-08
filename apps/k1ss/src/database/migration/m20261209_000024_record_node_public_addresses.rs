use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE nodes ADD COLUMN observed_ipv4 TEXT;
             ALTER TABLE nodes ADD COLUMN observed_ipv6 TEXT;
             ALTER TABLE nodes ADD COLUMN ipv4_override TEXT;
             ALTER TABLE nodes ADD COLUMN ipv6_override TEXT;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE nodes DROP COLUMN ipv6_override;
             ALTER TABLE nodes DROP COLUMN ipv4_override;
             ALTER TABLE nodes DROP COLUMN observed_ipv6;
             ALTER TABLE nodes DROP COLUMN observed_ipv4;",
            )
            .await?;
        Ok(())
    }
}
