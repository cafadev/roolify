use loco_rs::testing::prelude::*;
use roolify::app::App;
use serial_test::serial;

use super::support::{config, signed_in};

#[tokio::test]
#[serial]
async fn settings_shows_values_but_no_secrets() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let page = server.get("/settings").await;
        page.assert_status_ok();
        let body = page.text();
        assert!(body.contains("aria-current=\"page\" href=\"/settings\""));
        assert!(body.contains("203.0.113.7"));
        // Unset values say so instead of rendering empty.
        assert_eq!(body.matches("Not set").count(), 2, "panel domain and email");
        assert!(body.contains(env!("CARGO_PKG_VERSION")));
        // The JWT secret in config/test.yaml must never reach the page.
        assert!(!body.contains("kvRDa62xtWolBqMQfbGC"));
    })
    .await;
}
