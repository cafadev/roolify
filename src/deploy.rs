//! A deploy walks five steps: pull, start, health, switch, cleanup. Each step
//! is idempotent, so a deploy cut short by a crash is simply run again.
//! Until the switch, the previous version keeps serving.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use loco_rs::{app::AppContext, bgworker::BackgroundWorker, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, DatabaseConnection,
    EntityTrait, QueryFilter, QueryOrder, TransactionTrait,
};

use crate::{
    engine::{ContainerSpec, Engine},
    localhttp::{self, Target},
    loghub::{LogEvent, LogHub},
    models::{
        _entities::{apps, deployments, env_vars},
        deployment_logs,
        deployments::{Status, Step},
    },
    proxy::{self, Proxy},
    secrets::SecretKey,
    settings::Settings,
    workers::deploy::{DeployArgs, DeployWorker},
};

/// The Docker network shared by Caddy and every app.
pub const NETWORK: &str = "roolify";

#[derive(Clone)]
pub struct Deps {
    pub db: DatabaseConnection,
    pub engine: Arc<dyn Engine>,
    pub proxy: Arc<dyn Proxy>,
    pub key: SecretKey,
    pub hub: LogHub,
    pub settings: Settings,
}

impl Deps {
    /// # Errors
    /// When boot did not put the engine, proxy, key, hub or settings in the
    /// shared store.
    pub fn from_ctx(ctx: &AppContext) -> Result<Self> {
        fn get<T: Clone + Send + Sync + 'static>(ctx: &AppContext, what: &str) -> Result<T> {
            ctx.shared_store
                .get::<T>()
                .ok_or_else(|| Error::string(&format!("{what} missing from the shared store")))
        }
        Ok(Self {
            db: ctx.db.clone(),
            engine: get(ctx, "engine")?,
            proxy: get(ctx, "proxy")?,
            key: get(ctx, "secret key")?,
            hub: get(ctx, "log hub")?,
            settings: get(ctx, "settings")?,
        })
    }
}

/// Record a new deployment of the app's image and queue it.
///
/// # Errors
/// Unknown app, database or queue failure.
pub async fn enqueue(ctx: &AppContext, app_id: i64) -> Result<i64> {
    let app = apps::Entity::find_by_id(app_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set(Status::Queued.as_str().into()),
        image: Set(app.image),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    DeployWorker::perform_later(
        ctx,
        DeployArgs {
            deployment_id: d.id,
        },
    )
    .await?;
    Ok(d.id)
}

/// Queue again every deployment a restart interrupted. Returns their ids.
///
/// # Errors
/// Database or queue failure.
pub async fn recover(ctx: &AppContext) -> Result<Vec<i64>> {
    let ids: Vec<i64> = deployments::Entity::find()
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .order_by_asc(deployments::Column::Id)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|d| d.id)
        .collect();
    for &id in &ids {
        DeployWorker::perform_later(ctx, DeployArgs { deployment_id: id }).await?;
    }
    Ok(ids)
}

async fn log(deps: &Deps, id: i64, text: &str) -> Result<()> {
    if let Some(seq) = deployment_logs::append(&deps.db, id, text).await? {
        deps.hub.publish(
            id,
            LogEvent::Line {
                seq,
                text: text.to_string(),
            },
        );
    }
    Ok(())
}

async fn set(deps: &Deps, id: i64, f: impl FnOnce(&mut deployments::ActiveModel)) -> Result<()> {
    let mut row = deployments::ActiveModel {
        id: Unchanged(id),
        ..Default::default()
    };
    f(&mut row);
    row.update(&deps.db).await?;
    Ok(())
}

