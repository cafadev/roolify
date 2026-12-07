//! Settings > Alerts: the thresholds, and the channels that hear about them.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use std::sync::Arc;

use crate::{
    models::_entities::notify_channels,
    notify::{ChannelForm, Event, Message, Notifier},
    secrets::SecretKey,
    views::Views,
};

/// The Alerts settings page, with an optional notice.
///
/// # Errors
/// Database or template failure.
pub async fn page(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let rules = crate::alerts::rules(&ctx.db).await?;
    let channels: Vec<_> = crate::notify::list(&ctx.db)
        .await?
        .into_iter()
        .map(|c| {
            let sent = c
                .last_sent_at
                .map(|t| t.format("%Y-%m-%d %H:%M").to_string());
            serde_json::json!({"c": c, "sent": sent})
        })
        .collect();
    let html = format::render().view(
        v,
        "settings/alerts.html",
        data!({"section": "alerts", "rules": rules, "channels": channels, "notice": notice}),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, StatusCode::OK).await
}

/// A form of the Alerts page on a page of its own, which the Alerts page
/// opens in the drawer.
async fn form_page(
    ctx: &AppContext,
    v: &Views,
    view: &str,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let rules = crate::alerts::rules(&ctx.db).await?;
    let html = format::render().view(
        v,
        view,
        data!({"section": "alerts", "rules": rules, "notice": notice}),
    )?;
    Ok((status, html).into_response())
}

async fn thresholds(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    form_page(&ctx, &v, THRESHOLDS, None, StatusCode::OK).await
}

async fn new_channel(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    form_page(&ctx, &v, NEW_CHANNEL, None, StatusCode::OK).await
}

const THRESHOLDS: &str = "settings/thresholds.html";
const NEW_CHANNEL: &str = "settings/channel_new.html";

#[derive(Debug, Deserialize)]
struct RulesForm {
    cpu_threshold: String,
    cpu_enabled: Option<String>,
    mem_threshold: String,
    mem_enabled: Option<String>,
    disk_threshold: String,
    disk_enabled: Option<String>,
}

fn percent(v: &str) -> Option<f64> {
    v.trim()
        .parse::<f64>()
        .ok()
        .filter(|p| (1.0..=100.0).contains(p))
}

async fn save(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<RulesForm>,
) -> Result<Response> {
    let rows = [
        ("cpu", &f.cpu_threshold, f.cpu_enabled.is_some()),
        ("mem", &f.mem_threshold, f.mem_enabled.is_some()),
        ("disk", &f.disk_threshold, f.disk_enabled.is_some()),
    ];
    let mut parsed = Vec::new();
    for (metric, raw, on) in rows {
        let Some(p) = percent(raw) else {
            return form_page(
                &ctx,
                &v,
                THRESHOLDS,
                Some("Each threshold is a percent from 1 to 100."),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        };
        parsed.push((metric, p, on));
    }
    for (metric, p, on) in parsed {
        crate::alerts::save_rule(&ctx.db, metric, p, on).await?;
    }
    format::redirect("/settings/alerts")
}

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}

async fn add_channel(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<ChannelForm>,
) -> Result<Response> {
    match f.parse() {
        Err(e) => {
            form_page(
                &ctx,
                &v,
                NEW_CHANNEL,
                Some(e.0),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Ok((name, config)) => {
            let on = f.deploy_success.is_some();
            crate::notify::create(&ctx.db, &key(&ctx)?, &name, &config, on).await?;
            format::redirect("/settings/alerts")
        }
    }
}

async fn channel(ctx: &AppContext, id: i64) -> Result<notify_channels::Model> {
    notify_channels::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)
}

async fn test_channel(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let c = channel(&ctx, id).await?;
    let notifier = ctx
        .shared_store
        .get::<Arc<dyn Notifier>>()
        .ok_or_else(|| Error::string("notifier missing"))?;
    let m = Message {
        event: Event::Test,
        title: "Test from Roolify".into(),
        text: format!("The channel {} works.", c.name),
        url: None,
    };
    let err = crate::notify::send_one(
        &ctx.db,
        &key(&ctx)?,
        notifier.as_ref(),
        &c,
        &m,
        crate::notify::TIMEOUT,
    )
    .await?;
    let notice = err.map_or_else(
        || format!("Sent a test message to {}.", c.name),
        |e| format!("{} did not take the test message: {e}", c.name),
    );
    page(&ctx, &v, Some(&notice), StatusCode::OK).await
}

async fn delete_channel(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    notify_channels::Entity::delete_by_id(id)
        .exec(&ctx.db)
        .await?;
    format::redirect("/settings/alerts")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/alerts", get(show))
        .add("/settings/alerts", post(save))
        .add("/settings/alerts/thresholds", get(thresholds))
        .add("/settings/channels/new", get(new_channel))
        .add("/settings/channels", post(add_channel))
        .add("/settings/channels/{id}/test", post(test_channel))
        .add("/settings/channels/{id}/delete", post(delete_channel))
}
