//! Settings > Update: compare with the latest release and install it.

use axum::http::StatusCode;
use loco_rs::prelude::*;

use crate::{
    settings::Settings,
    update::{self, Paths},
    views::Views,
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");

fn settings(ctx: &AppContext) -> Result<Settings> {
    ctx.shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    updating: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let (available, error) = if updating.is_some() {
        (None, None)
    } else {
        match update::check(&settings(ctx)?.release_api, CURRENT).await {
            Ok(a) => (a.map(|a| a.tag), None),
            Err(e) => (None, Some(e.to_string())),
        }
    };
    let html = format::render().view(
        v,
        "settings/update.html",
        data!({
            "section": "update", "current": CURRENT, "available": available,
            "error": error, "notice": notice, "updating": updating,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, None, StatusCode::OK).await
}

async fn apply(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let refuse = |msg: String| {
        let (ctx, v) = (ctx.clone(), v.clone());
        async move { page(&ctx, &v, Some(&msg), None, StatusCode::UNPROCESSABLE_ENTITY).await }
    };
    // Only the unit install.sh writes brings the panel back after the exit
    // (Restart=always) and rolls it back; it sets this. INVOCATION_ID was not
    // enough: any systemd service has it, CI runners included.
    if std::env::var_os("ROOLIFY_SELF_UPDATE").is_none() {
        return refuse("Self-update needs the systemd service that install.sh sets up.".into())
            .await;
    }
    let s = settings(&ctx)?;
    let available = match update::check(&s.release_api, CURRENT).await {
        Ok(Some(a)) => a,
        Ok(None) => return refuse("This is already the latest version.".into()).await,
        Err(e) => return refuse(e.to_string()).await,
    };
    let paths = Paths::current(&s.data_dir)?;
    if let Err(e) = update::apply(&ctx.db, update::PUBLIC_KEY, &available, &paths, CURRENT).await {
        return refuse(format!(
            "The update stopped before changing anything it could not undo: {e}"
        ))
        .await;
    }
    tracing::info!(tag = %available.tag, "updated; restarting");
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        std::process::exit(0);
    });
    page(&ctx, &v, None, Some(&available.tag), StatusCode::OK).await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/update", get(show))
        .add("/settings/update", post(apply))
}
