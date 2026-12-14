pub mod alerts;
pub mod api;
pub mod apps;
pub mod audit;
pub mod backups;
pub mod databases;
pub mod deployments;
pub mod disk;
pub mod dump_import;
pub mod groups;
pub mod hooks;
pub mod import;
pub mod leftovers;
pub mod log_drains;
pub mod mcp;
pub mod members;
pub mod projects;
pub mod proxy;
pub mod registries;
pub mod runtime;
pub mod servers;
pub mod services;
pub mod session;
pub mod settings;
pub mod sso;
pub mod swarm;
pub mod terminal;
pub mod two_factor;
pub mod update;

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;

/// Navigate the browser to `to`. An htmx request gets `HX-Redirect`, since
/// htmx 4 would swap a followed 303 into the page instead of navigating.
///
/// # Errors
/// Never in practice; mirrors `format::redirect`.
pub fn navigate(headers: &HeaderMap, to: &str) -> Result<Response> {
    if headers.contains_key("hx-request") {
        Ok((StatusCode::OK, [("hx-redirect", to)]).into_response())
    } else {
        format::redirect(to)
    }
}
