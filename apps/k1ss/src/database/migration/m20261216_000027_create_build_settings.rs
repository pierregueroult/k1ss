use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE build_settings (
                    id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
                    max_source_mib INTEGER NOT NULL CHECK (max_source_mib BETWEEN 16 AND 8192),
                    timeout_minutes INTEGER NOT NULL CHECK (timeout_minutes BETWEEN 1 AND 240),
                    concurrency INTEGER NOT NULL CHECK (concurrency BETWEEN 1 AND 8)
                 );
                 INSERT INTO build_settings (id, max_source_mib, timeout_minutes, concurrency)
                 VALUES (1, 1024, 30, 2);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE build_settings;")
            .await?;
        Ok(())
    }
}
