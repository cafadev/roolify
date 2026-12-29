//! Deploy trigger, the deployment page with its live log stream, and app
//! delete.
//!
//! The stream subscribes to the hub before it reads stored lines, then only
//! forwards live lines newer than the last one sent. Nothing falls in the
//! gap between replay and live, and nothing arrives twice.

use std::{collections::VecDeque, convert::Infallible, time::Duration};

use axum::{
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{stream, Stream, StreamExt};
use loco_rs::prelude::*;

use crate::views::Views;
use sea_orm::{QueryOrder, TransactionTrait};
use serde::Deserialize;
use tokio::sync::broadcast::{error::RecvError, Receiver};

use crate::{
    deploy::{self, Deps},
    loghub::{LogEvent, LogHub},
    models::{
        _entities::{apps, deployments},
        apps::Model as App,
        deployment_logs,
        deployments::{Status, Step},
    },
};

/// Escape text for HTML element content and attribute values.
#[must_use]
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn tag_class(status: &str) -> &'static str {
    match status {
        "succeeded" => "status status-succeeded",
        "failed" => "status status-failed",
        "skipped" | "cancelled" => "status status-skipped",
        "running" => "status status-running",
        _ => "status status-queued",
    }
}

fn line_event(seq: i64, text: &str) -> Event {
    Event::default()
        .id(seq.to_string())
        .data(format!("<span class=\"line\">{}\n</span>", escape(text)))
}

fn status_event(status: &str) -> Event {
    Event::default().data(format!(
        "<span id=\"status\" hx-swap-oob=\"true\" class=\"{}\">{status}</span>",
        tag_class(status)
    ))
}

/// What each step tile shows, given where the deployment stands.
#[must_use]
pub fn step_states(source: &str, status: Status, at: Option<Step>) -> Vec<(Step, &'static str)> {
    let walk = Step::for_source(source);
    let at = at.and_then(|s| walk.iter().position(|x| *x == s));
    walk.iter()
        .enumerate()
        .map(|(i, step)| {
            let state = match (status, at) {
                (Status::Succeeded, _) => "done",
                (Status::Queued, _) | (_, None) => "pending",
                (_, Some(a)) if i < a => "done",
                (Status::Failed, Some(a)) if i == a => "failed",
                (Status::Cancelled, Some(a)) if i == a => "cancelled",
                (Status::Cancelled, _) => "pending",
                (_, Some(a)) if i == a => "current",
                _ => "pending",
            };
            (*step, state)
        })
        .collect()
}

/// The step tiles; `oob` marks them for an out-of-band swap from the stream.
#[must_use]
pub fn steps_html(source: &str, status: Status, at: Option<Step>, oob: bool) -> String {
    let tiles: String = step_states(source, status, at)
        .into_iter()
        .map(|(step, state)| {
            let accent = match state {
                "current" => " mtile--run",
                "failed" => " mtile--down",
                _ => "",
            };
            let note = match state {
                "done" => "Done",
                "current" => "In progress",
                "failed" => "Failed",
                "cancelled" => "Cancelled",
                _ => "Pending",
            };
            format!(
                "<div class=\"evh-card step{accent}\" data-step=\"{}\" data-state=\"{state}\"><span class=\"evh-label\">{}</span><span class=\"cap\">{note}</span></div>",
                step.as_str(),
                step.label()
            )
        })
        .collect();
    let oob = if oob { " hx-swap-oob=\"true\"" } else { "" };
    format!("<div id=\"steps\"{oob} class=\"grid steps\">{tiles}</div>")
}

fn steps_event(source: &str, status: Status, at: Option<Step>) -> Event {
    Event::default().data(steps_html(source, status, at, true))
}

fn done_event() -> Event {
    Event::default().event("done").data("")
}

async fn find(ctx: &AppContext, id: i64) -> Result<deployments::Model> {
    deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)
}

async fn deploy(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = App::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    let id = deploy::enqueue(&ctx, app.id, None).await?;
    format::redirect(&format!("/deployments/{id}"))
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    show_page(&ctx, &v, id, None).await
}

