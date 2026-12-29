use axum_test::TestServer;
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::models::users::{Model, RegisterParams};

pub fn config() -> RequestConfig {
    RequestConfigBuilder::new().save_cookies(true).build()
}

/// Sign the server in as a fresh admin and return an authenticity token.
pub async fn signed_in(server: &mut TestServer, ctx: &AppContext) -> String {
    let admin = Model::create_admin_with_password(
        &ctx.db,
        &RegisterParams {
            email: "ops@example.com".into(),
            password: "correct-horse-battery".into(),
            name: "admin".into(),
        },
    )
    .await
    .unwrap();
    sign_in(server, ctx, admin.pid.to_string()).await.unwrap();
    let html = server.get("/apps/new").await.text();
    let start = html
        .find("name=\"authenticity_token\" value=\"")
        .expect("csrf field")
        + 33;
    html[start..].split('"').next().unwrap().to_string()
}

/// An App with no services, in the default project.
pub async fn app(ctx: &AppContext, slug: &str) -> i64 {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    roolify::models::_entities::app_groups::ActiveModel {
        project_id: Set(roolify::models::projects::DEFAULT_ID),
        name: Set(slug.into()),
        slug: Set(slug.into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
    .id
}

/// A database of `kind` in an App of its own named like it, made over the
/// API, for a test that is not about making one.
pub async fn database(server: &TestServer, ctx: &AppContext, slug: &str, kind: &str) {
    use sea_orm::EntityTrait;
    let admin = roolify::models::_entities::users::Entity::find()
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap();
    app(ctx, slug).await;
    let (_, token) = roolify::models::api_tokens::issue(&ctx.db, "test", "admin", admin.id)
        .await
        .unwrap();
    server
        .post("/api/databases")
        .authorization_bearer(&token)
        .json(&serde_json::json!({"app": slug, "name": slug, "kind": kind}))
        .await
        .assert_status(axum::http::StatusCode::CREATED);
}

/// A server named `name`, last checked with `status`.
pub async fn machine(ctx: &AppContext, name: &str, host: &str, status: &str) -> i64 {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    roolify::models::servers::ActiveModel {
        name: Set(name.into()),
        host: Set(host.into()),
        port: Set(22),
        user: Set("root".into()),
        ssh_key: Set(vec![1]),
        ssh_key_pub: Set("ssh-ed25519 AAAA".into()),
        status: Set(status.into()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap()
    .id
}