/// Run deployment `id` to the end. A failed deploy is recorded on its row
/// and is not an error here.
///
/// # Errors
/// Unknown deployment or database failure.
pub async fn run(deps: &Deps, id: i64) -> Result<()> {
    let d = deployments::Entity::find_by_id(id)
        .one(&deps.db)
        .await?
        .ok_or(Error::NotFound)?;
    if Status::parse(&d.status).is_some_and(Status::is_finished) {
        return Ok(());
    }
    let app = apps::Entity::find_by_id(d.app_id)
        .one(&deps.db)
        .await?
        .ok_or(Error::NotFound)?;
    set(deps, id, |r| {
        r.status = Set(Status::Running.as_str().into())
    })
    .await?;
    deps.hub.publish(id, LogEvent::Status(Status::Running));

    let name = format!("roolify-{}-{id}", app.slug);
    let mut at = Step::Pull;
    let outcome = steps(deps, &app, &d, &name, &mut at).await;
    let status = match outcome {
        Ok(()) => {
            set(deps, id, |r| {
                r.status = Set(Status::Succeeded.as_str().into());
                r.finished_at = Set(Some(chrono::Utc::now().into()));
            })
            .await?;
            Status::Succeeded
        }
        Err(e) => {
            fail(deps, id, &app, &name, at, &e.to_string()).await?;
            Status::Failed
        }
    };
    deps.hub.publish(id, LogEvent::Status(status));
    Ok(())
}

/// Undo what a failed deploy left behind, then record the failure. Only
/// recording it may fail: a deploy must never stay `running`.
async fn fail(
    deps: &Deps,
    id: i64,
    app: &apps::Model,
    name: &str,
    at: Step,
    msg: &str,
) -> Result<()> {
    let _ = log(deps, id, &format!("error: {msg}")).await;
    if at == Step::Switch {
        // Caddy may have applied the config even though the call failed:
        // load it again from what the database committed.
        if let Err(e) = proxy::sync(&deps.db, &deps.settings, deps.proxy.as_ref()).await {
            let _ = log(
                deps,
                id,
                &format!("could not restore the proxy config: {e}"),
            )
            .await;
        }
    }
    let current = apps::Entity::find_by_id(app.id)
        .one(&deps.db)
        .await
        .ok()
        .flatten()
        .and_then(|a| a.current_deployment_id);
    if current != Some(id) {
        if let Err(e) = deps.engine.remove(name).await {
            let _ = log(deps, id, &format!("could not remove {name}: {e}")).await;
        }
    }
    mark_failed(&deps.db, id, msg).await
}

/// Mark a deployment failed unless it already finished.
///
/// # Errors
/// Database failure.
pub async fn mark_failed(db: &DatabaseConnection, id: i64, msg: &str) -> Result<()> {
    deployments::Entity::update_many()
        .col_expr(deployments::Column::Status, Status::Failed.as_str().into())
        .col_expr(deployments::Column::Error, Some(msg.to_string()).into())
        .col_expr(
            deployments::Column::FinishedAt,
            Some(chrono::Utc::now()).into(),
        )
        .filter(deployments::Column::Id.eq(id))
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .exec(db)
        .await?;
    Ok(())
}

async fn step(deps: &Deps, id: i64, step: Step, line: &str) -> Result<()> {
    set(deps, id, |r| r.step = Set(Some(step.as_str().into()))).await?;
    deps.hub.publish(id, LogEvent::Step(step));
    log(deps, id, &format!("==> {line}")).await
}

