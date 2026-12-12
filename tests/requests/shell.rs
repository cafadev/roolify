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
        // One sidebar: Projects on top, the settings in the middle, the
        // rest at the bottom, each with its name in words.
        for part in ["rail-top", "rail-end"] {
            assert!(page.contains(&format!("class=\"{part}\"")), "no {part}");
        }
        for name in ["Dashboard", "Settings", "Theme", "Sign out"] {
            assert!(page.contains(&format!(">{name}</span>")), "no {name} label");
        }
        assert!(
            !page.contains("href=\"/deployments\""),
            "deploys live in each app"
        );
        assert!(
            !page.contains("aria-current=\"page\" href=\"/projects\""),
            "Dashboard is current only on /projects"
        );
        let dash = server.get("/projects").await.text();
        assert!(
            dash.contains("class=\"on\" aria-current=\"page\" href=\"/projects\""),
            "Dashboard not active on /projects"
        );
        assert!(page.contains("/static/vendor/evoheim-1.1.0.css"));
        assert!(page.contains("data-theme=\"dark\""));
        let login = server.get("/login").await.text();
        assert!(!login.contains("class=\"rail\""));
    })
    .await;
}
