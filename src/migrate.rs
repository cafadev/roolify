//! Moving from Coolify on the same server, one App at a time: the data copy
//! an import asks for ("Copy the data too"), run once the database deploys,
//! and the per-App Migration checklist (imported, data copied, deployed,
//! who serves each domain).

use loco_rs::prelude::*;
use sea_orm::{sea_query::Expr, ActiveValue::Set, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::{
    import::{Make, Outcome, Plan, Source, Status as Made},
    models::_entities::{apps, deployments, import_origins, migration_copies},
};

use crate::proxy::{
    fallback::{self, ServedBy},
    handoff::{self, HandoffStatus},
};

const PENDING: &str = "pending";
const RUNNING: &str = "running";
const DONE: &str = "done";
const FAILED: &str = "failed";

/// The keys of the plan's databases whose Coolify container runs on this
/// server (Coolify names a database's container after its uuid), which
/// "Copy the data too" may offer.
pub async fn copyable(ctx: &AppContext, plan: &Plan) -> Vec<String> {
    if plan.source != Source::Coolify {
        return Vec::new();
    }
    let here = match crate::import::copy::sources(ctx, None).await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "could not list database containers to copy");
            return Vec::new();
        }
    };
    plan.items
        .iter()
        .filter(|i| matches!(i.make, Make::Database { .. }))
        .filter(|i| here.iter().any(|s| s.container == i.key))
        .map(|i| i.key.clone())
        .collect()
}

/// Ask for the copies the Admin ticked, on the outcomes of an import.
/// Only keys `copyable` offered count; a copy to another server is refused
/// on its outcome.
///
/// # Errors
/// Database failure.
pub async fn request(
    ctx: &AppContext,
    plan: &Plan,
    outcomes: &mut [Outcome],
    ticked: &[String],
    server: Option<i64>,
) -> Result<()> {
    if ticked.is_empty() {
        return Ok(());
    }
    let offered = copyable(ctx, plan).await;
    for o in outcomes.iter_mut() {
        if !ticked.contains(&o.key) || !offered.contains(&o.key) || o.status == Made::Failed {
            continue;
        }
        let Some(slug) = &o.slug else { continue };
        if server.is_some() {
            o.problem = Some(
                "Data is copied only on the server Coolify runs on: this one. Load it with a dump import."
                    .into(),
            );
            continue;
        }
        let Some(app) = crate::models::apps::Model::find_by_slug(&ctx.db, slug).await? else {
            continue;
        };
        let row = copy_of(ctx, app.id).await?;
        match row {
            Some(r) if r.status == DONE || r.status == RUNNING => {}
            Some(r) => {
                let mut r: migration_copies::ActiveModel = r.into();
                r.source_container = Set(o.key.clone());
                r.status = Set(PENDING.into());
                r.problem = Set(None);
                r.update(&ctx.db).await?;
            }
            None => {
                migration_copies::ActiveModel {
                    app_id: Set(app.id),
                    source_container: Set(o.key.clone()),
                    status: Set(PENDING.into()),
                    ..Default::default()
                }
                .insert(&ctx.db)
                .await?;
            }
        }
    }
    Ok(())
}

/// After a Coolify import onto a server Coolify's proxy runs on (the panel
/// host or a managed server, handed over or not): list each made App's
/// domains as Coolify's on that server, so its Caddy keeps forwarding them
/// to it until each is served from Roolify, on plain HTTP when Coolify
/// serves it as `http://`. A listed domain keeps who serves it and its
/// plain HTTP setting.
pub async fn list_domains(
    ctx: &AppContext,
    plan: &Plan,
    outcomes: &[Outcome],
    server: Option<i64>,
) {
    if plan.source != Source::Coolify {
        return;
    }
    // Coolify runs there: handed over already, or its proxy is on that
    // host (listed before the handoff, so the handoff does not cut them off).
    let here = match handoff::current(&ctx.db, server).await {
        Ok(Some(_)) => true,
        Ok(None) => match handoff::deps_for(ctx, server).await {
            Ok(d) => matches!(d.engine.create_record(handoff::FALLBACK).await, Ok(Some(_))),
            Err(_) => false,
        },
        Err(e) => {
            tracing::error!(error = %e, "could not read the proxy handoff");
            false
        }
    };
    if !here {
        return;
    }
    let listed: Vec<String> = match fallback::list(&ctx.db, server).await {
        Ok(l) => l.into_iter().map(|(d, _)| d).collect(),
        Err(e) => {
            tracing::error!(error = %e, "could not read the proxy's domains");
            return;
        }
    };
    let made = outcomes.iter().filter(|o| o.status == Made::Made);
    let domains = made
        .filter_map(|o| plan.items.iter().find(|i| i.key == o.key))
        .flat_map(|i| i.domains.iter())
        .map(|d| d.split('/').next().unwrap_or_default().to_ascii_lowercase())
        .filter(|d| !d.is_empty() && !listed.contains(d));
    for d in domains.collect::<std::collections::BTreeSet<_>>() {
        let mut r = fallback::set_domain_served_by(ctx, server, &d, ServedBy::Fallback).await;
        if r.is_ok() && plan.plain_http.contains(&d) {
            r = fallback::set_plain_http(ctx, &d, true).await;
        }
        if let Err(e) = r {
            tracing::warn!(error = %e, domain = d, "could not list an imported domain");
        }
    }
}

