//! Settings > Disk: what Docker keeps on each server, and a cleanup that
//! leaves every image a deployment names.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{deploy::Deps, models::servers, views::Views};

#[derive(Debug, Default, Deserialize)]
struct Which {
    /// A server's id; none is the panel host.
    server: Option<i64>,
}

/// The panel's deps aimed at the chosen server.
async fn aimed(ctx: &AppContext, server: Option<i64>) -> Result<(Deps, Option<servers::Model>)> {
    let server = match server {
        Some(id) => Some(
            servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
                .ok_or(Error::NotFound)?,
        ),
        None => None,
    };
    let deps = Deps::from_ctx(ctx)?.on(server.clone()).await?;
    Ok((deps, server))
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    server: Option<i64>,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let all = servers::all(&ctx.db).await?;
    let (rows, error) = match aimed(ctx, server).await {
        Ok((deps, _)) => match crate::disk::usage(&deps).await {
            Ok(rows) => (rows, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        },
        Err(Error::NotFound) => return Err(Error::NotFound),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let html = format::render().view(
        v,
        "settings/disk.html",
        data!({
            "section": "disk", "servers": all, "selected": server.unwrap_or(0),
            "q": server.map(|id| format!("?server={id}")).unwrap_or_default(), "rows": rows,
            "error": error, "notice": notice,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Query(w): Query<Which>,
) -> Result<Response> {
    page(&ctx, &v, w.server, None, StatusCode::OK).await
}

async fn clean(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Query(w): Query<Which>,
) -> Result<Response> {
    let outcome = match aimed(&ctx, w.server).await {
        Ok((deps, _)) => crate::disk::clean(&deps).await,
        Err(e) => Err(e),
    };
    let (notice, status) = match outcome {
        Ok(c) => {
            let n = c.images.len();
            let images = if n == 1 { "image" } else { "images" };
            let cache = if c.cache.is_empty() {
                String::new()
            } else {
                format!(" ({})", c.cache.trim())
            };
            (
                format!("Removed {n} {images} and the build cache{cache}."),
                StatusCode::OK,
            )
        }
        Err(Error::BadRequest(why)) => (why, StatusCode::CONFLICT),
        Err(Error::NotFound) => return Err(Error::NotFound),
        Err(e) => (format!("The cleanup failed: {e}"), StatusCode::BAD_GATEWAY),
    };
    page(&ctx, &v, w.server, Some(&notice), status).await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/disk", get(show))
        .add("/settings/disk/clean", post(clean))
}
