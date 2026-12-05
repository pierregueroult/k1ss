use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE enrollment_tokens (
                    token_hash BLOB NOT NULL PRIMARY KEY CHECK (length(token_hash) = 32),
                    site_id BLOB NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
                    expires_at INTEGER NOT NULL
                 );
                 CREATE INDEX enrollment_tokens_expiry ON enrollment_tokens (expires_at);
                 CREATE INDEX enrollment_tokens_site ON enrollment_tokens (site_id);
                 CREATE TABLE node_network (
                    node_id BLOB NOT NULL PRIMARY KEY REFERENCES nodes (id) ON DELETE CASCADE,
                    public_key BLOB NOT NULL UNIQUE CHECK (length(public_key) = 32),
                    address_slot INTEGER NOT NULL UNIQUE CHECK (address_slot BETWEEN 1 AND 65534)
                 );",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE node_network; DROP TABLE enrollment_tokens;")
            .await?;
        Ok(())
    }
}
