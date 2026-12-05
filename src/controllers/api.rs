//! The JSON API, for CI and scripts: list apps, trigger a deploy, read a
//! deploy's status and logs. Every call needs `Authorization: Bearer <token>`;
//! tokens are made and revoked on Settings > API. A token acts with its
//! owner's role: a Viewer's token reads, a Developer's also deploys.

use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Json,
};
use loco_rs::prelude::*;
use serde_json::json;

use crate::{
    deploy,
    models::{
        _entities::{apps, deployments},
        api_tokens, deployment_logs,
        users::{self, Role},
    },
    views::Views,
};

fn refuse(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

/// Passes when the caller's token acts with at least `min`; else the 401 or
/// 403 to send back.
async fn authorized(
    ctx: &AppContext,
    headers: &HeaderMap,
    min: Role,
) -> std::result::Result<(), Response> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let Some(token) = token else {
        return Err(refuse(
            StatusCode::UNAUTHORIZED,
            "send Authorization: Bearer <token>",
        ));
    };
    let unknown = || refuse(StatusCode::UNAUTHORIZED, "unknown or revoked token");
    // A token revoked mid-call fails the update; either way, no DB text.
    let Ok(Some(row)) = api_tokens::authenticate(&ctx.db, token).await else {
        return Err(unknown());
    };
    let Ok(Some(owner)) = users::Entity::find_by_id(row.user_id.unwrap_or_default())
        .one(&ctx.db)
        .await
    else {
        return Err(unknown());
    };
    if owner.role() < min {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "this token's owner may not do this",
        ));
    }
    Ok(())
}

async fn list_apps(State(ctx): State<AppContext>, headers: HeaderMap) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, Role::Viewer).await {
        return Ok(r);
    }
    let rows: Vec<_> = apps::Entity::find()
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|a| {
            json!({
                "slug": a.slug, "kind": a.kind, "domain": a.domain,
                "current_deployment_id": a.current_deployment_id,
            })
        })
        .collect();
    Ok(Json(json!({"apps": rows})).into_response())
}

#[derive(serde::Deserialize, Default)]
struct DeployQuery {
    #[serde(default)]
    all: bool,
}

async fn deploy_app(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<DeployQuery>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, Role::Developer).await {
        return Ok(r);
    }
    // A component slug wins, so CI calls made before Apps behave as
    // before; `?all=true` deploys the whole App that component is in.
    let component = crate::models::apps::Model::find_by_slug(&ctx.db, &slug).await?;
    let group = match (&component, q.all) {
        (Some(c), true) => c.group_id,
        (None, _) => crate::models::groups::find_by_slug(&ctx.db, &slug)
            .await?
            .map(|g| g.id),
        (Some(_), false) => None,
    };
    if let Some(g) = group {
        let (id, rows) = deploy::enqueue_group(&ctx, g).await?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({"app_deployment": {"id": id, "deployments": rows}})),
        )
            .into_response());
    }
    let Some(app) = component else {
        return Ok(refuse(StatusCode::NOT_FOUND, "no such app"));
    };
    let id = deploy::enqueue(&ctx, app.id, None).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"deployment": {"id": id, "url": format!("/api/deployments/{id}")}})),
    )
        .into_response())
}

async fn read_deployment(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, Role::Viewer).await {
        return Ok(r);
    }
    let Some(d) = deployments::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(refuse(StatusCode::NOT_FOUND, "no such deployment"));
    };
    let app = apps::Entity::find_by_id(d.app_id).one(&ctx.db).await?;
    let logs: Vec<String> = deployment_logs::since(&ctx.db, id, 0)
        .await?
        .into_iter()
        .map(|l| l.line)
        .collect();
    Ok(Json(json!({
        "deployment": {
            "id": d.id, "app": app.map(|a| a.slug), "status": d.status, "source": d.source,
            "commit": d.commit_sha, "image": d.image, "error": d.error,
            "created_at": d.created_at, "finished_at": d.finished_at,
        },
        "logs": logs,
    }))
    .into_response())
}

async fn tokens_page(ctx: &AppContext, v: &Views, fresh: Option<(&str, &str)>) -> Result<Response> {
    let tokens = api_tokens::list(&ctx.db).await?;
    let rows: Vec<_> = tokens
        .iter()
        .map(|t| {
            json!({
                "id": t.id, "name": t.name,
                "created": t.created_at.format("%Y-%m-%d").to_string(),
                "used": t.last_used_at.map(|u| u.format("%Y-%m-%d %H:%M").to_string()),
            })
        })
        .collect();
    let mut res = format::render().view(
        v,
        "settings/api.html",
        data!({
            "section": "api", "tokens": rows,
            "fresh_name": fresh.map(|f| f.0), "fresh_token": fresh.map(|f| f.1),
        }),
    )?;
    if fresh.is_some() {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(res)
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    tokens_page(&ctx, &v, None).await
}

#[derive(serde::Deserialize)]
struct NewToken {
    #[serde(default)]
    name: String,
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    super::session::Member(me): super::session::Member,
    Form(f): Form<NewToken>,
) -> Result<Response> {
    let name = match f.name.trim() {
        "" => "token",
        n => n,
    };
    let (_, token) = api_tokens::issue(&ctx.db, name, me.id).await?;
    tokens_page(&ctx, &v, Some((name, &token))).await
}

async fn revoke(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    api_tokens::Entity::delete_by_id(id).exec(&ctx.db).await?;
    format::redirect("/settings/api")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/api/apps", get(list_apps))
        .add("/api/apps/{slug}/deploy", post(deploy_app))
        .add("/api/deployments/{id}", get(read_deployment))
        .add("/settings/api", get(show))
        .add("/settings/api/tokens", post(create))
        .add("/settings/api/tokens/{id}/delete", post(revoke))
}