async fn steps(
    deps: &Deps,
    app: &apps::Model,
    d: &deployments::Model,
    name: &str,
    at: &mut Step,
) -> Result<()> {
    let id = d.id;

    *at = Step::Pull;
    step(deps, id, Step::Pull, &format!("pull {}", d.image)).await?;
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lines.clone();
    let pulled = deps
        .engine
        .pull(&d.image, &move |l| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(l)
        })
        .await;
    let lines = std::mem::take(
        &mut *lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let mut last = None;
    for l in lines {
        if last.as_ref() != Some(&l) {
            log(deps, id, &l).await?;
            last = Some(l);
        }
    }
    pulled?;

    *at = Step::Start;
    step(deps, id, Step::Start, &format!("start {name}")).await?;
    deps.engine.ensure_network(NETWORK).await?;
    let spec = ContainerSpec {
        name: name.to_string(),
        image: d.image.clone(),
        env: env(deps, app.id).await?,
        labels: [
            ("roolify.app".to_string(), app.slug.clone()),
            ("roolify.deployment".to_string(), id.to_string()),
        ]
        .into(),
        network: NETWORK.into(),
        ..ContainerSpec::default()
    };
    deps.engine.run(&spec).await?;
    set(deps, id, |r| r.container_name = Set(Some(name.to_string()))).await?;

    *at = Step::Health;
    step(deps, id, Step::Health, "health").await?;
    health(deps, app, name).await?;

    *at = Step::Switch;
    step(deps, id, Step::Switch, "switch").await?;
    let txn = deps.db.begin().await?;
    apps::ActiveModel {
        id: Unchanged(app.id),
        current_deployment_id: Set(Some(id)),
        ..Default::default()
    }
    .update(&txn)
    .await?;
    // Caddy gets the new config before the switch is committed: if it
    // refuses, the database still points at the old version.
    proxy::sync(&txn, &deps.settings, deps.proxy.as_ref()).await?;
    txn.commit().await?;

    // The new version is live from here on: cleanup problems are logged,
    // never a failed deploy.
    *at = Step::Cleanup;
    step(deps, id, Step::Cleanup, "cleanup").await?;
    let old = match deps.engine.containers_for_app(&app.slug).await {
        Ok(names) => names,
        Err(e) => {
            log(deps, id, &format!("could not list old containers: {e}")).await?;
            Vec::new()
        }
    };
    for old in old.into_iter().filter(|o| o != name) {
        match deps.engine.remove(&old).await {
            Ok(()) => log(deps, id, &format!("removed {old}")).await?,
            Err(e) => log(deps, id, &format!("could not remove {old}: {e}")).await?,
        }
    }
    Ok(())
}

async fn env(deps: &Deps, app_id: i64) -> Result<Vec<(String, String)>> {
    env_vars::Entity::find()
        .filter(env_vars::Column::AppId.eq(app_id))
        .order_by_asc(env_vars::Column::Key)
        .all(&deps.db)
        .await?
        .into_iter()
        .map(|v| {
            let value = deps
                .key
                .open(&v.value_sealed)
                .map_err(|_| Error::string(&format!("env var {} could not be decrypted", v.key)))?;
            Ok((v.key, value))
        })
        .collect()
}

/// Poll every second until the app answers or the timeout passes. With a
/// health path any status below 500 passes; without one a TCP connect does.
async fn health(deps: &Deps, app: &apps::Model, name: &str) -> Result<()> {
    let port = u16::try_from(app.port).map_err(|_| Error::string("port out of range"))?;
    let ip = deps.engine.ip(name, NETWORK).await?;
    let addr = SocketAddr::from((ip, port));
    let timeout = deps.settings.health_timeout_secs;
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut last_status = None;
    loop {
        let ok = match &app.health_path {
            Some(path) => {
                let res = localhttp::request(
                    &Target::Tcp(addr),
                    hyper::Method::GET,
                    path,
                    &app.slug,
                    None,
                    Duration::from_secs(1),
                )
                .await;
                if let Ok((s, _)) = &res {
                    last_status = Some(*s);
                }
                res.is_ok_and(|(s, _)| s.as_u16() < 500)
            }
            None => {
                tokio::time::timeout(Duration::from_secs(1), tokio::net::TcpStream::connect(addr))
                    .await
                    .is_ok_and(|r| r.is_ok())
            }
        };
        if ok {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let why = match (last_status, &app.health_path) {
                (Some(s), Some(p)) => format!("{p} answered {s}"),
                _ => format!("nothing answered on port {port}"),
            };
            return Err(Error::string(&format!(
                "health check failed: {why} after {timeout}s"
            )));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
