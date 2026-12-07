//! Settings > Backup storage: an S3 bucket, an SFTP server or a WebDAV share.
use std::sync::Arc;

use loco_rs::testing::prelude::*;
use roolify::{app::App, builder::Builder, models::_entities::backup_targets};
use sea_orm::EntityTrait;
use serial_test::serial;

use super::{
    fakes::fake_builder::FakeBuilder,
    support::{config, signed_in},
};

fn form<'a>(t: &'a str, fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut f = vec![("authenticity_token", t)];
    f.extend_from_slice(fields);
    f
}

async fn target(ctx: &loco_rs::app::AppContext) -> backup_targets::Model {
    backup_targets::Entity::find()
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
#[serial]
async fn an_sftp_target_gets_a_key_of_its_own_and_shows_only_its_public_half() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        ctx.shared_store
            .insert::<Arc<dyn Builder>>(Arc::new(FakeBuilder::default()));
        // A host that would reach ssh as an option is refused.
        for (endpoint, user) in [
            ("-oProxyCommand=sh", "backup"),
            ("box.example.com:99999", "backup"),
            ("box.example.com", "-l root"),
        ] {
            let res = server
                .post("/settings/backups/target")
                .form(&form(
                    &t,
                    &[
                        ("kind", "sftp"),
                        ("endpoint", endpoint),
                        ("access_key", user),
                    ],
                ))
                .await;
            assert_eq!(res.status_code(), 422, "{endpoint} {user}");
        }
        assert!(backup_targets::Entity::find()
            .one(&ctx.db)
            .await
            .unwrap()
            .is_none());

        server
            .post("/settings/backups/target")
            .form(&form(
                &t,
                &[
                    ("kind", "sftp"),
                    ("endpoint", "box.example.com:2222"),
                    ("bucket", "backups/roolify"),
                    ("access_key", "backup"),
                ],
            ))
            .await
            .assert_status_see_other();
        let saved = target(&ctx).await;
        assert_eq!(saved.kind, "sftp");
        let public = saved.public_key.clone().unwrap();
        assert!(public.starts_with("ssh-ed25519 "));
        let page = server.get("/settings").await.text();
        assert!(page.contains(&public) && page.contains("box.example.com:2222"));
        assert!(!page.contains("PRIVATE KEY"));

        // Saving again keeps the key: the server already trusts it.
        server
            .post("/settings/backups/target")
            .form(&form(
                &t,
                &[
                    ("kind", "sftp"),
                    ("endpoint", "box.example.com"),
                    ("access_key", "backup"),
                ],
            ))
            .await
            .assert_status_see_other();
        let again = target(&ctx).await;
        assert_eq!(again.public_key.as_deref(), Some(public.as_str()));
        assert_eq!(again.secret_sealed, saved.secret_sealed);
        let op = roolify::backup::operator(&again, "/tmp/key").unwrap();
        assert_eq!(op.info().scheme().to_string(), "sftp");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_webdav_target_needs_its_own_password_and_never_shows_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let t = signed_in(&mut server, &ctx).await;
        server
            .post("/settings/backups/target")
            .form(&form(
                &t,
                &[
                    ("endpoint", "https://s3.example.com"),
                    ("bucket", "b"),
                    ("access_key", "AK"),
                    ("secret", "SK-s3cr3t"),
                ],
            ))
            .await
            .assert_status_see_other();
        assert_eq!(target(&ctx).await.kind, "s3");

        // The S3 secret is not a WebDAV password: switching asks for one.
        let res = server
            .post("/settings/backups/target")
            .form(&form(
                &t,
                &[
                    ("kind", "webdav"),
                    ("endpoint", "https://dav.example.com/remote.php/dav"),
                    ("access_key", "me"),
                ],
            ))
            .await;
        assert_eq!(res.status_code(), 422);
        assert_eq!(target(&ctx).await.kind, "s3");

        server
            .post("/settings/backups/target")
            .form(&form(
                &t,
                &[
                    ("kind", "webdav"),
                    ("endpoint", "https://dav.example.com/remote.php/dav"),
                    ("bucket", "/roolify"),
                    ("access_key", "me"),
                    ("secret", "dav-pa55word"),
                ],
            ))
            .await
            .assert_status_see_other();
        let saved = target(&ctx).await;
        assert_eq!(
            (saved.kind.as_str(), saved.public_key.as_deref()),
            ("webdav", None)
        );
        let page = server.get("/settings").await.text();
        assert!(page.contains("dav.example.com") && !page.contains("dav-pa55word"));
        let form_page = server.get("/settings/bucket").await.text();
        assert!(!form_page.contains("dav-pa55word"));
        let op = roolify::backup::operator(&saved, "dav-pa55word").unwrap();
        assert_eq!(op.info().scheme().to_string(), "webdav");
    })
    .await;
}
