//! Settings, read-only until the install script (plan 6) edits them.

use loco_rs::prelude::*;

use crate::settings::Settings;

const NOT_SET: &str = "Not set";

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
) -> Result<Response> {
    let s = ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?;
    format::render().view(
        &v,
        "settings/show.html",
        data!({
            "panel_domain": s.panel_domain.as_deref().unwrap_or(NOT_SET),
            "has_panel_domain": s.panel_domain.is_some(),
            "public_ip": s.public_ip.map_or_else(|| NOT_SET.to_string(), |ip| ip.to_string()),
            "acme_email": s.acme_email.as_deref().unwrap_or(NOT_SET),
            "health_timeout_secs": s.health_timeout_secs,
            "version": env!("CARGO_PKG_VERSION"),
        }),
    )
}

pub fn routes() -> Routes {
    Routes::new().add("/settings", get(show))
}
