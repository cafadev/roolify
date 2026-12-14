//! Settings > Servers > Coolify leftovers: what Coolify leaves on the
//! panel host or a server. Reads only.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{models::servers, views::Views};

const PAGE: &str = "settings/leftovers.html";

#[derive(Deserialize, Default)]
struct Pick {
    #[serde(default)]
    server: Option<i64>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    token: String,
}

async fn page(ctx: &AppContext, v: &Views, p: Pick) -> Result<Response> {
    let name = match p.server {
        None => "this server".to_string(),
        Some(id) => {
            servers::Entity::find_by_id(id)
                .one(&ctx.db)
                .await?
                .ok_or(Error::NotFound)?
                .name
        }
    };
    // The token is used for this read only, and never shown back.
    let backups = if p.token.trim().is_empty() {
        Ok(None)
    } else {
        match crate::import::coolify::base_url(&p.url) {
            Ok(base) => crate::import::coolify::backups(base, &p.token)
                .await
                .map(Some),
            Err(e) => Err(e),
        }
    };
    let (report, error) = match backups {
        Ok(b) => match crate::leftovers::report(ctx, p.server, b).await {
            Ok(r) => (Some(r), None),
            Err(e) => (None, Some(e)),
        },
        Err(e) => (None, Some(e)),
    };
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let html = format::render().view(
        v,
        PAGE,
        data!({
            "section": "servers", "server": p.server, "name": name, "url": p.url,
            "report": report, "error": error,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Query(p): Query<Pick>,
) -> Result<Response> {
    page(
        &ctx,
        &v,
        Pick {
            token: String::new(),
            ..p
        },
    )
    .await
}

async fn with_backups(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(p): Form<Pick>,
) -> Result<Response> {
    page(&ctx, &v, p).await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/servers/coolify-leftovers", get(show))
        .add("/settings/servers/coolify-leftovers", post(with_backups))
}
