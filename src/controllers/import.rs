//! Settings > Import: read another platform, preview what it becomes,
//! make what the Admin picks, on this server or one it manages. Admin-only
//! through `/settings`. A credential is used for the one read and dropped;
//! variable values never reach the browser.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::session::Member;
use crate::{
    import::{self, Plan, Source},
    views::Views,
};

async fn page(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    let sources: Vec<_> = import::Source::ALL
        .into_iter()
        .filter(|s| s.available())
        .map(|s| serde_json::json!({"key": s.as_str(), "label": s.label(), "blurb": s.blurb()}))
        .collect();
    format::render().view(
        &v,
        "settings/import.html",
        data!({"section": "import", "sources": sources}),
    )
}

fn form_view(v: &Views, url: &str, notice: Option<&str>, status: StatusCode) -> Result<Response> {
    super::settings::form_page(
        v,
        "settings/coolify.html",
        "import",
        serde_json::json!({"url": url}),
        notice,
        status,
    )
}

async fn form(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    form_view(&v, "", None, StatusCode::OK)
}

#[derive(Deserialize)]
struct ReadForm {
    #[serde(default)]
    url: String,
    #[serde(default)]
    token: String,
}

async fn read(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(f): Form<ReadForm>,
) -> Result<Response> {
    // Changes nothing: no audit row.
    super::audit::skip();
    let fields = import::Fields {
        url: f.url,
        token: f.token,
        ..import::Fields::default()
    };
    let plan = match import::read(&ctx, Source::Coolify, &fields).await? {
        Ok(p) => p,
        Err(why) => {
            return form_view(
                &v,
                &fields.url,
                Some(&why),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
    };
    let id = import::keep(me.id, plan);
    super::navigate(&headers, &format!("/settings/import/coolify/{id}"))
}

/// The plan in the URL, if it is this Admin's and read from `source`;
/// `take` takes it out of the store, once it is known to match.
fn plan_of(me: i64, source: &str, id: &str, take: bool) -> Result<Plan> {
    match import::peek(me, id) {
        Some(p) if p.source.as_str() == source => {
            if take {
                import::take(me, id).ok_or(Error::NotFound)
            } else {
                Ok(p)
            }
        }
        _ => Err(Error::NotFound),
    }
}

async fn preview(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Path((source, id)): Path<(String, String)>,
) -> Result<Response> {
    let plan = plan_of(me.id, &source, &id, false)?;
    let servers: Vec<_> = crate::models::servers::all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name, "host": s.host}))
        .collect();
    format::render().view(
        &v,
        "settings/import_preview.html",
        data!({
            "section": "import", "id": id, "source": source, "label": plan.source.label(),
            "host": plan.host, "items": plan.items, "skipped": plan.skipped, "servers": servers,
        }),
    )
}

#[derive(Deserialize)]
struct Picks {
    #[serde(default)]
    pick: Vec<String>,
    /// Where to make them, by id; empty: this server.
    #[serde(default)]
    server: String,
}

async fn run(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    Path((source, id)): Path<(String, String)>,
    axum_extra::extract::Form(picks): axum_extra::extract::Form<Picks>,
) -> Result<Response> {
    let server = match picks.server.trim() {
        "" => None,
        id => Some(
            id.parse::<i64>()
                .map_err(|_| Error::BadRequest("server".into()))?,
        ),
    };
    let plan = plan_of(me.id, &source, &id, true)?;
    let outcomes = import::apply(&ctx, &plan, &picks.pick, server).await?;
    format::render().view(
        &v,
        "settings/import_done.html",
        data!({"section": "import", "label": plan.source.label(), "outcomes": outcomes}),
    )
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/import", get(page))
        .add("/settings/import/coolify", get(form))
        .add("/settings/import/coolify", post(read))
        .add("/settings/import/{source}/{id}", get(preview))
        .add("/settings/import/{source}/{id}", post(run))
}
