//! A server's Swarm page: turn Swarm on, then the join command for worker
//! nodes and the nodes. Under /settings, so Admin only. The join token is
//! read from the manager on each visit: never stored, never logged.

use axum::http::StatusCode;
use loco_rs::prelude::*;

use crate::{deploy::Deps, models::servers, views::Views};

async fn server_or_404(ctx: &AppContext, id: i64) -> Result<servers::Model> {
    servers::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    server: &servers::Model,
    notice: Option<String>,
    status: StatusCode,
) -> Result<Response> {
    let mut data = data!({
        "section": "servers", "server": {"id": server.id, "name": server.name, "host": server.host, "swarm": server.swarm},
        "notice": notice,
    });
    if server.swarm {
        let state = match Deps::from_ctx(ctx)?.on(Some(server.clone())).await {
            Ok(on) => on.engine.swarm().await,
            Err(e) => Err(e),
        };
        match state {
            Ok(Some(s)) => {
                data["join"] = serde_json::json!(crate::swarm::join_command(&s));
                data["nodes"] = serde_json::json!(s.nodes);
            }
            Ok(None) => data["error"] = serde_json::json!("This server no longer manages a Swarm."),
            Err(e) => data["error"] = serde_json::json!(format!("Could not read the Swarm: {e}")),
        }
    }
    let html = format::render().view(v, "settings/swarm.html", data)?;
    // The join token must not stay in a browser or proxy cache.
    Ok((
        status,
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        html,
    )
        .into_response())
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let server = server_or_404(&ctx, id).await?;
    page(&ctx, &v, &server, None, StatusCode::OK).await
}

/// The turn-on step, opened in the drawer from the Swarm page.
fn on_page(
    v: &Views,
    server: &servers::Model,
    notice: Option<String>,
    status: StatusCode,
) -> Result<Response> {
    let html = format::render().view(
        v,
        "settings/swarm_on.html",
        data!({
            "section": "servers", "server": {"id": server.id, "name": server.name},
            "notice": notice,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn turn_on_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let server = server_or_404(&ctx, id).await?;
    on_page(&v, &server, None, StatusCode::OK)
}

async fn turn_on(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let server = server_or_404(&ctx, id).await?;
    match crate::swarm::turn_on(&Deps::from_ctx(&ctx)?, &server).await {
        Ok(()) => format::redirect(&format!("/settings/servers/{id}/swarm")),
        Err(e) => {
            let why = match e {
                Error::BadRequest(m) => m,
                other => format!("Could not turn on Swarm: {other}"),
            };
            on_page(&v, &server, Some(why), StatusCode::UNPROCESSABLE_ENTITY)
        }
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/servers/{id}/swarm", get(show))
        .add("/settings/servers/{id}/swarm", post(turn_on))
        .add("/settings/servers/{id}/swarm/on", get(turn_on_form))
}
