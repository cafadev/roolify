//! Settings > Alerts: the thresholds, and the channels that hear about them.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::views::Views;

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
    let html = format::render().view(
        v,
        "settings/alerts.html",
        data!({"section": "alerts", "rules": rules, "notice": notice}),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, StatusCode::OK).await
}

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
            return page(
                &ctx,
                &v,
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

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/alerts", get(show))
        .add("/settings/alerts", post(save))
}
