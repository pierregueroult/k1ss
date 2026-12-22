use sea_orm_migration::prelude::*;

/// When a domain or a route hostname last passed its DNS check, so that a
/// name that turns to `error` keeps its routes for a grace period. Names
/// verified before the column existed count from their last check.
#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE domains ADD COLUMN verified_at TEXT;
                 UPDATE domains SET verified_at = checked_at WHERE status = 'verified';
                 ALTER TABLE public_hostnames ADD COLUMN verified_at TEXT;
                 UPDATE public_hostnames SET verified_at = checked_at
                    WHERE status = 'verified';",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE public_hostnames DROP COLUMN verified_at;
                 ALTER TABLE domains DROP COLUMN verified_at;",
            )
            .await?;
        Ok(())
    }
}
