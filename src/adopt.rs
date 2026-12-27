//! Adopt a running database container in place: a PostgreSQL or Redis
//! container Roolify did not create (Coolify's, say) becomes a database
//! component bound to that very container. Nothing restarts and no data is
//! copied, so a streaming standby keeps replicating and the container keeps
//! its networks. The component's live deployment names the container, so
//! status, logs, the terminal and backups find it the usual way. A deploy
//! would recreate it from Roolify's own volume, so deploys are refused until
//! an Admin releases it.

use std::collections::HashSet;

use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    TransactionTrait,
};
use serde::Serialize;

use crate::{
    deploy::{Deps, NETWORK},
    import::{Make, Outcome, Plan, Source, Status as Made},
    models::{
        _entities::{apps, deployments, env_vars},
        databases,
        deployments::Status,
        groups, servers,
    },
    secrets::SecretKey,
};

/// The engines that can be adopted.
const ENGINES: [&str; 2] = ["postgres", "redis"];

/// Variables read from the container once, as the official images set them.
const KEPT: [&str; 4] = [
    "POSTGRES_PASSWORD",
    "POSTGRES_USER",
    "POSTGRES_DB",
    "REDIS_PASSWORD",
];

/// A database container Roolify does not manage.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Candidate {
    pub container: String,
    /// postgres or redis.
    pub engine: String,
    /// The image tag, `latest` when it has none.
    pub version: String,
    /// Volume names (or host paths) it mounts.
    pub volumes: Vec<String>,
    pub networks: Vec<String>,
}

/// Why a deploy of an adopted component is refused.
#[must_use]
pub fn refusal(container: &str) -> String {
    format!(
        "This database runs in the adopted container {container}: a deploy would recreate it from Roolify's own empty volume and leave its data behind. Release it on its Overview first."
    )
}

/// `(server id, container, component id)` of every adopted container; the
/// server is the one it was adopted on (`None`: this server).
///
/// # Errors
/// Database failure.
pub async fn adopted(
    db: &DatabaseConnection,
) -> std::result::Result<Vec<(Option<i64>, String, i64)>, sea_orm::DbErr> {
    Ok(apps::Entity::find()
        .filter(apps::Column::AdoptedContainer.is_not_null())
        .all(db)
        .await?
        .into_iter()
        .map(|a| {
            (
                a.adopted_server_id,
                a.adopted_container.unwrap_or_default(),
                a.id,
            )
        })
        .collect())
}

async fn server(ctx: &AppContext, id: Option<i64>) -> Result<Option<servers::Model>> {
    match id {
        None => Ok(None),
        Some(id) => servers::Entity::find_by_id(id)
            .one(&ctx.db)
            .await?
            .map(Some)
            .ok_or_else(|| Error::BadRequest("No such server.".into())),
    }
}

