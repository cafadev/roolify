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
