//! A shell in a component's running container, over a WebSocket, and the
//! record of who opened one.
//!
//! The socket is a GET, which the forgery middleware lets through, so it
//! checks the same rules itself: the request comes from the panel's own
//! origin and carries the page's authenticity token. A browser WebSocket
//! cannot set headers, and a URL ends up in request logs, so the token
//! rides as a subprotocol: `Sec-WebSocket-Protocol: roolify.terminal,
//! <token>`. The container is resolved here from the component's live
//! deployment; the browser never names one.

use std::sync::Arc;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Query,
    },
    http::{HeaderMap, StatusCode},
};
use futures_util::{future::ready, SinkExt, StreamExt};
use loco_rs::{
    controller::middleware::forgery_protection::{is_cross_site, CsrfToken},
    prelude::*,
};
use serde::Deserialize;

use crate::{
    engine::Engine,
    models::{_entities::deployments, apps, terminal_sessions, users},
    terminal::{self, Input, Out, Sessions},
    views::Views,
};

/// The subprotocol the terminal speaks; the browser offers it beside the token.
const PROTOCOL: &str = "roolify.terminal";

/// Whether the request offers a valid authenticity token as a subprotocol.
fn token_offered(headers: &HeaderMap, csrf: &CsrfToken) -> bool {
    headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .any(|t| t != PROTOCOL && csrf.verify(t))
}

/// The component's container, if it runs: the one its live deployment
/// started.
async fn running_container(
    ctx: &AppContext,
    engine: &dyn Engine,
    app: &apps::Model,
) -> Result<Option<String>> {
    let Some(id) = app.current_deployment_id else {
        return Ok(None);
    };
    let Some(name) = deployments::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .and_then(|d| d.container_name)
    else {
        return Ok(None);
    };
    let running = tokio::time::timeout(crate::status::INSPECT_TIMEOUT, engine.is_running(&name))
        .await
        .is_ok_and(|r| r.unwrap_or(false));
    Ok(running.then_some(name))
}

/// The Docker of the server the component runs on.
async fn engine(ctx: &AppContext, app: &apps::Model) -> Result<Arc<dyn Engine>> {
    Ok(crate::deploy::Deps::from_ctx(ctx)?
        .for_app(app)
        .await?
        .engine)
}

/// The signed-in user. The session middleware already turned away anyone
/// else; this is the user the session record names.
///
/// ROLES: once roles land, this also requires Developer or above.
async fn member(ctx: &AppContext, session: &Session) -> Result<users::Model> {
    let pid = session
        .user_id()
        .ok_or(Error::Unauthorized(String::new()))?;
    users::Model::find_by_pid(&ctx.db, &pid)
        .await
        .map_err(|_| Error::Unauthorized(String::new()))
}

async fn page(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    session: Session,
    Path(slug): Path<String>,
) -> Result<Response> {
    let user = member(&ctx, &session).await?;
    let (app, mut data) = super::apps::page(&ctx, &slug, "terminal").await?;
    if let Some(r) = super::session::locked(user.role(), &app) {
        return Ok(r);
    }
    let engine = engine(&ctx, &app).await?;
    data["running"] = serde_json::json!(running_container(&ctx, engine.as_ref(), &app)
        .await?
        .is_some());
    data["busy"] = serde_json::json!(crate::runtime::busy(&ctx.db, &app).await?);
    data["idle_minutes"] = serde_json::json!(terminal::IDLE.as_secs() / 60);
    data["max_sessions"] = serde_json::json!(terminal::MAX_SESSIONS);
    format::render().view(&v, "apps/terminal.html", data)
}

#[derive(Deserialize)]
struct Open {
    #[serde(default = "default_cols")]
    cols: u16,
    #[serde(default = "default_rows")]
    rows: u16,
}

const fn default_cols() -> u16 {
    80
}

const fn default_rows() -> u16 {
    24
}

fn refuse(status: StatusCode, why: &'static str) -> Response {
    (status, why).into_response()
}

/// A browser message: bytes are keys, text is `{"cols":…,"rows":…}`.
fn input(msg: Message) -> Option<Input> {
    #[derive(Deserialize)]
    struct Size {
        cols: u16,
        rows: u16,
    }
    match msg {
        Message::Binary(keys) => Some(Input::Keys(keys.to_vec())),
        Message::Pong(_) => Some(Input::Alive),
        Message::Text(t) => serde_json::from_str::<Size>(&t)
            .ok()
            .map(|s| Input::Resize {
                cols: s.cols.clamp(1, 500),
                rows: s.rows.clamp(1, 500),
            }),
        _ => None,
    }
}

