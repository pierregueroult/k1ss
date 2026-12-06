mod m20261205_000001_create_settings;
mod m20261205_000002_create_auth_tables;
mod m20261205_000003_drop_settings;
mod m20261205_000004_add_user_role;
mod m20261205_000005_create_fleet_tables;
mod m20261205_000006_create_enrollment_tables;
mod m20261205_000007_update_node_roles;
mod m20261206_000008_create_metric_samples;
mod m20261206_000009_create_repository_tokens;
mod m20261206_000010_create_clusters;
mod m20261206_000011_record_cluster_observation;
mod m20261206_000012_record_cluster_inventory;
mod m20261206_000013_create_namespace_operations;
mod m20261206_000014_create_worker_removals;
mod m20261206_000015_allow_ephemeral_worker_eviction;

mod m20261206_000016_worker_maintenance_action;

mod m20261206_000017_record_cluster_deletion;

use sea_orm_migration::prelude::*;

pub(super) struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261205_000001_create_settings::Migration),
            Box::new(m20261205_000002_create_auth_tables::Migration),
            Box::new(m20261205_000003_drop_settings::Migration),
            Box::new(m20261205_000004_add_user_role::Migration),
            Box::new(m20261205_000005_create_fleet_tables::Migration),
            Box::new(m20261205_000006_create_enrollment_tables::Migration),
            Box::new(m20261205_000007_update_node_roles::Migration),
            Box::new(m20261206_000008_create_metric_samples::Migration),
            Box::new(m20261206_000009_create_repository_tokens::Migration),
            Box::new(m20261206_000010_create_clusters::Migration),
            Box::new(m20261206_000011_record_cluster_observation::Migration),
            Box::new(m20261206_000012_record_cluster_inventory::Migration),
            Box::new(m20261206_000013_create_namespace_operations::Migration),
            Box::new(m20261206_000014_create_worker_removals::Migration),
            Box::new(m20261206_000015_allow_ephemeral_worker_eviction::Migration),
            Box::new(m20261206_000016_worker_maintenance_action::Migration),
            Box::new(m20261206_000017_record_cluster_deletion::Migration),
        ]
    }
}
