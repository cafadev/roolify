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

/// The page without Docker's numbers: they come from [`usage`] after it
/// shows, so a slow `docker system df` never holds the page.
async fn page(
    ctx: &AppContext,
    v: &Views,
    server: Option<i64>,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    if let Some(id) = server {
        servers::Entity::find_by_id(id)
            .one(&ctx.db)
            .await?
            .ok_or(Error::NotFound)?;
    }
    let all = servers::all(&ctx.db).await?;
    let html = format::render().view(
        v,
        "settings/disk.html",
        data!({
            "section": "disk", "servers": all, "selected": server.unwrap_or(0),
            "q": server.map(|id| format!("?server={id}")).unwrap_or_default(),
            "notice": notice,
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

/// Docker's usage on the chosen server, as a fragment for the page. A
/// failure is a tile that says so, with 200, so htmx swaps it in.
async fn usage(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Query(w): Query<Which>,
) -> Result<Response> {
    let (rows, error) = match aimed(&ctx, w.server).await {
        Ok((deps, _)) => match crate::disk::usage(&deps).await {
            Ok(rows) => (rows, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        },
        Err(Error::NotFound) => return Err(Error::NotFound),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    format::render().view(
        &v,
        "settings/_disk_usage.html",
        data!({ "rows": rows, "error": error }),
    )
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
        .add("/settings/disk/usage", get(usage))
        .add("/settings/disk/clean", post(clean))
}
