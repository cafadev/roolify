use loco_rs::testing::prelude::*;
use roolify::app::App;
use serial_test::serial;

use super::support::{config, signed_in};

#[tokio::test]
#[serial]
async fn side_menu_marks_the_active_section() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        signed_in(&mut server, &ctx).await;
        let page = server.get("/apps").await.text();
        assert!(page.contains("class=\"rail\""), "no rail");
        assert!(
            !page.contains("href=\"/deployments\""),
            "deploys live in each app"
        );
        assert!(
            page.contains("aria-current=\"page\" href=\"/projects\""),
            "Projects not active"
        );
        assert!(page.contains("/static/vendor/evoheim-1.1.0.css"));
        assert!(page.contains("data-theme=\"dark\""));
        let login = server.get("/login").await.text();
        assert!(!login.contains("class=\"rail\""));
    })
    .await;
}
