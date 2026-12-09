//! The audit log as requests write it, and Settings > Audit log, which
//! lists it for Admins.
//!
//! One middleware, [`layer`], writes a row for every change a member or an
//! API token makes: any request other than GET, HEAD or OPTIONS that
//! succeeds (status under 400). It names the route (`POST
//! /apps/{slug}/env`) and the values of its path (`blog`), never the body,
//! so no password, variable value or token reaches the log. Handlers say
//! who is acting with [`actor`], and may name the action or the target
//! better with [`action`] and [`target`]; a handler that names its action
//! is recorded whatever its status, which is how a failed sign-in is.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use axum::{
    extract::{ConnectInfo, FromRequestParts, MatchedPath, RawPathParams, Request},
    http::{HeaderMap, Method},
    middleware::Next,
};
use loco_rs::prelude::*;
use serde_json::json;

use crate::{models::audit_events, views::Views};

/// The MCP endpoint: every message is a POST, reads included, so only the
/// tools that change something are recorded, by name (see `mcp::call`).
const MCP: &str = "/api/mcp";

#[derive(Default)]
struct Note {
    skip: bool,
    actor: Option<String>,
    action: Option<String>,
    target: Option<String>,
    ip: Option<String>,
}

tokio::task_local! {
    static NOTE: Arc<Mutex<Note>>;
}

fn note(f: impl FnOnce(&mut Note)) {
    let _ = NOTE.try_with(|n| {
        if let Ok(mut n) = n.lock() {
            f(&mut n);
        }
    });
}

/// Who is acting in this request: a member's email, or a token's name and
/// its owner's.
pub fn actor(who: impl Into<String>) {
    let who = who.into();
    note(|n| n.actor = Some(who));
}

/// This POST changes nothing (a connection test, a preview): no row,
/// unless the handler names an action.
pub fn skip() {
    note(|n| n.skip = true);
}

/// Name what this request does; it is then recorded whatever its status.
pub fn action(what: impl Into<String>) {
    let what = what.into();
    note(|n| n.action = Some(what));
}

/// Name what this request acts on, in place of its path's values.
pub fn target(on: impl Into<String>) {
    let on = on.into();
    note(|n| n.target = Some(on));
}

/// Write one more row now, for one of several things this request makes
/// (an import makes many), under the request's actor and address. Outside
/// a request, or before the actor is known, nothing is written.
pub async fn also(db: &sea_orm::DatabaseConnection, action: &str, target: &str) {
    let Ok(Some((who, ip))) = NOTE.try_with(|n| {
        n.lock()
            .ok()
            .and_then(|n| n.actor.clone().map(|a| (a, n.ip.clone())))
    }) else {
        return;
    };
    if let Err(e) = audit_events::record(db, &who, action, target, ip.as_deref()).await {
        tracing::warn!(error = %e, action, "could not write the audit log");
    }
}

/// The client's address: the last `X-Forwarded-For` hop, which Caddy in
/// front of the panel writes from the connection it took (it trusts no
/// earlier hop), else the peer of a direct TCP connection.
fn client_ip(headers: &HeaderMap, peer: Option<&ConnectInfo<SocketAddr>>) -> Option<String> {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| peer.map(|c| c.0.ip().to_string()))
}

/// Records the request once it is answered; see the module docs.
pub async fn layer(ctx: AppContext, req: Request, next: Next) -> Response {
    let (mut parts, body) = req.into_parts();
    let method = parts.method.clone();
    let route = parts
        .extensions
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string());
    // A path's token (an invite link) is a credential: never its value.
    let values: Vec<String> = RawPathParams::from_request_parts(&mut parts, &())
        .await
        .map(|p| {
            p.iter()
                .filter(|(k, _)| *k != "token")
                .map(|(_, v)| v.to_string())
                .collect()
        })
        .unwrap_or_default();
    let ip = client_ip(&parts.headers, parts.extensions.get());
    let slot = Arc::new(Mutex::new(Note {
        ip: ip.clone(),
        ..Note::default()
    }));
    let res = NOTE
        .scope(slot.clone(), next.run(Request::from_parts(parts, body)))
        .await;
    let n = std::mem::take(
        &mut *slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let Some(who) = n.actor else {
        return res;
    };
    let change = !n.skip
        && !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS)
        && res.status().as_u16() < 400
        && route.as_deref() != Some(MCP);
    let Some(what) = n
        .action
        .or_else(|| change.then(|| format!("{method} {}", route.as_deref().unwrap_or_default())))
    else {
        return res;
    };
    let on = n.target.unwrap_or_else(|| values.join(" "));
    if let Err(e) = audit_events::record(&ctx.db, &who, &what, &on, ip.as_deref()).await {
        tracing::warn!(error = %e, action = %what, "could not write the audit log");
    }
    res
}

/// Settings > Audit log: the last rows the filter matches, newest first.
async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Query(f): Query<audit_events::Filter>,
) -> Result<Response> {
    let rows: Vec<_> = audit_events::matching(&ctx.db, &f, Some(audit_events::SHOWN))
        .await?
        .into_iter()
        .map(|e| {
            json!({
                "at": e.created_at.format("%Y-%m-%d %H:%M:%S").to_string(),
                "actor": e.actor, "action": e.action, "target": e.target, "ip": e.ip,
            })
        })
        .collect();
    format::render().view(
        &v,
        "settings/audit.html",
        data!({
            "section": "audit", "events": rows, "filter": f,
            "shown": audit_events::SHOWN, "kept_days": audit_events::KEPT_DAYS,
        }),
    )
}

/// Every row the filter matches, newest first, as CSV for a spreadsheet.
async fn export(
    State(ctx): State<AppContext>,
    Query(f): Query<audit_events::Filter>,
) -> Result<Response> {
    let rows = audit_events::matching(&ctx.db, &f, None).await?;
    // Who took a copy of the log is itself in the log.
    action("export the audit log");
    let mut csv = String::from("when_utc,who,action,target,ip\r\n");
    for e in rows {
        let at = e.created_at.format("%Y-%m-%d %H:%M:%S").to_string();
        let line = [
            at.as_str(),
            &e.actor,
            &e.action,
            &e.target,
            e.ip.as_deref().unwrap_or_default(),
        ]
        .map(cell)
        .join(",");
        csv.push_str(&line);
        csv.push_str("\r\n");
    }
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"roolify-audit.csv\"",
            ),
        ],
        csv,
    )
        .into_response())
}

/// One quoted CSV cell. A spreadsheet runs a cell that starts with `=`,
/// `+`, `-`, `@`, a tab or a carriage return as a formula, and anyone can
/// type an email into the sign-in form: such a cell gets a leading `'`.
#[must_use]
pub fn cell(v: &str) -> String {
    let v = if v.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{v}")
    } else {
        v.to_string()
    };
    format!("\"{}\"", v.replace('"', "\"\""))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/audit", get(show))
        .add("/settings/audit.csv", get(export))
}
