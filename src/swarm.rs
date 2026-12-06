//! Docker Swarm on a remote server: the server becomes a Swarm manager,
//! other machines join it as workers, and components that can run
//! anywhere deploy as Swarm services with several replicas. Everything
//! else keeps running as a container on the manager.

use loco_rs::{Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, DatabaseConnection, EntityTrait,
};

use crate::{
    advanced::Advanced,
    deploy::{Deps, NETWORK},
    engine::SwarmState,
    models::{
        _entities::{app_groups, apps},
        apps::Role,
        servers,
    },
};

/// The most replicas a component may ask for.
pub const MAX_REPLICAS: i32 = 20;

/// Built on the manager by a Git deploy: worker nodes cannot pull it.
#[must_use]
pub fn built_here(image: &str) -> bool {
    image.starts_with("roolify/")
}

/// Why a component on a Swarm server stays a container on the manager, or
/// `None` when it runs as a Swarm service. `binds`: it has volumes or
/// config files, which live on one node's disk.
#[must_use]
pub fn container_reason(
    app: &apps::Model,
    built_here: bool,
    binds: bool,
    advanced: &Advanced,
) -> Option<&'static str> {
    if app.kind == "compose" {
        return Some("Compose runs on the manager.");
    }
    if crate::models::databases::find(&app.kind).is_some() {
        return Some("A database keeps its volume on the manager.");
    }
    if app.role() == Role::Job {
        return Some("A job runs once, on the manager.");
    }
    if built_here {
        return Some("Its image is built on the manager, so worker nodes cannot pull it.");
    }
    if binds || !advanced.host_files.is_empty() {
        return Some("Its volumes and config files live on the manager's disk.");
    }
    if !advanced.ports.is_empty() {
        return Some("Its published ports bind the manager's ports.");
    }
    if app.one_at_a_time {
        return Some("One at a time keeps it to a single container.");
    }
    if advanced.shm_size.is_some()
        || !advanced.tmpfs.is_empty()
        || !advanced.security_opt.is_empty()
        || !advanced.extra_hosts.is_empty()
    {
        return Some(
            "Its Advanced settings use shm_size, tmpfs, security_opt or extra_hosts, \
             which a Swarm service does not take.",
        );
    }
    None
}

/// Whether the App `group_id` runs on a Swarm manager.
///
/// # Errors
/// Database failure.
pub async fn group_on_swarm(db: &DatabaseConnection, group_id: i64) -> Result<bool> {
    let Some(server) = app_groups::Entity::find_by_id(group_id)
        .one(db)
        .await?
        .and_then(|g| g.server_id)
    else {
        return Ok(false);
    };
    Ok(servers::Entity::find_by_id(server)
        .one(db)
        .await?
        .is_some_and(|s| s.swarm))
}

/// `container_reason` for a saved component, as its next deploy decides.
///
/// # Errors
/// Database failure.
pub async fn reason_for(
    db: &DatabaseConnection,
    app: &apps::Model,
) -> Result<Option<&'static str>> {
    let built = app.is_git()
        || match app.image_from {
            Some(src) => apps::Entity::find_by_id(src)
                .one(db)
                .await?
                .is_some_and(|s| s.is_git()),
            None => false,
        };
    let binds = !crate::models::app_volumes::for_app(db, app.id)
        .await?
        .is_empty()
        || !crate::models::component_files::for_app(db, app.id)
            .await?
            .is_empty();
    // A block that does not parse fails the deploy anyway.
    let advanced =
        crate::advanced::parse(app.advanced.as_deref().unwrap_or_default()).unwrap_or_default();
    Ok(container_reason(app, built, binds, &advanced))
}

/// The command a worker node runs to join.
#[must_use]
pub fn join_command(s: &SwarmState) -> String {
    format!("docker swarm join --token {} {}", s.token, s.addr)
}

/// Make `server` a Swarm manager, from the panel's `deps`. Refused while
/// anything uses the server: the networks its containers sit on were made
/// as bridges, which services cannot join. Caddy and the shared network
/// are rebuilt, the network as an overlay; the server is marked Swarm only
/// once Caddy is back.
///
/// # Errors
/// The server is in use (the message says by what), is saved by host
/// name, cannot be reached, or Docker refuses.
pub async fn turn_on(deps: &Deps, server: &servers::Model) -> Result<()> {
    let users = servers::users_of(&deps.db, server.id).await?;
    if !users.is_empty() {
        return Err(Error::BadRequest(format!(
            "Turn on Swarm before the server runs any App. It runs: {}.",
            users.join(", ")
        )));
    }
    // Docker advertises an address or an interface, never a host name.
    if server.host.parse::<std::net::IpAddr>().is_err() {
        return Err(Error::BadRequest(format!(
            "Swarm needs the server saved by its IP address, not {}: \
             add it again with its IP.",
            server.host
        )));
    }
    let swarm = servers::Model {
        swarm: true,
        ..server.clone()
    };
    let on = deps.on(Some(swarm)).await?;
    on.engine.swarm_init(&server.host).await?;
    // Nothing else is on them: no App uses the server.
    on.engine.remove(crate::boot::CADDY_NAME).await?;
    on.engine.remove_network(NETWORK).await?;
    // Leftover App networks from earlier Apps are bridges services cannot
    // join; the overlay comes with the next deploy.
    on.engine
        .remove_unused_networks(crate::models::groups::NETWORK_PREFIX)
        .await?;
    crate::boot::ensure_remote_runtime(&on).await.map_err(|e| {
        Error::string(&format!(
            "Swarm is on, but Caddy did not come back: {e}. Turn on Swarm again."
        ))
    })?;
    servers::ActiveModel {
        id: Unchanged(server.id),
        swarm: Set(true),
        ..Default::default()
    }
    .update(&deps.db)
    .await?;
    Ok(())
}
