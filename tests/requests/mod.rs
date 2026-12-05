mod api;
mod apps;
mod build_server;
mod cli;
mod deployments;
mod environments;
/// The fakes shared with the other test binaries.
#[path = "../support/mod.rs"]
mod fakes;
mod groups;
mod members;
mod ops;
mod previews;
mod projects;
mod registries;
mod routing;
mod servers;
mod services;
mod session;
mod settings;
mod shell;
mod support;
mod terminal;
mod two_factor;