async fn copy_of(ctx: &AppContext, app_id: i64) -> Result<Option<migration_copies::Model>> {
    Ok(migration_copies::Entity::find()
        .filter(migration_copies::Column::AppId.eq(app_id))
        .one(&ctx.db)
        .await?)
}

/// After a deploy (one component's, or an App's "Deploy all" by
/// `group`): each database that went live with a copy waiting gets its
/// copy queued. Answers the components whose copy it queued.
pub async fn after_deploy(ctx: &AppContext, deployment_id: i64, group: Option<i64>) -> Vec<i64> {
    let found = match group {
        Some(g) => {
            deployments::Entity::find()
                .filter(deployments::Column::GroupDeploymentId.eq(g))
                .all(&ctx.db)
                .await
        }
        None => deployments::Entity::find_by_id(deployment_id)
            .one(&ctx.db)
            .await
            .map(|d| d.into_iter().collect()),
    };
    let done = match found {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(error = %e, "could not read a deploy for its data copy");
            return Vec::new();
        }
    };
    let mut queued = Vec::new();
    for d in done.into_iter().filter(|d| d.status == "succeeded") {
        match copy_of(ctx, d.app_id).await {
            Ok(Some(r)) if r.status == PENDING => {
                queue(ctx, d.app_id, false).await;
                queued.push(d.app_id);
            }
            Ok(_) => {}
            Err(e) => tracing::error!(error = %e, "could not read a migration copy"),
        }
    }
    queued
}

async fn queue(ctx: &AppContext, app_id: i64, retry: bool) {
    let args = crate::workers::copy::CopyArgs { app_id, retry };
    if let Err(e) = crate::workers::copy::CopyWorker::perform_later(ctx, args).await {
        tracing::error!(error = %e, app_id, "could not queue a migration copy");
    }
}

/// Copy now: the Migration page's button, for a waiting or failed copy of
/// a deployed database. Answers why not, when it cannot start.
///
/// # Errors
/// Database failure.
pub async fn start(ctx: &AppContext, app: &apps::Model) -> Result<std::result::Result<(), String>> {
    let Some(r) = copy_of(ctx, app.id).await? else {
        return Ok(Err("No data copy was asked for this App.".into()));
    };
    if r.status == RUNNING || r.status == DONE {
        return Ok(Err("The data copy has already run.".into()));
    }
    if !deployed(ctx, app.id).await? {
        return Ok(Err("Deploy the database first, then copy its data.".into()));
    }
    queue(ctx, app.id, true).await;
    Ok(Ok(()))
}

/// Take the copy of `app_id` for this run: one conditional update from
/// pending (or failed, on `retry`) to running, so two starts never both
/// restore into the same database.
async fn claim(ctx: &AppContext, app_id: i64, retry: bool) -> Result<bool> {
    let from: &[&str] = if retry {
        &[PENDING, FAILED]
    } else {
        &[PENDING]
    };
    let res = migration_copies::Entity::update_many()
        .col_expr(migration_copies::Column::Status, Expr::value(RUNNING))
        .col_expr(
            migration_copies::Column::Problem,
            Expr::value(Option::<String>::None),
        )
        .filter(migration_copies::Column::AppId.eq(app_id))
        .filter(migration_copies::Column::Status.is_in(from.iter().copied()))
        .exec(&ctx.db)
        .await?;
    Ok(res.rows_affected == 1)
}

/// At boot: a copy a restart cut short is failed, so it can run again.
pub async fn recover(ctx: &AppContext) {
    let res = migration_copies::Entity::update_many()
        .col_expr(migration_copies::Column::Status, Expr::value(FAILED))
        .col_expr(
            migration_copies::Column::Problem,
            Expr::value(Some(INTERRUPTED.to_string())),
        )
        .filter(migration_copies::Column::Status.eq(RUNNING))
        .exec(&ctx.db)
        .await;
    if let Err(e) = res {
        tracing::error!(error = %e, "could not recover migration copies");
    }
}

pub const INTERRUPTED: &str =
    "The panel restarted during the copy. Empty the database before copying again.";