/// A deployment's page; `notice` says why a cancel was refused.
async fn show_page(ctx: &AppContext, v: &Views, id: i64, notice: Option<&str>) -> Result<Response> {
    let d = find(ctx, id).await?;
    let app = apps::Entity::find_by_id(d.app_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let lines = deployment_logs::since(&ctx.db, id, 0).await?;
    let last_seq = lines.last().map_or(0, |l| l.seq);
    let lines: Vec<&str> = lines.iter().map(|l| l.line.as_str()).collect();
    let frame = super::apps::frame(ctx, &app, "deployments").await?;
    let html = format::render().view(
        v,
        "deployments/show.html",
        data!({
            "d": d, "app": app, "project": frame["project"], "section": "deployments",
            "lines": lines, "last_seq": last_seq,
            "tag": tag_class(&d.status),
            "steps": steps_html(
                &d.source,
                Status::parse(&d.status).unwrap_or(Status::Queued),
                d.step.as_deref().and_then(Step::parse),
                false,
            ),
            "finished": Status::parse(&d.status).is_some_and(Status::is_finished),
            "cancellable": d.cancellable(),
            "notice": notice,
        }),
    )?;
    let status = if notice.is_some() {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    Ok((status, html).into_response())
}

/// Why a deploy could not be cancelled.
pub const NOT_CANCELLABLE: &str =
    "Only a queued deploy, or one still cloning or building, can be cancelled. Roll back once it ends.";

/// Cancel a queued deploy, or stop its clone or build.
async fn cancel(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response> {
    let d = find(&ctx, id).await?;
    let app = apps::Entity::find_by_id(d.app_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    let hub = ctx
        .shared_store
        .get::<LogHub>()
        .ok_or_else(|| Error::string("log hub missing"))?;
    if deploy::cancel(&ctx.db, &hub, id).await? {
        super::navigate(&headers, &format!("/deployments/{id}"))
    } else {
        show_page(&ctx, &v, id, Some(NOT_CANCELLABLE)).await
    }
}

#[derive(Deserialize)]
pub struct StreamQuery {
    pub after: Option<i64>,
}

struct Live {
    rx: Receiver<LogEvent>,
    last: i64,
    queue: VecDeque<Event>,
    db: sea_orm::DatabaseConnection,
    id: i64,
    ended: bool,
    status: Status,
    at: Option<Step>,
    source: String,
}

/// Live events after the replay, as an unfold over the hub receiver.
fn live(state: Live) -> impl Stream<Item = Result<Event, Infallible>> {
    stream::unfold(state, |mut s| async move {
        loop {
            if let Some(e) = s.queue.pop_front() {
                return Some((Ok(e), s));
            }
            if s.ended {
                return None;
            }
            match s.rx.recv().await {
                Ok(LogEvent::Line { seq, text }) if seq > s.last => {
                    s.last = seq;
                    s.queue.push_back(line_event(seq, &text));
                }
                Ok(LogEvent::Line { .. }) => {}
                Ok(LogEvent::Step(step)) => {
                    s.at = Some(step);
                    s.status = Status::Running;
                    s.queue.push_back(steps_event(&s.source, s.status, s.at));
                }
                Ok(LogEvent::Status(st)) => {
                    s.status = st;
                    s.queue.push_back(status_event(st.as_str()));
                    s.queue.push_back(steps_event(&s.source, s.status, s.at));
                    if st.is_finished() {
                        s.queue.push_back(done_event());
                        s.ended = true;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    // Too slow for the buffer: catch up from the database.
                    let rows = deployment_logs::since(&s.db, s.id, s.last)
                        .await
                        .unwrap_or_default();
                    for r in rows {
                        s.last = r.seq;
                        s.queue.push_back(line_event(r.seq, &r.line));
                    }
                }
                Err(RecvError::Closed) => {
                    s.queue.push_back(done_event());
                    s.ended = true;
                }
            }
        }
    })
}

async fn stream_logs(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Query(q): Query<StreamQuery>,
    headers: HeaderMap,
) -> Result<Response> {
    // hx-sse reconnects to the page's `?after=` URL and also sends the newer
    // Last-Event-ID: resume after whichever is later.
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let after = q.after.max(last_event_id);
    let hub = ctx
        .shared_store
        .get::<LogHub>()
        .ok_or_else(|| Error::string("log hub missing"))?;
    let rx = hub.subscribe(id);
    let d = find(&ctx, id).await?;
    let rows = deployment_logs::since(&ctx.db, id, after.unwrap_or(0)).await?;
    let last = rows.last().map_or(after.unwrap_or(0), |r| r.seq);
    let mut replay: Vec<Event> = rows.iter().map(|r| line_event(r.seq, &r.line)).collect();
    replay.push(status_event(&d.status));
    let status = Status::parse(&d.status).unwrap_or(Status::Queued);
    let at = d.step.as_deref().and_then(Step::parse);
    replay.push(steps_event(&d.source, status, at));
    let finished = Status::parse(&d.status).is_some_and(Status::is_finished);
    if finished {
        replay.push(done_event());
    }
    let replay = stream::iter(replay.into_iter().map(Ok));
    let state = Live {
        rx,
        last,
        queue: VecDeque::new(),
        db: ctx.db.clone(),
        id,
        ended: finished,
        status,
        at,
        source: d.source.clone(),
    };
    let body = replay.chain(live(state));
    Ok(Sse::new(body)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

/// Remove the app's route, rows and containers. Caddy loads the config
/// without the app before the rows are committed.
async fn delete_app(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let app = App::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    match delete_component(&ctx, &app, false).await? {
        Ok(()) => super::navigate(&headers, "/apps"),
        Err(why) => Ok((StatusCode::UNPROCESSABLE_ENTITY, why).into_response()),
    }
}

/// Remove component `app`: its route, rows and containers, and its App
/// with its last component, unless `keep_app`. Caddy loads the config
/// without it before the rows are committed. `Err` says why not: another
/// component runs its image. For the panel and the API alike.
///
/// # Errors
/// Database, Docker or Caddy failure.
pub(crate) async fn delete_component(
    ctx: &AppContext,
    app: &apps::Model,
    keep_app: bool,
) -> Result<std::result::Result<(), String>> {
    // In a task of its own: a caller that hangs up after the rows are
    // committed must not leave the containers running.
    let (ctx, app) = (ctx.clone(), app.clone());
    tokio::spawn(async move { delete_now(&ctx, &app, keep_app).await })
        .await
        .map_err(|e| Error::string(&format!("the delete stopped: {e}")))?
}

async fn delete_now(
    ctx: &AppContext,
    app: &apps::Model,
    keep_app: bool,
) -> Result<std::result::Result<(), String>> {
    let users: Vec<String> = apps::Entity::find()
        .filter(apps::Column::ImageFrom.eq(app.id))
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|u| u.name.unwrap_or(u.slug))
        .collect();
    if !users.is_empty() {
        return Ok(Err(format!(
            "{} cannot be deleted: used by {}. Delete or change those first.",
            app.slug,
            users.join(", ")
        )));
    }
    // No deploy, start or stop of it runs while its containers go.
    let _held = crate::runtime::hold(&[app.id]).await;
    let panel = Deps::from_ctx(ctx)?;
    let deps = panel.for_app(app).await?;
    if app.kind == "compose" {
        // Containers go; named volumes stay, like every app's volumes.
        let dir = deploy::compose_dir(&deps.settings, &app.slug);
        // Never deployed: no files, and nothing running to take down.
        if dir.exists() {
            deps.compose
                .down(&format!("roolify-{}", app.slug), &dir, false)
                .await?;
            let _ = tokio::fs::remove_dir_all(&dir).await;
        }
    }
    // Before the row goes: a container left holding the token would have
    // nothing pointing at it. `cloudflared` always runs on the panel host.
    if app.tunnel_token.is_some() {
        panel
            .engine
            .remove(&crate::tunnel::container_name(&app.slug))
            .await?;
    }
    let txn = ctx.db.begin().await?;
    crate::backup::forget_app(&txn, app.id).await?;
    apps::Entity::delete_by_id(app.id).exec(&txn).await?;
    if let Some(g) = app.group_id.filter(|_| !keep_app) {
        crate::models::groups::delete_if_empty(&txn, g).await?;
    }
    deps.sync_proxy(&txn).await?;
    txn.commit().await?;
    for name in deps.engine.containers_for_app(&app.slug).await? {
        deps.engine.remove(&name).await?;
    }
    // Before its network: a service holds the network until it goes.
    if deps.server.as_ref().is_some_and(|s| s.swarm) {
        deps.engine.remove_service(&app.slug).await?;
    }
    // The App's own network goes from a server with its last component there.
    // Best effort: Docker keeps a network a container still uses.
    if let Some(g) = app.group_id {
        let left = crate::models::groups::components(&ctx.db, g).await?;
        if left.iter().all(|c| c.server_id != app.server_id) {
            let net = crate::models::groups::network(g);
            if let Err(e) = deps.engine.remove_network(&net).await {
                tracing::warn!(network = net, error = %e, "could not remove the App's network");
            }
        }
    }
    Ok(Ok(()))
}

/// "14 s", or "1 min 15 s" from a minute up.
fn duration(secs: i64) -> String {
    if secs < 60 {
        format!("{secs} s")
    } else {
        format!("{} min {} s", secs / 60, secs % 60)
    }
}

/// An app's last 50 deploys (a job's runs), newest first.
///
/// # Errors
/// Database failure.
pub async fn recent(
    db: &sea_orm::DatabaseConnection,
    app_id: i64,
) -> Result<Vec<deployments::Model>> {
    use sea_orm::{ColumnTrait, QueryFilter, QuerySelect};
    Ok(deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(app_id))
        .order_by_desc(deployments::Column::Id)
        .limit(50)
        .all(db)
        .await?)
}

/// An app's deploys, newest first, as the history table shows them.
#[must_use]
pub fn history_rows(rows: &[deployments::Model]) -> Vec<serde_json::Value> {
    rows.iter()
        .map(|d| {
            let took = d
                .finished_at
                .map(|f| duration((f - d.created_at).num_seconds().max(0)));
            serde_json::json!({
                "id": d.id, "status": d.status, "tag": tag_class(&d.status), "image": d.image,
                "step": d.step.as_deref().and_then(Step::parse).map(Step::label),
                "created_at": d.created_at.format("%Y-%m-%d %H:%M").to_string(),
                "duration": took,
                "source": d.source,
                "commit": d.commit_sha.as_deref().map(|c| c.chars().take(7).collect::<String>()),
            })
        })
        .collect()
}

/// The Deployments section of an app: the deploy in progress, then history.
async fn app_deployments(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    deployments_view(&ctx, &v, &slug, None).await
}

async fn deployments_view(
    ctx: &AppContext,
    v: &Views,
    slug: &str,
    notice: Option<&str>,
) -> Result<Response> {
    let ctx = ctx.clone();
    let (app, mut data) = super::apps::page(&ctx, slug, "deployments").await?;
    data["notice"] = serde_json::json!(notice);
    let rows = recent(&ctx.db, app.id).await?;
    let running = rows
        .iter()
        .find(|d| Status::parse(&d.status).is_some_and(|s| !s.is_finished()));
    data["running"] = serde_json::json!(running.map(|d| d.id));
    data["steps"] = serde_json::json!(running.map(|d| steps_html(
        &d.source,
        Status::parse(&d.status).unwrap_or(Status::Queued),
        d.step.as_deref().and_then(Step::parse),
        false,
    )));
    data["deployments"] = serde_json::json!(history_rows(&rows));
    let html = format::render().view(v, "apps/deployments.html", data)?;
    let status = if notice.is_some() {
        axum::http::StatusCode::UNPROCESSABLE_ENTITY
    } else {
        axum::http::StatusCode::OK
    };
    Ok((status, html).into_response())
}

/// Serve an earlier successful deploy's image again, without a rebuild.
async fn rollback(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response> {
    let d = find(&ctx, id).await?;
    let app = apps::Entity::find_by_id(d.app_id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    match roll_back(&ctx, &app, d).await? {
        Ok(id) => super::navigate(&headers, &format!("/deployments/{id}")),
        Err(why) => deployments_view(&ctx, &v, &app.slug, Some(&why)).await,
    }
}

/// Queue earlier deploy `d` of `app` again, without a rebuild: the new
/// deployment's id, or why it cannot go back to `d`. For the panel and
/// the API alike.
///
/// # Errors
/// Database or Docker failure.
pub(crate) async fn roll_back(
    ctx: &AppContext,
    app: &apps::Model,
    d: deployments::Model,
) -> Result<std::result::Result<i64, String>> {
    // An open port faces the internet with the official image only.
    if let (Some(_), Some(kind)) = (app.public_port, crate::models::databases::find(&app.kind)) {
        if !kind.is_official(&d.image) {
            return Ok(Err(format!(
                "The public port is open: only the official {} image may run. Close the port first.",
                kind.label
            )));
        }
    }
    // A job run leaves nothing behind to go back to.
    if d.app_id != app.id
        || d.status != Status::Succeeded.as_str()
        || app.current_deployment_id == Some(d.id)
        || app.role() == crate::models::apps::Role::Job
    {
        return Ok(Err(NOT_ROLLBACKABLE.into()));
    }
    let deps = Deps::from_ctx(ctx)?.for_app(app).await?;
    if !deps.engine.image_exists(&d.image).await? {
        return Ok(Err("That image was pruned; redeploy instead.".into()));
    }
    let back = deployments::ActiveModel {
        app_id: sea_orm::ActiveValue::Set(app.id),
        status: sea_orm::ActiveValue::Set(Status::Queued.as_str().into()),
        image: sea_orm::ActiveValue::Set(d.image),
        source: sea_orm::ActiveValue::Set("rollback".into()),
        commit_sha: sea_orm::ActiveValue::Set(d.commit_sha),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    deploy::queue(ctx, back.id).await?;
    Ok(Ok(back.id))
}

/// Why a deploy cannot be rolled back to.
pub(crate) const NOT_ROLLBACKABLE: &str =
    "Only an earlier successful deploy can be rolled back to.";

/// Start a job now, the way its schedule does, and go back to the job's
/// page. When it cannot start, that page says why once: a run still going
/// (the skip is recorded), or a source never deployed.
async fn run_now(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    session: Session,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let app = App::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    let deps = Deps::from_ctx(&ctx)?;
    let notice = match deploy::record_run(&deps, app.id, "manual").await {
        Ok(Some(id)) => {
            crate::schedule::start(deps, id);
            // The job page lists the run; a reload there starts nothing.
            return super::navigate(&headers, &format!("/apps/{slug}"));
        }
        Ok(None) => recent(&ctx.db, app.id)
            .await?
            .into_iter()
            .next()
            .and_then(|d| d.error)
            .unwrap_or_default(),
        Err(Error::BadRequest(why)) => why,
        Err(e) => return Err(e),
    };
    let back = super::navigate(&headers, &format!("/apps/{slug}"))?;
    Ok((session.insert(super::apps::NOTICE, &notice)?, back).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/apps/{slug}/deploy", post(deploy))
        .add("/apps/{slug}/run", post(run_now))
        .add("/apps/{slug}/deployments", get(app_deployments))
        .add("/deployments/{id}/rollback", post(rollback))
        .add("/deployments/{id}/cancel", post(cancel))
        .add("/apps/{slug}/delete", post(delete_app))
        .add("/deployments/{id}", get(show))
        .add("/deployments/{id}/stream", get(stream_logs))
}
