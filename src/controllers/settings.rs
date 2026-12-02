//! Settings: the server values (read-only until the install script edits
//! them) and the backup bucket.

use loco_rs::prelude::*;

use crate::views::Views;

use crate::settings::Settings;

const NOT_SET: &str = "Not set";

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    view(&ctx, &v, None, axum::http::StatusCode::OK).await
}

/// The Settings page, with an optional notice about the backup bucket.
///
/// # Errors
/// Database or template failure.
pub async fn view(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: axum::http::StatusCode,
) -> Result<Response> {
    let backups = super::backups::section(ctx, None).await?;
    let s = ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?;
    let html = format::render().view(
        v,
        "settings/show.html",
        data!({
            "section": "general",
            "backups": backups,
            "backup_notice": notice,
            "panel_domain": s.panel_domain.as_deref().unwrap_or(NOT_SET),
            "has_panel_domain": s.panel_domain.is_some(),
            "public_ip": s.public_ip.map_or_else(|| NOT_SET.to_string(), |ip| ip.to_string()),
            "acme_email": s.acme_email.as_deref().unwrap_or(NOT_SET),
            "health_timeout_secs": s.health_timeout_secs,
            "version": env!("CARGO_PKG_VERSION"),
        }),
    )?;
    Ok((status, html).into_response())
}

pub fn routes() -> Routes {
    Routes::new().add("/settings", get(show))
}