/// The copy of `app_id`, when this run claims it (the queued job).
///
/// # Errors
/// Database failure.
pub async fn copy(ctx: &AppContext, app_id: i64, retry: bool) -> Result<()> {
    if !claim(ctx, app_id, retry).await? {
        return Ok(());
    }
    let Some(r) = copy_of(ctx, app_id).await? else {
        return Ok(());
    };
    // copy_into checks again that the container is there, the engines
    // match and the target is empty.
    let res = match crate::import::copy::copy_into(ctx, &r.source_container, r.app_id).await {
        Ok(_) => Ok(()),
        Err(Error::BadRequest(why)) => Err(why),
        Err(e) => {
            tracing::error!(error = %e, app_id, "migration copy failed");
            Err(crate::controllers::api::INTERNAL.to_string())
        }
    };
    let mut row: migration_copies::ActiveModel = r.into();
    match res {
        Ok(()) => row.status = Set(DONE.into()),
        Err(why) => {
            row.status = Set(FAILED.into());
            row.problem = Set(Some(why));
        }
    }
    row.update(&ctx.db).await?;
    Ok(())
}

async fn deployed(ctx: &AppContext, app_id: i64) -> Result<bool> {
    Ok(deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(app_id))
        .filter(deployments::Column::Status.eq("succeeded"))
        .order_by_desc(deployments::Column::Id)
        .one(&ctx.db)
        .await?
        .is_some())
}

/// Where the App came from, if an import made it.
///
/// # Errors
/// Database failure.
pub async fn origin(ctx: &AppContext, app_id: i64) -> Result<Option<import_origins::Model>> {
    Ok(import_origins::Entity::find()
        .filter(import_origins::Column::TargetId.eq(app_id))
        .one(&ctx.db)
        .await?)
}

#[derive(Serialize)]
struct Domain {
    host: String,
    /// "roolify", "fallback", or "" before the handoff.
    served_by: &'static str,
}

/// The App's domains, lower-case and without paths.
#[must_use]
pub fn hosts(app: &apps::Model) -> Vec<String> {
    let mut hosts: Vec<String> = std::iter::once(app.domain.as_deref().unwrap_or_default())
        .chain(app.domains.as_deref().unwrap_or_default().lines())
        .map(|d| {
            d.trim()
                .split('/')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
        })
        .filter(|d| !d.is_empty())
        .collect();
    hosts.dedup();
    hosts
}

/// The checklist page's data.
///
/// # Errors
/// Database failure.
pub async fn checklist(ctx: &AppContext, app: &apps::Model) -> Result<serde_json::Value> {
    let origin = origin(ctx, app.id).await?;
    let copy = copy_of(ctx, app.id).await?;
    let server = crate::deploy::Deps::server_of(&ctx.db, app)
        .await?
        .map(|s| s.id);
    let handoff = handoff::status_for(ctx, server).await.unwrap_or_else(|e| {
        tracing::error!(error = %e, "could not read the proxy handoff");
        HandoffStatus::Broken {
            why: "Roolify could not check the proxy; see the panel's log.".into(),
        }
    });
    let active = handoff.is_active();
    let listed = fallback::list(&ctx.db, server).await?;
    let hosts = hosts(app);
    let domains: Vec<Domain> = hosts
        .into_iter()
        .map(|host| {
            // Before the handoff Coolify serves everything; after it, a
            // domain the proxy does not list reaches neither.
            let served_by = match listed.iter().find(|(d, _)| *d == host) {
                _ if !active => "",
                Some((_, ServedBy::Fallback)) => "fallback",
                Some((_, ServedBy::Roolify)) => "roolify",
                None => "unlisted",
            };
            Domain { host, served_by }
        })
        .collect();
    let (handoff, fallback_name, since, why) = match handoff {
        HandoffStatus::None => ("none", String::new(), String::new(), String::new()),
        HandoffStatus::Active { fallback, since } => (
            "active",
            fallback,
            since.format("%Y-%m-%d").to_string(),
            String::new(),
        ),
        HandoffStatus::Broken { why } => ("broken", String::new(), String::new(), why),
    };
    Ok(serde_json::json!({
        "origin": origin.map(|o| serde_json::json!({
            "label": Source::parse(&o.source).map_or(o.source.clone(), |s| s.label().to_string()),
            "host": o.host,
        })),
        "copy": copy.map(|c| serde_json::json!({
            "status": c.status, "problem": c.problem, "container": c.source_container,
        })),
        "deployed": deployed(ctx, app.id).await?,
        "is_database": crate::backup::DUMPED.contains(&app.kind.as_str()),
        "domains": domains,
        "handoff": handoff, "fallback": fallback_name, "since": since, "broken": why,
        "server": server, "proxy_q": server.map(|id| format!("?server={id}")).unwrap_or_default(),
    }))
}
