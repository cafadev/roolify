//! Settings > Log drains: where App logs are forwarded.

use std::sync::Arc;

use axum::http::StatusCode;
use loco_rs::prelude::*;

use crate::{
    drains::{DrainForm, Entry, Shipper},
    engine::LogLine,
    models::_entities::log_drains,
    secrets::SecretKey,
    views::Views,
};

async fn page(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let drains: Vec<_> = crate::drains::list(&ctx.db)
        .await?
        .into_iter()
        .map(|d| {
            let sent = d
                .last_sent_at
                .map(|t| t.format("%Y-%m-%d %H:%M").to_string());
            serde_json::json!({"d": d, "sent": sent})
        })
        .collect();
    let html = format::render().view(
        v,
        "settings/log_drains.html",
        data!({"section": "log_drains", "drains": drains, "notice": notice}),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, StatusCode::OK).await
}

const NEW: &str = "settings/drain_new.html";

/// The add-a-drain form, opened in the drawer from the Log drains page.
async fn new(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    super::settings::form_page(
        &v,
        NEW,
        "log_drains",
        serde_json::json!({}),
        None,
        StatusCode::OK,
    )
}

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}

async fn add(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<DrainForm>,
) -> Result<Response> {
    match f.parse() {
        Err(e) => super::settings::form_page(
            &v,
            NEW,
            "log_drains",
            serde_json::json!({}),
            Some(e.0),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        Ok((name, config)) => {
            crate::drains::create(&ctx.db, &key(&ctx)?, &name, &config).await?;
            format::redirect("/settings/log-drains")
        }
    }
}

async fn drain(ctx: &AppContext, id: i64) -> Result<log_drains::Model> {
    log_drains::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)
}

async fn test(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let d = drain(&ctx, id).await?;
    let shipper = ctx
        .shared_store
        .get::<Arc<dyn Shipper>>()
        .ok_or_else(|| Error::string("log shipper missing"))?;
    let line = Entry {
        app: "roolify".into(),
        container: "test".into(),
        line: LogLine {
            at: chrono::Utc::now(),
            stderr: false,
            text: format!("Test from Roolify: the drain {} works.", d.name),
        },
    };
    let err = crate::drains::send_one(
        &ctx.db,
        &key(&ctx)?,
        shipper.as_ref(),
        &d,
        &[line],
        crate::drains::TIMEOUT,
    )
    .await?;
    let notice = err.map_or_else(
        || format!("Sent a test line to {}.", d.name),
        |e| format!("{} did not take the test line: {e}", d.name),
    );
    page(&ctx, &v, Some(&notice), StatusCode::OK).await
}

async fn delete(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    log_drains::Entity::delete_by_id(id).exec(&ctx.db).await?;
    format::redirect("/settings/log-drains")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/log-drains", get(show))
        .add("/settings/log-drains", post(add))
        .add("/settings/log-drains/new", get(new))
        .add("/settings/log-drains/{id}/test", post(test))
        .add("/settings/log-drains/{id}/delete", post(delete))
}
