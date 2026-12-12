//! Dump imports in the panel: the drawer form on a database component's
//! Settings, and the post it sends. An uploaded file streams straight to
//! disk: the route lifts the app-wide body limit and [`Import`] applies its
//! own. The browser sends the authenticity token as a header, so the forgery
//! check never buffers the body.

use axum::{
    extract::{DefaultBodyLimit, Multipart},
    http::{HeaderMap, StatusCode},
};
use loco_rs::prelude::*;

use crate::{
    dump_import::{self as import, Import, Source},
    models::_entities::{apps, backup_targets},
    views::Views,
};

use super::session::Member;
use crate::models::users::Role;

const FORM: &str = "apps/import.html";

async fn component(ctx: &AppContext, slug: &str) -> Result<apps::Model> {
    crate::models::apps::Model::find_by_slug(&ctx.db, slug)
        .await?
        .filter(|a| crate::backup::DUMPED.contains(&a.kind.as_str()))
        .ok_or(Error::NotFound)
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    app: &apps::Model,
    error: Option<&str>,
    status: StatusCode,
    admin: bool,
) -> Result<Response> {
    // Only an Admin copies from a container; listing them asks Docker.
    let copies: Vec<_> = if admin {
        let server = crate::deploy::Deps::server_of(&ctx.db, app).await?;
        crate::import::copy::sources(ctx, server.map(|s| s.id))
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.engine == app.kind)
            .collect()
    } else {
        Vec::new()
    };
    let has_target = backup_targets::Entity::find().one(&ctx.db).await?.is_some()
        || ctx.shared_store.contains::<crate::backup::TestStore>();
    let max_mb = import::max_bytes(ctx) / (1024 * 1024);
    super::apps::form_page(
        ctx,
        v,
        app,
        FORM,
        serde_json::json!({"import_error": error, "has_target": has_target, "max_mb": max_mb, "copies": copies}),
        status,
    )
    .await
}

async fn form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Member(me): Member,
) -> Result<Response> {
    let app = component(&ctx, &slug).await?;
    page(
        &ctx,
        &v,
        &app,
        None,
        StatusCode::OK,
        me.role() >= Role::Admin,
    )
    .await
}

/// Start an import from the drawer: the form's text fields come first, the
/// file (if any) last, so the checks run before a byte of it is read.
async fn start(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Member(me): Member,
    headers: HeaderMap,
    mut form: Multipart,
) -> Result<Response> {
    let app = component(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(me.role(), &app) {
        return Ok(r);
    }
    let back = format!("/apps/{}/settings#import", app.slug);
    let broken = |e: axum::extract::multipart::MultipartError| {
        Error::BadRequest(format!("The upload stopped: {}", e.body_text()))
    };
    let (mut url, mut key, mut confirm) = (String::new(), String::new(), String::new());
    loop {
        let mut field = match form.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return refused(&ctx, &v, &app, import::message(&broken(e))).await,
        };
        let name = field.name().unwrap_or_default().to_string();
        if name != "file" {
            // The body limit is off for the file: a text field keeps its own.
            let mut text = Vec::new();
            while let Some(chunk) = field.chunk().await.map_err(broken)? {
                text.extend_from_slice(&chunk);
                if text.len() > FIELD_MAX {
                    return refused(&ctx, &v, &app, "A form field is too long.".into()).await;
                }
            }
            let text = String::from_utf8_lossy(&text).into_owned();
            match name.as_str() {
                "url" => url = text,
                "key" => key = text,
                "confirm" => confirm = text,
                _ => {}
            }
            continue;
        }
        let file_name = field.file_name().unwrap_or_default().to_string();
        // An empty file input still sends its part.
        if file_name.is_empty() {
            continue;
        }
        if confirm.trim() != app.slug {
            return refused(&ctx, &v, &app, confirm_first(&app)).await;
        }
        if !url.trim().is_empty() || !key.trim().is_empty() {
            return refused(&ctx, &v, &app, ONE_SOURCE.into()).await;
        }
        let mut job = match Import::begin(&ctx, &app, Source::Upload(file_name)).await {
            Ok(j) => j,
            Err(e) => return refused(&ctx, &v, &app, import::message(&e)).await,
        };
        let received = async {
            while let Some(chunk) = field.chunk().await.map_err(broken)? {
                job.receive(&chunk).await?;
            }
            Ok::<(), Error>(())
        }
        .await;
        let failed = received.as_ref().err().map(import::message);
        job.spawn(&ctx, received);
        return match failed {
            None => super::navigate(&headers, &back),
            Some(why) => refused(&ctx, &v, &app, why).await,
        };
    }
    if confirm.trim() != app.slug {
        return refused(&ctx, &v, &app, confirm_first(&app)).await;
    }
    let job = match import::named_source(&url, &key).await {
        Ok(source) => Import::begin(&ctx, &app, source).await,
        Err(e) => Err(e),
    };
    match job {
        Ok(job) => {
            job.spawn(&ctx, Ok(()));
            super::navigate(&headers, &back)
        }
        Err(e @ Error::BadRequest(_)) => refused(&ctx, &v, &app, import::message(&e)).await,
        Err(e) => Err(e),
    }
}

async fn refused(ctx: &AppContext, v: &Views, app: &apps::Model, why: String) -> Result<Response> {
    page(
        ctx,
        v,
        app,
        Some(&why),
        StatusCode::UNPROCESSABLE_ENTITY,
        false,
    )
    .await
}

async fn copy_refused(
    ctx: &AppContext,
    v: &Views,
    app: &apps::Model,
    why: &str,
) -> Result<Response> {
    page(
        ctx,
        v,
        app,
        Some(why),
        StatusCode::UNPROCESSABLE_ENTITY,
        true,
    )
    .await
}

#[derive(serde::Deserialize)]
struct CopyForm {
    #[serde(default)]
    source: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    replace: Option<String>,
}

/// Copy a container's database into a component, from the drawer. Admin
/// only: it reads a container Roolify does not manage.
async fn copy(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: HeaderMap,
    Form(f): Form<CopyForm>,
) -> Result<Response> {
    let app = component(&ctx, f.target.trim()).await?;
    if let Some(r) = super::session::locked(me.role(), &app) {
        return Ok(r);
    }
    if f.confirm.trim() != app.slug {
        let why = format!("Type {} to copy into it.", app.slug);
        return copy_refused(&ctx, &v, &app, &why).await;
    }
    super::audit::action("import copy");
    super::audit::target(format!("{} -> {}", f.source.trim(), app.slug));
    match crate::import::copy::begin(&ctx, &f.source, &app, f.replace.is_some()).await {
        Ok(job) => {
            job.spawn(&ctx, Ok(()));
            super::navigate(&headers, &format!("/apps/{}/settings#import", app.slug))
        }
        Err(e @ Error::BadRequest(_)) => copy_refused(&ctx, &v, &app, &import::message(&e)).await,
        Err(e) => Err(e),
    }
}

/// The longest text field the form takes, a URL included.
const FIELD_MAX: usize = 8 * 1024;

const ONE_SOURCE: &str = "Give one source: a file, a URL or a file in the backup storage.";

fn confirm_first(app: &apps::Model) -> String {
    format!("Type {} to import into it.", app.slug)
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/apps/{slug}/import", get(form))
        .add(
            "/apps/{slug}/import",
            post(start).layer(DefaultBodyLimit::disable()),
        )
        .add("/settings/import/copy", post(copy))
}
