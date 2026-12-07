// sea-orm writes `pub enum Relation {}` for tables with no relations, and
// `cargo loco db entities` rewrites these files, so the allow lives here.
// `unknown_lints` keeps toolchains older than the `empty_enums` lint quiet.
#[allow(unknown_lints, clippy::empty_enums)]
pub mod _entities;
pub mod api_tokens;
pub mod app_volumes;
pub mod apps;
pub mod audit_events;
pub mod component_files;
pub mod databases;
pub mod deployment_logs;
pub mod deployments;
pub mod env_vars;
pub mod environments;
pub mod groups;
pub mod invites;
pub mod panel_secrets;
pub mod servers;
pub mod terminal_sessions;
pub mod users;

/// A rejected form field, with a message safe to show the admin.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct FieldError(pub &'static str);
pub mod projects;
pub mod two_factors;
