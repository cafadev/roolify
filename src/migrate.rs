//! Moving from Coolify on the same server, one App at a time: the data copy
//! an import asks for ("Copy the data too"), run once the database deploys,
//! and the per-App Migration checklist (imported, data copied, deployed,
//! who serves each domain).

use loco_rs::prelude::*;
use sea_orm::{ActiveValue::Set, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::{
    import::{Make, Outcome, Plan, Source, Status as Made},
    models::_entities::{apps, deployments, import_origins, migration_copies},
};

// TODO(m-01, m-02): `deps` stands in for `crate::proxy::handoff`,
// `crate::proxy::fallback` and `crate::import::copy` until they merge;
// then this module calls those and `deps` goes, test seams included.
pub mod deps {
    use std::{
        collections::HashSet,
        sync::{Arc, Mutex},
    };

    use loco_rs::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum HandoffStatus {
        None,
        Active { fallback: String, since: String },
        Broken { why: String },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ServedBy {
        Roolify,
        Fallback,
    }

    #[derive(Clone, Debug)]
    pub struct SourceDb {
        pub container: String,
        pub engine: String,
        pub version: String,
        pub guess_name: String,
    }

    #[derive(Clone, Debug)]
    pub struct CopyReport {
        pub bytes: u64,
    }

    /// Test seam: what the stubs answer.
    #[derive(Clone, Default)]
    pub struct Stub {
        pub handoff: Option<HandoffStatus>,
        pub sources: Vec<SourceDb>,
        pub fallback: Arc<Mutex<HashSet<String>>>,
        pub copy: Option<Result<u64, String>>,
    }

    fn stub(ctx: &AppContext) -> Stub {
        ctx.shared_store.get::<Stub>().unwrap_or_default()
    }

    pub fn handoff_status(ctx: &AppContext) -> HandoffStatus {
        stub(ctx).handoff.unwrap_or(HandoffStatus::None)
    }

    pub fn fallback_domains(ctx: &AppContext) -> Vec<String> {
        stub(ctx)
            .fallback
            .lock()
            .map(|d| d.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub async fn sources(ctx: &AppContext, _server: Option<i64>) -> Vec<SourceDb> {
        stub(ctx).sources
    }

    pub async fn copy_into(
        ctx: &AppContext,
        _source_container: &str,
        _target_component: i64,
    ) -> std::result::Result<CopyReport, String> {
        match stub(ctx).copy {
            Some(Ok(bytes)) => Ok(CopyReport { bytes }),
            Some(Err(why)) => Err(why),
            None => Err("Copying data is not available in this version yet.".into()),
        }
    }
}

use deps::HandoffStatus;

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
    let here = deps::sources(ctx, None).await;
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

async fn copy_of(ctx: &AppContext, app_id: i64) -> Result<Option<migration_copies::Model>> {
    Ok(migration_copies::Entity::find()
        .filter(migration_copies::Column::AppId.eq(app_id))
        .one(&ctx.db)
        .await?)
}

/// After a deploy: a database that just went live with a copy waiting
/// gets its data now.
pub async fn after_deploy(ctx: &AppContext, deployment_id: i64) {
    let Ok(Some(d)) = deployments::Entity::find_by_id(deployment_id)
        .one(&ctx.db)
        .await
    else {
        return;
    };
    if d.status != "succeeded" {
        return;
    }
    match copy_of(ctx, d.app_id).await {
        Ok(Some(r)) if r.status == PENDING => run(ctx, r).await,
        Ok(_) => {}
        Err(e) => tracing::error!(error = %e, "could not read a migration copy"),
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
    let ctx = ctx.clone();
    tokio::spawn(async move { run(&ctx, r).await });
    Ok(Ok(()))
}

async fn run(ctx: &AppContext, r: migration_copies::Model) {
    let set = |status: &str, problem: Option<String>| {
        let mut a: migration_copies::ActiveModel = r.clone().into();
        a.status = Set(status.into());
        a.problem = Set(problem);
        a
    };
    if let Err(e) = set(RUNNING, None).update(&ctx.db).await {
        tracing::error!(error = %e, "could not start a migration copy");
        return;
    }
    // The container name was checked when asked; check it is still there.
    let still = deps::sources(ctx, None)
        .await
        .iter()
        .any(|s| s.container == r.source_container);
    let res = if still {
        deps::copy_into(ctx, &r.source_container, r.app_id)
            .await
            .map(|_| ())
    } else {
        Err(format!(
            "Coolify's container {} is not on this server any more.",
            r.source_container
        ))
    };
    let row = match res {
        Ok(()) => set(DONE, None),
        Err(why) => set(FAILED, Some(why)),
    };
    if let Err(e) = row.update(&ctx.db).await {
        tracing::error!(error = %e, "could not record a migration copy");
    }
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

/// The checklist page's data.
///
/// # Errors
/// Database failure.
pub async fn checklist(ctx: &AppContext, app: &apps::Model) -> Result<serde_json::Value> {
    let origin = origin(ctx, app.id).await?;
    let copy = copy_of(ctx, app.id).await?;
    let handoff = deps::handoff_status(ctx);
    let active = matches!(handoff, HandoffStatus::Active { .. });
    let fallback = deps::fallback_domains(ctx);
    let mut hosts: Vec<String> = std::iter::once(app.domain.as_deref().unwrap_or_default())
        .chain(app.domains.as_deref().unwrap_or_default().lines())
        .map(|d| d.trim().split('/').next().unwrap_or_default().to_string())
        .filter(|d| !d.is_empty())
        .collect();
    hosts.dedup();
    let domains: Vec<Domain> = hosts
        .into_iter()
        .map(|host| {
            let served_by = if !active {
                ""
            } else if fallback.contains(&host) {
                "fallback"
            } else {
                "roolify"
            };
            Domain { host, served_by }
        })
        .collect();
    let (handoff, fallback_name, since, why) = match handoff {
        HandoffStatus::None => ("none", String::new(), String::new(), String::new()),
        HandoffStatus::Active { fallback, since } => ("active", fallback, since, String::new()),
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
    }))
}
