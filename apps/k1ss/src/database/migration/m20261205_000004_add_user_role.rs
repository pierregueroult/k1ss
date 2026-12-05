use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE user ADD COLUMN role TEXT NOT NULL DEFAULT 'member'
                 CHECK (role IN ('owner', 'admin', 'member'));
                 CREATE UNIQUE INDEX user_single_owner ON user (role) WHERE role = 'owner';
                 CREATE UNIQUE INDEX account_single_credential ON account (userId)
                 WHERE providerId = 'credential';
                 CREATE INDEX session_user ON session (userId);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP INDEX session_user;
                 DROP INDEX account_single_credential;
                 DROP INDEX user_single_owner;
                 ALTER TABLE user DROP COLUMN role;",
            )
            .await?;
        Ok(())
    }
}
