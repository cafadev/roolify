//! Settings > Registries: the logins image pulls send to private registries.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{registry, secrets::SecretKey, views::Views};

async fn page(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let rows: Vec<_> = registry::list(&ctx.db)
        .await?
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.id, "host": r.host, "username": r.username,
                "updated": r.updated_at.format("%Y-%m-%d").to_string(),
            })
        })
        .collect();
    let html = format::render().view(
        v,
        "settings/registries.html",
        data!({"section": "registries", "registries": rows, "notice": notice}),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, StatusCode::OK).await
}

#[derive(Deserialize)]
struct NewLogin {
    #[serde(default)]
    host: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

async fn save(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<NewLogin>,
) -> Result<Response> {
    let Some(host) = registry::normalize_host(&f.host) else {
        let msg = "The registry is a host name, such as ghcr.io or registry.example.com:5000.";
        return page(&ctx, &v, Some(msg), StatusCode::UNPROCESSABLE_ENTITY).await;
    };
    let username = f.username.trim();
    if username.is_empty() || f.password.is_empty() {
        let msg = "A login needs a username and a password or token.";
        return page(&ctx, &v, Some(msg), StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    registry::save(&ctx.db, &key, &host, username, &f.password).await?;
    format::redirect("/settings/registries")
}

async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    registry::delete(&ctx.db, id).await?;
    format::redirect("/settings/registries")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/registries", get(show))
        .add("/settings/registries", post(save))
        .add("/settings/registries/{id}/delete", post(remove))
}
