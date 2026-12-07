//! A component's Logs tab, its live tail, and the Start, Stop and Restart
//! buttons. Logs can hold secrets an App prints, so all of it needs a
//! Developer, like the terminal (see `session::required_role`).

use std::{convert::Infallible, time::Duration};

use axum::{
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
};
use chrono::{DateTime, Utc};
use futures_util::{stream, Stream, StreamExt};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::deployments::escape;
use crate::{
    deploy::Deps,
    engine::LogLine,
    models::apps,
    runtime::{self, Action, Target},
    views::Views,
};

fn nanos(t: DateTime<Utc>) -> i64 {
    t.timestamp_nanos_opt().unwrap_or_default()
}

fn line_html(l: &LogLine) -> String {
    format!("<span class=\"line\">{}\n</span>", escape(&l.text))
}

/// The Logs tab: the last [`runtime::TAIL`] lines, then new ones live
/// while a container runs. A `notice` says why an action did not happen.
async fn logs_view(
    ctx: &AppContext,
    v: &Views,
    slug: &str,
    notice: Option<&str>,
) -> Result<Response> {
    let (app, mut data) = super::apps::page(ctx, slug, "logs").await?;
    data["notice"] = serde_json::json!(notice);
    data["busy"] = serde_json::json!(runtime::busy(&ctx.db, &app).await?);
    let deps = Deps::from_ctx(ctx)?.for_app(&app).await?;
    let before = Utc::now();
    match runtime::targets(&deps, &app).await {
        Ok(targets) => {
            let lines = runtime::tail(&deps, &targets, runtime::TAIL).await?;
            let since = lines.last().map_or(before, |l| l.at);
            data["running"] = serde_json::json!(runtime::running(&deps, &targets).await?);
            data["since"] = serde_json::json!(nanos(since));
            data["lines"] = serde_json::json!(lines.iter().map(|l| &l.text).collect::<Vec<_>>());
        }
        Err(Error::BadRequest(why)) => data["why"] = serde_json::json!(why),
        Err(e) => return Err(e),
    }
    let html = format::render().view(v, "apps/logs.html", data)?;
    let status = if notice.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    Ok((status, html).into_response())
}

async fn page(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    logs_view(&ctx, &v, &slug, None).await
}

#[derive(Deserialize)]
struct StreamQuery {
    since: Option<i64>,
}

struct Tail {
    deps: Deps,
    targets: Vec<Target>,
    /// Where each target's next read starts.
    since: Vec<DateTime<Utc>>,
    first: bool,
    ended: bool,
}

/// Every [`runtime::POLL`], the lines printed since the last read. It ends
/// with a `done` event once no container runs, or when Docker fails.
fn follow(state: Tail) -> impl Stream<Item = Result<Event, Infallible>> {
    stream::unfold(state, |mut s| async move {
        if s.ended {
            return None;
        }
        if !s.first {
            tokio::time::sleep(runtime::POLL).await;
        }
        s.first = false;
        // Asked before the read, so the last lines of a stop still arrive.
        let running = runtime::running(&s.deps, &s.targets).await;
        let mut events = Vec::new();
        match runtime::since(&s.deps, &s.targets, &mut s.since).await {
            Ok(lines) => {
                events.extend(lines.iter().map(|l| {
                    Event::default()
                        .id(nanos(l.at).to_string())
                        .data(line_html(l))
                }));
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not read runtime logs");
                events.push(Event::default().data(line_html(&LogLine {
                    at: Utc::now(),
                    stderr: true,
                    text: "[roolify] reading the logs failed; reload the page to try again".into(),
                })));
                s.ended = true;
            }
        }
        if !matches!(running, Ok(true)) {
            s.ended = true;
        }
        if s.ended {
            events.push(Event::default().event("done").data(""));
        }
        Some((stream::iter(events.into_iter().map(Ok)), s))
    })
    .flatten()
}

async fn stream_logs(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    Query(q): Query<StreamQuery>,
    headers: HeaderMap,
) -> Result<Response> {
    // A reconnect sends the last event's id: resume after the later one.
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let since = q
        .since
        .max(last_event_id)
        .map_or_else(Utc::now, DateTime::from_timestamp_nanos);
    let app = apps::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    let deps = Deps::from_ctx(&ctx)?.for_app(&app).await?;
    let targets = match runtime::targets(&deps, &app).await {
        Ok(t) => t,
        Err(Error::BadRequest(why)) => return Ok((StatusCode::NOT_FOUND, why).into_response()),
        Err(e) => return Err(e),
    };
    let body = follow(Tail {
        deps,
        since: vec![since; targets.len()],
        targets,
        first: true,
        ended: false,
    });
    Ok(Sse::new(body)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

/// Start, stop or restart, then show the Logs tab; a refusal shows it with
/// the reason.
async fn control(
    ctx: &AppContext,
    v: &Views,
    member: &super::session::Member,
    slug: &str,
    action: Action,
    headers: &HeaderMap,
) -> Result<Response> {
    let app = apps::Model::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    let deps = Deps::from_ctx(ctx)?.for_app(&app).await?;
    match runtime::act(&deps, &app, action).await {
        Ok(()) => super::navigate(headers, &format!("/apps/{slug}/logs")),
        Err(Error::BadRequest(why)) => logs_view(ctx, v, slug, Some(&why)).await,
        Err(e) => Err(e),
    }
}

async fn start(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: super::session::Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    control(&ctx, &v, &member, &slug, Action::Start, &headers).await
}

async fn stop(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: super::session::Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    control(&ctx, &v, &member, &slug, Action::Stop, &headers).await
}

async fn restart(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: super::session::Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    control(&ctx, &v, &member, &slug, Action::Restart, &headers).await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/apps/{slug}/logs", get(page))
        .add("/apps/{slug}/logs/stream", get(stream_logs))
        .add("/apps/{slug}/start", post(start))
        .add("/apps/{slug}/stop", post(stop))
        .add("/apps/{slug}/restart", post(restart))
}
