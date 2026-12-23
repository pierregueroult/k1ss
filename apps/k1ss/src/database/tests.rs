use super::*;
use crate::database::entity::user;
use sea_orm::{ActiveValue::Set, ConnectionTrait, EntityTrait, sqlx};

#[tokio::test]
async fn pool_configures_each_sqlite_connection() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let database = open(&directory.path().join("k1ss.db")).await?;
    let pool = database.get_sqlite_connection_pool();
    assert_eq!(pool.options().get_min_connections(), 1);
    assert_eq!(pool.options().get_max_connections(), 4);

    let mut connections = Vec::new();
    for _ in 0..4 {
        let mut connection = pool.acquire().await?;
        let (journal, foreign_keys, busy_timeout, synchronous): (String, i64, i64, i64) =
            sqlx::query_as(
                "SELECT journal_mode, foreign_keys, timeout, synchronous
                 FROM pragma_journal_mode(), pragma_foreign_keys(),
                      pragma_busy_timeout(), pragma_synchronous()",
            )
            .fetch_one(&mut *connection)
            .await?;
        assert_eq!(
            (journal.as_str(), foreign_keys, busy_timeout, synchronous),
            ("wal", 1, 5000, 2)
        );
        connections.push(connection);
    }

    drop(connections);
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn migration_creates_database_and_preserves_users_on_reopen() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let database = open(&path).await?;
    assert!(path.is_file());
    let now = sea_orm::prelude::DateTimeUtc::UNIX_EPOCH;
    user::Entity::insert(user::ActiveModel {
        id: Set("test".to_owned()),
        name: Set("Test user".to_owned()),
        role: Set("member".to_owned()),
        email: Set("test@example.com".to_owned()),
        email_verified: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .exec(&database)
    .await?;
    database.close().await?;

    let database = open(&path).await?;
    let user = user::Entity::find_by_id("test")
        .one(&database)
        .await?
        .context("User missing after reopening database")?;
    assert_eq!(user.email, "test@example.com");
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn connection_fails_when_database_path_is_a_directory() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let error = open(directory.path())
        .await
        .expect_err("Expected SQLite to reject a directory");
    assert!(error.to_string().contains("Failed to open SQLite database"));
    Ok(())
}

#[tokio::test]
async fn auth_migration_upgrades_and_rolls_back_an_existing_database() -> Result<()> {
    use crate::database::migration::Migrator;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let existing = Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await?;
    Migrator::up(&existing, Some(1)).await?;
    existing
        .execute_unprepared("INSERT INTO settings (key, value) VALUES ('test', 'persisted')")
        .await?;
    existing.close().await?;

    let database = open(&path).await?;
    let pool = database.get_sqlite_connection_pool();
    let settings_exist: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'settings')",
    )
    .fetch_one(pool)
    .await?;
    assert!(!settings_exist);

    for statement in [
        "INSERT INTO user (id, name, email, emailVerified, createdAt, updatedAt) VALUES ('u', 'User', 'test@example.com', 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO session (id, userId, token, expiresAt, createdAt, updatedAt)
         VALUES ('s', 'u', 'token', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO account (id, userId, accountId, providerId, createdAt, updatedAt)
         VALUES ('a', 'u', 'u', 'credential', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO verification VALUES ('v', 'test@example.com', 'value', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    ] {
        sqlx::query(statement).execute(pool).await?;
    }

    let user = user::Entity::find_by_id("u")
        .one(&database)
        .await?
        .context("Auth user missing after insert")?;
    assert!(user.email_verified);

    for statement in [
        "INSERT INTO user (id, name, email, emailVerified, createdAt, updatedAt) VALUES ('other', 'User', 'test@example.com', 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO session (id, userId, token, expiresAt, createdAt, updatedAt)
         VALUES ('duplicate', 'u', 'token', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO session (id, userId, token, expiresAt, createdAt, updatedAt)
         VALUES ('orphan', 'missing', 'new', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO account (id, userId, accountId, providerId, createdAt, updatedAt)
         VALUES ('orphan', 'missing', 'missing', 'credential', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO account (id, userId, accountId, providerId, createdAt, updatedAt)
         VALUES ('invalid', 'u', 'other', 'credential', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    ] {
        let error = sqlx::query(statement)
            .execute(pool)
            .await
            .expect_err("Expected auth constraint violation");
        assert!(error.to_string().contains("constraint failed"), "{error}");
    }

    Migrator::down(&database, Some(30)).await?;
    let settings: i64 = sqlx::query_scalar("SELECT count(*) FROM settings")
        .fetch_one(pool)
        .await?;
    assert_eq!(settings, 0);
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM user")
        .fetch_one(pool)
        .await?;
    assert_eq!(users, 1);

    Migrator::down(&database, Some(1)).await?;
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE type = 'table'
         AND name IN ('user', 'session', 'account', 'verification')",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(tables, 0);
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn fleet_migration_seeds_once_and_enforces_topology() -> Result<()> {
    use crate::database::entity::{fleet, node, node_role, site};
    use sea_orm::{DbBackend, Statement};
    use uuid::Uuid;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let database = open(&path).await?;
    let fleet = fleet::Entity::find()
        .one(&database)
        .await?
        .context("Default fleet missing")?;
    let default_site = site::Entity::find()
        .one(&database)
        .await?
        .context("Default site missing")?;
    assert_eq!(default_site.name, "Default");
    assert_eq!(default_site.fleet_id, fleet.id);

    let now = fleet.created_at;
    let other_site_id = Uuid::new_v4();
    site::Entity::insert(site::ActiveModel {
        id: Set(other_site_id),
        fleet_id: Set(fleet.id),
        name: Set("Other site".to_owned()),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .exec(&database)
    .await?;

    let node_id = Uuid::new_v4();
    node::Entity::insert(node::ActiveModel {
        id: Set(node_id),
        site_id: Set(default_site.id),
        name: Set("Test node".to_owned()),
        hostname: Set("test.local".to_owned()),
        status: Set(node::NodeStatus::Offline),
        created_at: Set(now),
        updated_at: Set(now),
        revoked_at: Set(Some(now)),
        ..Default::default()
    })
    .exec(&database)
    .await?;

    for role in [node_role::NodeRole::Relay, node_role::NodeRole::Controller] {
        node_role::Entity::insert(node_role::ActiveModel {
            node_id: Set(node_id),
            role: Set(role),
        })
        .exec(&database)
        .await?;
    }

    for (sql, id) in [
        (
            "INSERT INTO fleets VALUES (?, 'Second fleet', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            Uuid::new_v4(),
        ),
        ("DELETE FROM sites WHERE id = ?", default_site.id),
        ("UPDATE nodes SET site_id = ? ", Uuid::new_v4()),
        ("UPDATE nodes SET status = 'unknown' WHERE id = ?", node_id),
        ("INSERT INTO node_roles VALUES (?, 'relay')", node_id),
        ("INSERT INTO node_roles VALUES (?, 'unknown')", node_id),
    ] {
        let error = database
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                sql,
                [id.into()],
            ))
            .await
            .expect_err("Expected a fleet constraint violation");
        assert!(error.to_string().contains("constraint failed"), "{error}");
    }

    let mut machine: node::ActiveModel = node::Entity::find_by_id(node_id)
        .one(&database)
        .await?
        .context("Node missing after insert")?
        .into();
    machine.site_id = Set(other_site_id);
    node::Entity::update(machine).exec(&database).await?;
    assert_eq!(
        site::Entity::delete_by_id(default_site.id)
            .exec(&database)
            .await?
            .rows_affected,
        1
    );
    database.close().await?;

    let database = open(&path).await?;
    assert_eq!(fleet::Entity::find().all(&database).await?, [fleet]);
    assert!(
        site::Entity::find_by_id(default_site.id)
            .one(&database)
            .await?
            .is_none()
    );
    assert_eq!(node_role::Entity::find().all(&database).await?.len(), 2);
    node::Entity::delete_by_id(node_id).exec(&database).await?;
    assert!(node_role::Entity::find().all(&database).await?.is_empty());
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn role_migration_keeps_legacy_assignments_and_upgrades_controllers() -> Result<()> {
    use crate::database::{entity::node_role, migration::Migrator};

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let existing = Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await?;
    Migrator::up(&existing, Some(5)).await?;
    existing.execute_unprepared(
        "INSERT INTO nodes (id, site_id, name, hostname, status, created_at, updated_at)
         SELECT randomblob(16), id, 'Old node', 'old-node', 'pending', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP
         FROM sites;
         INSERT INTO node_roles SELECT id, 'control_plane' FROM nodes;
         INSERT INTO node_roles SELECT id, 'worker' FROM nodes;",
    ).await?;
    existing.close().await?;

    let database = open(&path).await?;
    let roles = node_role::Entity::find().all(&database).await?;
    assert_eq!(roles.len(), 1);
    assert_eq!(roles[0].role, node_role::NodeRole::Controller);
    let pool = database.get_sqlite_connection_pool();
    let legacy: Vec<String> =
        sqlx::query_scalar("SELECT role FROM legacy_node_roles ORDER BY role")
            .fetch_all(pool)
            .await?;
    assert_eq!(legacy, ["control_plane", "worker"]);

    Migrator::down(&database, Some(26)).await?;
    let restored: Vec<String> = sqlx::query_scalar("SELECT role FROM node_roles ORDER BY role")
        .fetch_all(pool)
        .await?;
    assert_eq!(restored, legacy);
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn build_migrations_keep_existing_builds_and_seed_the_settings() -> Result<()> {
    use crate::database::migration::Migrator;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let existing = Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await?;
    Migrator::up(&existing, Some(25)).await?;
    existing
        .execute_unprepared(
            "INSERT INTO applications (id, generation, created_at)
             VALUES (x'00000000000000000000000000000001', 1, CURRENT_TIMESTAMP);
             INSERT INTO application_builds
                (id, application_id, repository, commit_hash, phase, image, updated_at)
             VALUES ('old', x'00000000000000000000000000000001', 'vaulnaire', 'abc', 'ready',
                'docker.io/library/nginx@sha256:00', CURRENT_TIMESTAMP);",
        )
        .await?;
    existing.close().await?;

    let database = open(&path).await?;
    let pool = database.get_sqlite_connection_pool();
    let kept: (String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT phase, image, error, started_at FROM application_builds WHERE id = 'old'",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(
        kept,
        (
            "ready".to_owned(),
            "docker.io/library/nginx@sha256:00".to_owned(),
            None,
            None
        )
    );
    sqlx::query("UPDATE application_builds SET phase = 'queued' WHERE id = 'old'")
        .execute(pool)
        .await?;
    let settings: (i64, i64, i64) = sqlx::query_as(
        "SELECT max_source_mib, timeout_minutes, concurrency FROM build_settings WHERE id = 1",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(settings, (1024, 30, 2));
    let error = sqlx::query("UPDATE build_settings SET concurrency = 9")
        .execute(pool)
        .await
        .expect_err("concurrency above 8 must be refused");
    assert!(error.to_string().contains("constraint failed"), "{error}");

    Migrator::down(&database, Some(7)).await?;
    let phase: String = sqlx::query_scalar("SELECT phase FROM application_builds WHERE id = 'old'")
        .fetch_one(pool)
        .await?;
    assert_eq!(phase, "failed");
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn domain_migration_upgrades_a_database_from_before_the_domains() -> Result<()> {
    use crate::database::migration::Migrator;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let existing = Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await?;
    Migrator::up(&existing, Some(27)).await?;
    existing
        .execute_unprepared(
            "INSERT INTO clusters (id, name, network_slot, version, created_at)
             VALUES (x'00000000000000000000000000000001', 'vaulnaire', 0, 'v1.35.11+k3s1',
                CURRENT_TIMESTAMP);",
        )
        .await?;
    existing.close().await?;

    let database = open(&path).await?;
    let pool = database.get_sqlite_connection_pool();
    sqlx::query(
        "INSERT INTO domains (id, name, cluster_id, created_at)
         VALUES (x'00000000000000000000000000000002', 'hotel-vaulnaire.example',
            x'00000000000000000000000000000001', CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    let status: String = sqlx::query_scalar("SELECT status FROM domains")
        .fetch_one(pool)
        .await?;
    assert_eq!(status, "pending");
    for statement in [
        // The name is unique.
        "INSERT INTO domains (id, name, cluster_id, created_at)
         VALUES (randomblob(16), 'hotel-vaulnaire.example', x'00000000000000000000000000000001',
            CURRENT_TIMESTAMP)",
        // The name is lowercase.
        "INSERT INTO domains (id, name, cluster_id, created_at)
         VALUES (randomblob(16), 'Auberge.example', x'00000000000000000000000000000001',
            CURRENT_TIMESTAMP)",
        "INSERT INTO domains (id, name, cluster_id, status, created_at)
         VALUES (randomblob(16), 'auberge.example', x'00000000000000000000000000000001',
            'unknown', CURRENT_TIMESTAMP)",
        "INSERT INTO domains (id, name, cluster_id, created_at)
         VALUES (randomblob(16), 'auberge.example', randomblob(16), CURRENT_TIMESTAMP)",
        "INSERT INTO domains (id, name, cluster_id, created_at)
         VALUES (x'01', 'auberge.example', x'00000000000000000000000000000001', CURRENT_TIMESTAMP)",
    ] {
        let error = sqlx::query(statement)
            .execute(pool)
            .await
            .expect_err("Expected a domain constraint violation");
        assert!(error.to_string().contains("constraint failed"), "{error}");
    }
    sqlx::query("DELETE FROM clusters WHERE id = x'00000000000000000000000000000001'")
        .execute(pool)
        .await?;
    let domains: i64 = sqlx::query_scalar("SELECT count(*) FROM domains")
        .fetch_one(pool)
        .await?;
    assert_eq!(domains, 0);

    Migrator::down(&database, Some(5)).await?;
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE type = 'table'
         AND name IN ('domains', 'public_hostnames')",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(tables, 0);
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn write_transaction_survives_a_concurrent_commit() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let database = open(&directory.path().join("k1ss.db")).await?;
    database
        .execute_unprepared("CREATE TABLE probe (value INTEGER NOT NULL)")
        .await?;
    let transaction = begin_write(&database).await?;
    transaction
        .execute_unprepared("SELECT count(*) FROM probe")
        .await?;
    // Another connection writes while the transaction is open.
    let other = database.clone();
    let concurrent = tokio::spawn(async move {
        other
            .execute_unprepared("INSERT INTO probe (value) VALUES (1)")
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    transaction
        .execute_unprepared("INSERT INTO probe (value) VALUES (2)")
        .await?;
    transaction.commit().await?;
    concurrent.await??;
    let rows = database
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Sqlite,
            "SELECT value FROM probe ORDER BY value",
        ))
        .await?;
    assert_eq!(rows.len(), 2);
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn public_hostname_migration_reserves_a_hostname_for_one_environment() -> Result<()> {
    use crate::database::migration::Migrator;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let existing = Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await?;
    Migrator::up(&existing, Some(28)).await?;
    existing
        .execute_unprepared(
            "INSERT INTO clusters (id, name, network_slot, version, created_at)
             VALUES (x'00000000000000000000000000000001', 'vaulnaire', 0, 'v1.35.11+k3s1',
                CURRENT_TIMESTAMP);
             INSERT INTO applications (id, generation, created_at)
             VALUES (x'00000000000000000000000000000002', 1, CURRENT_TIMESTAMP);
             INSERT INTO application_environments (id, application_id, cluster_id, namespace)
             VALUES (x'00000000000000000000000000000003', x'00000000000000000000000000000002',
                x'00000000000000000000000000000001', 'vaulnaire');
             INSERT INTO domains (id, name, cluster_id, created_at)
             VALUES (x'00000000000000000000000000000004', 'hotel-vaulnaire.example',
                x'00000000000000000000000000000001', CURRENT_TIMESTAMP);",
        )
        .await?;
    existing.close().await?;

    let database = open(&path).await?;
    let pool = database.get_sqlite_connection_pool();
    sqlx::query(
        "INSERT INTO public_hostnames (hostname, application_id, environment_id, domain_id)
         VALUES ('app.hotel-vaulnaire.example', x'00000000000000000000000000000002',
            x'00000000000000000000000000000003', x'00000000000000000000000000000004')",
    )
    .execute(pool)
    .await?;
    let status: String = sqlx::query_scalar("SELECT status FROM public_hostnames")
        .fetch_one(pool)
        .await?;
    assert_eq!(status, "pending");
    for statement in [
        // A hostname belongs to one environment.
        "INSERT INTO public_hostnames (hostname, application_id, environment_id)
         VALUES ('app.hotel-vaulnaire.example', x'00000000000000000000000000000002',
            x'00000000000000000000000000000003')",
        "INSERT INTO public_hostnames (hostname, application_id, environment_id)
         VALUES ('App.example', x'00000000000000000000000000000002',
            x'00000000000000000000000000000003')",
        "INSERT INTO public_hostnames (hostname, application_id, environment_id, status)
         VALUES ('www.example', x'00000000000000000000000000000002',
            x'00000000000000000000000000000003', 'active')",
        "INSERT INTO public_hostnames (hostname, application_id, environment_id)
         VALUES ('www.example', x'00000000000000000000000000000002', randomblob(16))",
        // A domain in use cannot go.
        "DELETE FROM domains",
    ] {
        let error = sqlx::query(statement)
            .execute(pool)
            .await
            .expect_err("Expected a public hostname constraint violation");
        assert!(error.to_string().contains("constraint failed"), "{error}");
    }
    sqlx::query("DELETE FROM application_environments")
        .execute(pool)
        .await?;
    let hostnames: i64 = sqlx::query_scalar("SELECT count(*) FROM public_hostnames")
        .fetch_one(pool)
        .await?;
    assert_eq!(hostnames, 0);

    Migrator::down(&database, Some(4)).await?;
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'public_hostnames'",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(tables, 0);
    database.close().await?;
    Ok(())
}

#[tokio::test]
async fn route_state_migrations_upgrade_and_roll_back() -> Result<()> {
    use crate::database::migration::Migrator;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let existing = Database::connect(format!("sqlite://{}?mode=rwc", path.display())).await?;
    Migrator::up(&existing, Some(29)).await?;
    existing
        .execute_unprepared(
            "INSERT INTO clusters (id, name, network_slot, version, created_at)
             VALUES (x'00000000000000000000000000000001', 'vaulnaire', 0, 'v1.35.11+k3s1',
                CURRENT_TIMESTAMP);
             INSERT INTO applications (id, generation, created_at)
             VALUES (x'00000000000000000000000000000002', 1, CURRENT_TIMESTAMP);
             INSERT INTO application_environments (id, application_id, cluster_id, namespace)
             VALUES (x'00000000000000000000000000000003', x'00000000000000000000000000000002',
                x'00000000000000000000000000000001', 'vaulnaire');
             INSERT INTO domains (id, name, cluster_id, status, checked_at, created_at)
             VALUES (x'00000000000000000000000000000004', 'hotel-vaulnaire.example',
                x'00000000000000000000000000000001', 'verified', '2026-12-22T10:00:00Z',
                CURRENT_TIMESTAMP),
                (x'00000000000000000000000000000005', 'auberge-de-marnegrise.example',
                x'00000000000000000000000000000001', 'error', '2026-12-22T10:00:00Z',
                CURRENT_TIMESTAMP);
             INSERT INTO public_hostnames
                (hostname, application_id, environment_id, status, checked_at)
             VALUES ('www.hotel-vaulnaire.example', x'00000000000000000000000000000002',
                x'00000000000000000000000000000003', 'verified', '2026-12-22T10:00:00Z');",
        )
        .await?;
    existing.close().await?;

    let database = open(&path).await?;
    let pool = database.get_sqlite_connection_pool();
    // A name verified before the column existed counts from its last check.
    let verified: Vec<Option<String>> =
        sqlx::query_scalar("SELECT verified_at FROM domains ORDER BY name")
            .fetch_all(pool)
            .await?;
    assert_eq!(verified, [None, Some("2026-12-22T10:00:00Z".to_owned())]);
    let verified: Option<String> = sqlx::query_scalar("SELECT verified_at FROM public_hostnames")
        .fetch_one(pool)
        .await?;
    assert_eq!(verified.as_deref(), Some("2026-12-22T10:00:00Z"));
    sqlx::query(
        "INSERT INTO public_route_probes (route_id, environment_id, reachable, checked_at)
         VALUES (randomblob(16), x'00000000000000000000000000000003', 1, CURRENT_TIMESTAMP)",
    )
    .execute(pool)
    .await?;
    for statement in [
        "UPDATE clusters SET certificates = 'not json'",
        "INSERT INTO public_route_probes (route_id, environment_id, reachable, checked_at)
         VALUES (randomblob(16), x'00000000000000000000000000000003', 2, CURRENT_TIMESTAMP)",
        "INSERT INTO public_route_probes (route_id, environment_id, reachable, checked_at)
         VALUES (randomblob(16), randomblob(16), 1, CURRENT_TIMESTAMP)",
    ] {
        let error = sqlx::query(statement)
            .execute(pool)
            .await
            .expect_err("Expected a route state constraint violation");
        assert!(error.to_string().contains("constraint failed"), "{error}");
    }
    sqlx::query("DELETE FROM application_environments")
        .execute(pool)
        .await?;
    let probes: i64 = sqlx::query_scalar("SELECT count(*) FROM public_route_probes")
        .fetch_one(pool)
        .await?;
    assert_eq!(probes, 0, "probes go with their environment");

    Migrator::down(&database, Some(3)).await?;
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM sqlite_schema WHERE name = 'public_route_probes')
            + (SELECT count(*) FROM pragma_table_info('clusters') WHERE name = 'certificates')
            + (SELECT count(*) FROM pragma_table_info('application_deployment_operations')
                WHERE name = 'public_routes')
            + (SELECT count(*) FROM pragma_table_info('domains') WHERE name = 'verified_at')
            + (SELECT count(*) FROM pragma_table_info('public_hostnames')
                WHERE name = 'verified_at')",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(left, 0);
    database.close().await?;
    Ok(())
}

#[test]
fn backup_copies_a_live_database_and_replaces_an_older_copy() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let target = directory.path().join("database-0.1.0.sqlite");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let notes = |database: &DatabaseConnection, sql: &'static str| {
        runtime
            .block_on(database.execute_unprepared(sql))
            .map(|_| ())
    };
    let count = |file: &Path| -> Result<i64> {
        runtime.block_on(async {
            let copy = Database::connect(format!("sqlite://{}?mode=ro", file.display())).await?;
            let row = copy
                .query_one_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    "SELECT count(*) AS notes FROM notes",
                ))
                .await?
                .context("no row")?;
            let notes: i64 = row.try_get("", "notes")?;
            copy.close().await?;
            Ok(notes)
        })
    };

    // The service keeps its connections open, with writes still in the WAL.
    let live = runtime.block_on(open(&path))?;
    notes(&live, "CREATE TABLE notes (text TEXT NOT NULL)")?;
    notes(&live, "INSERT INTO notes VALUES ('Hôtel Brumelonde & Spa')")?;
    backup(&path, &target)?;
    assert_eq!(count(&target)?, 1);
    assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o7777, 0o600);

    notes(&live, "INSERT INTO notes VALUES ('Auberge de Marnegrise')")?;
    backup(&path, &target)?;
    assert_eq!(count(&target)?, 2);
    assert!(!target.with_extension("partial").exists());

    // The copy is not migrated and the live database still works.
    notes(&live, "INSERT INTO notes VALUES ('Hôtel Vaulnaire')")?;
    runtime.block_on(live.close())?;
    assert_eq!(count(&path)?, 3);
    assert!(backup(&directory.path().join("missing.db"), &target).is_err());
    assert_eq!(count(&target)?, 2);
    Ok(())
}

#[test]
fn backup_follows_no_link_in_the_state_directory() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("k1ss.db");
    let witness = directory.path().join("shadow");
    fs::write(&witness, "root only")?;
    fs::set_permissions(&witness, fs::Permissions::from_mode(0o600))?;
    let linked_witness = directory.path().join("libexec-k1ss");
    fs::write(&linked_witness, "binary")?;
    let before = fs::metadata(&witness)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            open(&path)
                .await?
                .close()
                .await
                .map_err(anyhow::Error::from)
        })?;

    // A -wal planted as a symlink and a -shm hard-linked elsewhere are left alone.
    let wal = directory.path().join("k1ss.db-wal");
    let shm = directory.path().join("k1ss.db-shm");
    for file in [&wal, &shm] {
        if let Err(error) = fs::remove_file(file)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    std::os::unix::fs::symlink(&witness, &wal)?;
    fs::hard_link(&linked_witness, &shm)?;
    assert_eq!(keep_owner(&path)?, [wal.clone(), shm.clone()]);
    let after = fs::metadata(&witness)?;
    assert_eq!(
        (after.uid(), after.gid(), after.mode(), after.nlink()),
        (before.uid(), before.gid(), before.mode(), 1)
    );
    assert!(fs::symlink_metadata(&wal)?.file_type().is_symlink());

    // Regular single-link files are kept, and a database that is a link is refused.
    fs::remove_file(&wal)?;
    fs::remove_file(&shm)?;
    fs::write(&wal, "")?;
    assert!(keep_owner(&path)?.is_empty());
    let linked = directory.path().join("linked.db");
    std::os::unix::fs::symlink(&path, &linked)?;
    assert!(keep_owner(&linked).is_err());
    assert!(backup(&linked, &directory.path().join("copy.sqlite")).is_err());
    assert!(!directory.path().join("copy.sqlite").exists());
    Ok(())
}
