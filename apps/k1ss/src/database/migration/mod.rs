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

mod m20261206_000018_create_applications;

mod m20261206_000019_create_application_deployments;

mod m20261206_000020_create_application_secrets;

mod m20261206_000021_record_environment_suspension;

mod m20261206_000022_create_application_builds;

mod m20261206_000023_record_application_layout;
mod m20261209_000024_record_node_public_addresses;
mod m20261209_000025_add_node_application_placement;
mod m20261216_000026_extend_application_builds;
mod m20261216_000027_create_build_settings;
mod m20261222_000028_create_domains;
mod m20261222_000029_create_public_hostnames;
mod m20261222_000030_record_public_route_state;
mod m20261222_000031_record_last_verification;
mod m20261223_000032_record_agent_versions;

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
            Box::new(m20261206_000018_create_applications::Migration),
            Box::new(m20261206_000019_create_application_deployments::Migration),
            Box::new(m20261206_000020_create_application_secrets::Migration),
            Box::new(m20261206_000021_record_environment_suspension::Migration),
            Box::new(m20261206_000022_create_application_builds::Migration),
            Box::new(m20261206_000023_record_application_layout::Migration),
            Box::new(m20261209_000024_record_node_public_addresses::Migration),
            Box::new(m20261209_000025_add_node_application_placement::Migration),
            Box::new(m20261216_000026_extend_application_builds::Migration),
            Box::new(m20261216_000027_create_build_settings::Migration),
            Box::new(m20261222_000028_create_domains::Migration),
            Box::new(m20261222_000029_create_public_hostnames::Migration),
            Box::new(m20261222_000030_record_public_route_state::Migration),
            Box::new(m20261222_000031_record_last_verification::Migration),
            Box::new(m20261223_000032_record_agent_versions::Migration),
        ]
    }
}