/// The names in an inspect record's `HostConfig.Binds` and `Mounts`, and
/// its networks.
fn volumes_networks(record: &serde_json::Value) -> (Vec<String>, Vec<String>) {
    let mut volumes: Vec<String> = record["HostConfig"]["Binds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b.as_str()?.split(':').next().map(String::from))
        .collect();
    volumes.extend(
        record["HostConfig"]["Mounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["Source"].as_str().map(String::from)),
    );
    let mut networks: Vec<String> = record["NetworkingConfig"]["EndpointsConfig"]
        .as_object()
        .map(|n| n.keys().cloned().collect())
        .unwrap_or_default();
    networks.sort();
    (volumes, networks)
}

/// The named volume an inspect record mounts at `path`, if any (a bind of
/// a host directory is not one).
#[must_use]
pub fn data_volume(record: &serde_json::Value, path: &str) -> Option<String> {
    let binds = record["HostConfig"]["Binds"]
        .as_array()
        .into_iter()
        .flatten();
    for b in binds.filter_map(|b| b.as_str()) {
        let mut f = b.split(':');
        if let (Some(src), Some(dst)) = (f.next(), f.next()) {
            if dst == path && !src.starts_with('/') {
                return Some(src.to_string());
            }
        }
    }
    record["HostConfig"]["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["Target"] == path && m["Type"] == "volume")
        .and_then(|m| m["Source"].as_str().map(String::from))
}

/// The kept variables of an inspect record's `Env`, as (name, value).
fn kept_env(record: &serde_json::Value) -> Vec<(String, String)> {
    record["Env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str()?.split_once('='))
        .filter(|(k, v)| KEPT.contains(k) && !v.is_empty())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The running Postgres and Redis containers on `server_id` (this server
/// for `None`) that Roolify does not manage and has not adopted.
///
/// # Errors
/// No such server, it cannot be reached, or Docker fails.
pub async fn candidates(ctx: &AppContext, server_id: Option<i64>) -> Result<Vec<Candidate>> {
    let s = server(ctx, server_id).await?;
    let dumper = crate::backup::dumper_on(ctx, s.as_ref()).await?;
    let deps = Deps::from_ctx(ctx)?.on(s).await?;
    let taken: HashSet<String> = adopted(&ctx.db)
        .await?
        .into_iter()
        .filter(|(srv, _, _)| *srv == server_id)
        .map(|(_, c, _)| c)
        .collect();
    let mut found = Vec::new();
    for (name, image) in dumper.foreign().await? {
        let Some((engine, version)) = crate::import::copy::engine_of(&image) else {
            continue;
        };
        if !ENGINES.contains(&engine) || taken.contains(&name) || !valid_name(&name) {
            continue;
        }
        let Some(record) = deps.engine.create_record(&name).await? else {
            continue;
        };
        let (volumes, networks) = volumes_networks(&record);
        found.push(Candidate {
            container: name,
            engine: engine.into(),
            version,
            volumes,
            networks,
        });
    }
    found.sort_by(|a, b| a.container.cmp(&b.container));
    Ok(found)
}

/// Whether `name` is a Docker container name.
fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Bind a new database component of App `group`, called `name` there
/// (empty: after the container), to the running `container` on `server_id`.
/// Its credentials are read from the container's environment once and
/// stored sealed. The container joins Roolify's network under the slug and
/// the App's under its name, so services reach it; it keeps its own networks and is not restarted.
/// The inner `Err` says why not.
///
/// # Errors
/// Database, Docker or server failure.
pub async fn adopt(
    ctx: &AppContext,
    server_id: Option<i64>,
    container: &str,
    group: &groups::Model,
    name: &str,
) -> Result<std::result::Result<apps::Model, String>> {
    // One adoption at a time, so two cannot bind the same container.
    let _turn = TURN.lock().await;
    let found = candidates(ctx, server_id).await?;
    let Some(c) = found.iter().find(|c| c.container == container) else {
        return Ok(Err(format!(
            "{container} is not a running PostgreSQL or Redis container Roolify can adopt there."
        )));
    };
    let members = groups::components(&ctx.db, group.id).await?;
    // An App with nothing in it yet moves to the container's server below.
    if group.server_id != server_id && !members.is_empty() {
        return Ok(Err(format!(
            "App {} runs on another server than {container}. Pick or create an App for that server.",
            group.slug
        )));
    }
    let deps = Deps::from_ctx(ctx)?
        .on(server(ctx, server_id).await?)
        .await?;
    let record = deps
        .engine
        .create_record(container)
        .await?
        .ok_or_else(|| Error::string("the container is gone"))?;
    let image = record["Image"].as_str().unwrap_or_default().to_string();
    let kind = databases::find(&c.engine).ok_or_else(|| Error::string("unknown engine"))?;
    let name = match name.trim() {
        "" => match crate::import::slugify(container, 40) {
            base if base.is_empty() => kind.kind.to_string(),
            base => base,
        },
        n => n.to_string(),
    };
    let slug = groups::component_slug(&group.slug, &name);
    if let Err(e) = crate::models::apps::validate_slug(&slug) {
        return Ok(Err(format!("{slug}: {e}")));
    }
    if members.iter().any(|c| c.name.as_deref() == Some(&name)) {
        return Ok(Err(format!("{name} is already used in this App.")));
    }
    if crate::models::apps::Model::slug_taken(&ctx.db, &slug, None).await? {
        return Ok(Err(format!("{slug} is already taken.")));
    }
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    // All or nothing: a refused placement leaves no half-adopted component.
    let txn = ctx.db.begin().await?;
    let app = apps::ActiveModel {
        slug: Set(slug.clone()),
        name: Set(Some(name.clone())),
        group_id: Set(Some(group.id)),
        kind: Set(kind.kind.to_string()),
        image: Set(image.clone()),
        port: Set(i64::from(kind.port)),
        project_id: Set(group.project_id),
        adopted_container: Set(Some(container.to_string())),
        adopted_server_id: Set(server_id),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    for (k, value) in kept_env(&record) {
        env_vars::ActiveModel {
            app_id: Set(app.id),
            key: Set(k),
            value_sealed: Set(key.seal(&value)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    let app = apps::Entity::find_by_id(app.id)
        .one(&txn)
        .await?
        .ok_or(Error::NotFound)?;
    if let Err(why) = servers::place_app(&txn, group, server_id).await? {
        txn.rollback().await?;
        return Ok(Err(why));
    }
    let now = chrono::Utc::now();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set(Status::Succeeded.as_str().into()),
        image: Set(image),
        source: Set("adopt".into()),
        container_name: Set(Some(container.to_string())),
        finished_at: Set(Some(now.into())),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    let mut row: apps::ActiveModel = app.into();
    row.current_deployment_id = Set(Some(d.id));
    let app = row.update(&txn).await?;
    txn.commit().await?;
    // Reachable by name from Apps; connecting does not restart it.
    if let Err(e) = async {
        deps.engine.ensure_network(NETWORK).await?;
        deps.engine
            .connect(container, NETWORK, std::slice::from_ref(&slug))
            .await?;
        let own = groups::network(group.id);
        deps.engine.ensure_network(&own).await?;
        deps.engine
            .connect(container, &own, std::slice::from_ref(&name))
            .await
    }
    .await
    {
        tracing::warn!(error = %e, container, "could not join an adopted container to Roolify's network");
    }
    Ok(Ok(app))
}

/// Release an adopted component: it becomes an ordinary database component
/// whose next deploy recreates the container from Roolify's own volume.
///
/// # Errors
/// Database failure.
pub async fn release(db: &DatabaseConnection, app: apps::Model) -> Result<apps::Model> {
    let mut row: apps::ActiveModel = app.into();
    row.adopted_container = Set(None);
    row.adopted_server_id = Set(None);
    Ok(row.update(db).await?)
}

/// The databases of a Coolify import whose container (named after their
/// uuid) runs on this server or one Roolify manages, by key, with where.
/// A server that cannot be reached offers nothing.
pub async fn adoptable(ctx: &AppContext, plan: &Plan) -> Vec<(String, Option<i64>)> {
    if plan.source != Source::Coolify {
        return Vec::new();
    }
    let mut at: Vec<Option<i64>> = vec![None];
    match servers::all(&ctx.db).await {
        Ok(all) => at.extend(all.into_iter().map(|s| Some(s.id))),
        Err(e) => tracing::warn!(error = %e, "could not list servers to adopt from"),
    }
    let mut out = Vec::new();
    for server in at {
        let found = match candidates(ctx, server).await {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, ?server, "could not list containers to adopt");
                continue;
            }
        };
        for i in &plan.items {
            if matches!(i.make, Make::Database { .. })
                && i.imported.is_none()
                && found.iter().any(|c| c.container == i.key)
            {
                out.push((i.key.clone(), server));
            }
        }
    }
    out
}

/// Adopt the ticked databases of an import instead of making new ones:
/// each is remembered like an imported item and written to the audit log.
///
/// # Errors
/// Database failure.
pub async fn import_items(
    ctx: &AppContext,
    plan: &Plan,
    ticked: &[String],
) -> Result<Vec<Outcome>> {
    let offered = adoptable(ctx, plan).await;
    let mut outcomes = Vec::new();
    for item in &plan.items {
        let Some((_, server)) = offered.iter().find(|(k, _)| *k == item.key) else {
            continue;
        };
        if !ticked.contains(&item.key) {
            continue;
        }
        let mut o = Outcome {
            key: item.key.clone(),
            name: item.name.clone(),
            status: Made::Failed,
            slug: None,
            problem: None,
        };
        let (group, fresh) = match crate::import::home(ctx, item, *server).await? {
            Ok(found) => found,
            Err(why) => {
                o.problem = Some(why);
                outcomes.push(o);
                continue;
            }
        };
        let adopted = adopt(ctx, *server, &item.key, &group, &item.slug).await;
        if fresh && !matches!(adopted, Ok(Ok(_))) {
            groups::delete_if_empty(&ctx.db, group.id).await?;
        }
        match adopted {
            Ok(Ok(app)) => {
                if let Err(e) = crate::import::remember(&ctx.db, plan, item, app.id).await {
                    tracing::error!(error = %e, item = item.key, "could not record an adoption");
                }
                crate::controllers::audit::also(
                    &ctx.db,
                    &format!("adopt database from {}", plan.source.as_str()),
                    &app.slug,
                )
                .await;
                o.status = Made::Made;
                o.slug = Some(app.slug);
            }
            Ok(Err(why)) => o.problem = Some(why),
            Err(e) => {
                tracing::error!(error = %e, item = item.key, "adoption failed");
                o.problem = Some(crate::controllers::api::INTERNAL.into());
            }
        }
        outcomes.push(o);
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_volumes_networks_and_env() {
        let r = serde_json::json!({
            "Image": "postgres:16-alpine",
            "Env": ["POSTGRES_PASSWORD=s3cret", "POSTGRES_USER=app", "PATH=/usr/bin", "REDIS_PASSWORD="],
            "HostConfig": {"Binds": ["pgdata:/var/lib/postgresql/data"], "Mounts": [{"Source": "/srv/conf"}]},
            "NetworkingConfig": {"EndpointsConfig": {"coolify": {}, "bridge": {}}}
        });
        assert_eq!(
            data_volume(&r, "/var/lib/postgresql/data").as_deref(),
            Some("pgdata")
        );
        let m = serde_json::json!({"HostConfig": {"Mounts": [{"Type": "volume", "Source": "redis-data", "Target": "/data"}]}});
        assert_eq!(data_volume(&m, "/data").as_deref(), Some("redis-data"));
        let (v, n) = volumes_networks(&r);
        assert_eq!(v, ["pgdata", "/srv/conf"]);
        assert_eq!(n, ["bridge", "coolify"]);
        assert_eq!(
            kept_env(&r),
            [
                ("POSTGRES_PASSWORD".to_string(), "s3cret".to_string()),
                ("POSTGRES_USER".to_string(), "app".to_string())
            ]
        );
    }
}
