#![allow(elided_lifetimes_in_paths)]
#![allow(clippy::wildcard_imports)]
pub use sea_orm_migration::prelude::*;
mod m20220101_000001_users;

mod m20261202_003527_apps;
mod m20261202_003606_env_vars;
mod m20261202_003646_deployments;
mod m20261202_003726_deployment_logs;
mod m20261202_040350_projects;
mod m20261203_000001_git_source;
mod m20261203_000002_data;
mod m20261203_000003_backups;
mod m20261204_000001_ops;
mod m20261205_000001_api_tokens;
mod m20261206_000001_registries;
mod m20261207_000001_app_groups;
mod m20261208_000001_component_advanced;
mod m20261210_000001_job_schedule;
mod m20261210_000002_previews;
mod m20261210_000003_members_roles;
mod m20261210_000004_two_factor;
mod m20261210_000005_terminal_sessions;
mod m20261210_000006_environments;
mod m20261210_000007_routing_options;
mod m20261210_000008_api_token_role;
mod m20261210_000010_deploy_controls;
mod m20261211_000001_servers;
mod m20261211_000002_swarm;
mod m20261211_000003_build_server;
mod m20261211_000005_log_drains;
mod m20261211_000008_cloudflare_tunnel;
mod m20261211_000009_public_db_port;
mod m20261211_000099_previews_admin;
mod m20261212_000009_public_port_per_server;
mod m20261213_000003_health_alerts;
mod m20261213_000004_build_settings;
mod m20261213_000005_domains;
mod m20261213_000006_backup_encryption;
mod m20261214_000001_dump_imports;
mod m20261214_000003_restore_drills;
mod m20261214_000003_restore_drills_skips;
mod m20261214_000006_audit_log;
mod m20261214_000006_scoped_access;
mod m20261221_000001_import_origins;
mod m20261228_000001_proxy_handoff;
mod m20261228_000003_migration_copies;
mod m20261229_000001_proxy_handoff_server;
mod m20261229_000002_adopted_containers;
mod m20261230_000001_service_server;
mod m20261230_000002_compose_applied;
pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20220101_000001_users::Migration),
            Box::new(m20261202_003527_apps::Migration),
            Box::new(m20261202_003606_env_vars::Migration),
            Box::new(m20261202_003646_deployments::Migration),
            Box::new(m20261202_003726_deployment_logs::Migration),
            Box::new(m20261202_040350_projects::Migration),
            Box::new(m20261203_000001_git_source::Migration),
            Box::new(m20261203_000002_data::Migration),
            Box::new(m20261203_000003_backups::Migration),
            Box::new(m20261204_000001_ops::Migration),
            Box::new(m20261205_000001_api_tokens::Migration),
            Box::new(m20261206_000001_registries::Migration),
            Box::new(m20261207_000001_app_groups::Migration),
            Box::new(m20261208_000001_component_advanced::Migration),
            Box::new(m20261210_000001_job_schedule::Migration),
            Box::new(m20261210_000002_previews::Migration),
            Box::new(m20261210_000003_members_roles::Migration),
            Box::new(m20261210_000004_two_factor::Migration),
            Box::new(m20261210_000005_terminal_sessions::Migration),
            Box::new(m20261210_000006_environments::Migration),
            Box::new(m20261210_000007_routing_options::Migration),
            Box::new(m20261210_000008_api_token_role::Migration),
            Box::new(m20261210_000010_deploy_controls::Migration),
            Box::new(m20261211_000001_servers::Migration),
            Box::new(m20261211_000002_swarm::Migration),
            Box::new(m20261211_000003_build_server::Migration),
            Box::new(m20261211_000005_log_drains::Migration),
            Box::new(m20261211_000008_cloudflare_tunnel::Migration),
            Box::new(m20261211_000009_public_db_port::Migration),
            Box::new(m20261211_000099_previews_admin::Migration),
            Box::new(m20261212_000009_public_port_per_server::Migration),
            Box::new(m20261213_000003_health_alerts::Migration),
            Box::new(m20261213_000004_build_settings::Migration),
            Box::new(m20261213_000005_domains::Migration),
            Box::new(m20261213_000006_backup_encryption::Migration),
            Box::new(m20261214_000001_dump_imports::Migration),
            Box::new(m20261214_000003_restore_drills::Migration),
            Box::new(m20261214_000003_restore_drills_skips::Migration),
            Box::new(m20261214_000006_audit_log::Migration),
            Box::new(m20261214_000006_scoped_access::Migration),
            Box::new(m20261221_000001_import_origins::Migration),
            Box::new(m20261228_000001_proxy_handoff::Migration),
            Box::new(m20261228_000003_migration_copies::Migration),
            Box::new(m20261229_000001_proxy_handoff_server::Migration),
            Box::new(m20261229_000002_adopted_containers::Migration),
            Box::new(m20261230_000001_service_server::Migration),
            Box::new(m20261230_000002_compose_applied::Migration),
            // inject-above (do not remove this comment)
        ]
    }
}