async fn socket(
    State(ctx): State<AppContext>,
    session: Session,
    csrf: CsrfToken,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(open): Query<Open>,
    upgrade: std::result::Result<
        WebSocketUpgrade,
        axum::extract::ws::rejection::WebSocketUpgradeRejection,
    >,
) -> Result<Response> {
    if is_cross_site(&headers, &[]) || !token_offered(&headers, &csrf) {
        return Ok(refuse(
            StatusCode::FORBIDDEN,
            "the authenticity token is missing or invalid",
        ));
    }
    let user = member(&ctx, &session).await?;
    let app = apps::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(r) = super::session::locked(user.role(), &app) {
        return Ok(r);
    }
    let engine = engine(&ctx, &app).await?;
    let Some(container) = running_container(&ctx, engine.as_ref(), &app).await? else {
        return Ok(refuse(StatusCode::CONFLICT, "the component is not running"));
    };
    let sessions = ctx
        .shared_store
        .get::<Sessions>()
        .ok_or_else(|| Error::string("terminal sessions missing"))?;
    let Some(place) = sessions.try_open() else {
        return Ok(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "too many terminals are open",
        ));
    };
    let upgrade = match upgrade {
        Ok(u) => u,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let (cols, rows) = (open.cols.clamp(1, 500), open.rows.clamp(1, 500));
    Ok(upgrade
        .protocols([PROTOCOL])
        .max_message_size(terminal::MAX_MESSAGE)
        .on_upgrade(move |ws| async move {
            let _place = place;
            serve(
                ctx,
                engine,
                ws,
                &user.email,
                &app.slug,
                &container,
                cols,
                rows,
            )
            .await;
        }))
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    ctx: AppContext,
    engine: Arc<dyn Engine>,
    ws: WebSocket,
    email: &str,
    component: &str,
    container: &str,
    cols: u16,
    rows: u16,
) {
    let (sink, stream) = ws.split();
    let mut sink = sink.with(|o: Out| {
        ready(Ok::<_, axum::Error>(match o {
            Out::Bytes(b) => Message::Binary(b.into()),
            Out::Ping => Message::Ping(axum::body::Bytes::new()),
        }))
    });
    let shell = match terminal::open_shell(engine.as_ref(), container, cols, rows).await {
        Ok(Some(shell)) => shell,
        Ok(None) => {
            let _ = sink
                .send(Out::Bytes(b"This image has no shell.\r\n".to_vec()))
                .await;
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, component, "terminal could not start a shell");
            let _ = sink
                .send(Out::Bytes(b"The shell could not start.\r\n".to_vec()))
                .await;
            return;
        }
    };
    let record = match terminal_sessions::open(&ctx.db, email, component).await {
        Ok(r) => r,
        Err(e) => {
            // No shell without a record of who opened it.
            tracing::warn!(error = %e, "terminal session not recorded; closing it");
            shell.hang_up(engine.as_ref()).await;
            return;
        }
    };
    let _live = ctx
        .shared_store
        .get::<Sessions>()
        .map(|s| s.mark_live(record.id));
    let input = stream.filter_map(|m| ready(m.ok().and_then(input)));
    let end = terminal::pump(
        engine.as_ref(),
        shell,
        input,
        &mut sink,
        terminal::Limits::default(),
    )
    .await;
    tracing::info!(component, user = email, ?end, "terminal session ended");
    if let Err(e) = terminal_sessions::close(&ctx.db, record.id).await {
        tracing::warn!(error = %e, "terminal session end not recorded");
    }
    let _ = sink.close().await;
}

/// Settings > Terminal: the last sessions, newest first.
async fn sessions(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let sessions = ctx
        .shared_store
        .get::<Sessions>()
        .ok_or_else(|| Error::string("terminal sessions missing"))?;
    let mut list = terminal_sessions::recent(&ctx.db).await?;
    for row in &mut list {
        row.live = sessions.is_live(row.id);
    }
    format::render().view(
        &v,
        "settings/terminal.html",
        data!({"section": "terminal", "sessions": list, "shown": terminal_sessions::SHOWN}),
    )
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/apps/{slug}/terminal", get(page))
        .add("/apps/{slug}/terminal/ws", get(socket))
        .add("/settings/terminal", get(sessions))
}
