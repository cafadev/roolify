//! Dump import from the panel's drawer, the API and MCP.
use super::fakes::alone::Alone;
use std::{sync::Arc, time::Duration};

use axum_test::multipart::{MultipartForm, Part};
use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    backup::{Dumper, TestStore},
    models::{
        _entities::{apps, deployments, dump_imports},
        api_tokens,
        users::Role,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{json, Value};
use serial_test::serial;

use super::{
    fakes::fake_dumper::FakeDumper,
    members::{as_member, member},
    support::{config, signed_in},
};

/// Postgres component `db`, live in roolify-db-1, with a fake dumper and an
/// in-memory backup storage.
async fn db(ctx: &AppContext) -> (FakeDumper, opendal::Operator) {
    let dumper = FakeDumper::default();
    ctx.shared_store
        .insert::<Arc<dyn Dumper>>(Arc::new(dumper.clone()));
    let op = opendal::Operator::new(opendal::services::Memory::default()).unwrap();
    ctx.shared_store.insert(TestStore(op.clone()));
    let app = apps::ActiveModel {
        slug: Set("db".into()),
        kind: Set("postgres".into()),
        image: Set("postgres:17-alpine".into()),
        port: Set(5432),
        ..Default::default()
    }
    .insert_alone(&ctx.db)
    .await
    .unwrap();
    let d = deployments::ActiveModel {
        app_id: Set(app.id),
        status: Set("succeeded".into()),
        image: Set("postgres:17-alpine".into()),
        container_name: Set(Some("roolify-db-1".into())),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await
    .unwrap();
    let mut a: apps::ActiveModel = app.into();
    a.current_deployment_id = Set(Some(d.id));
    a.update(&ctx.db).await.unwrap();
    (dumper, op)
}

/// Wait for import `id` to finish.
async fn finished(ctx: &AppContext, id: i64) -> dump_imports::Model {
    for _ in 0..200 {
        let r = dump_imports::Entity::find_by_id(id)
            .one(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        if r.status != "running" {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("import {id} never finished");
}

async fn last_id(ctx: &AppContext) -> i64 {
    dump_imports::Entity::find()
        .all(&ctx.db)
        .await
        .unwrap()
        .last()
        .unwrap()
        .id
}

fn form(t: &str, confirm: &str) -> MultipartForm {
    MultipartForm::new()
        .add_text("authenticity_token", t)
        .add_text("confirm", confirm)
}

#[tokio::test]
#[serial]
async fn the_drawer_uploads_a_dump_and_the_settings_page_shows_it() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (dumper, _) = db(&ctx).await;
        let t = signed_in(&mut server, &ctx).await;
        let settings = server.get("/apps/db/settings").await.text();
        assert!(settings.contains("href=\"/apps/db/import\" data-drawer"));
        let page = server.get("/apps/db/import").await;
        page.assert_status_ok();
        assert!(page.text().contains("enctype=\"multipart/form-data\""));

        // A wrong confirmation reads nothing.
        let wrong = server
            .post("/apps/db/import")
            .add_header("x-csrf-token", &t)
            .multipart(form(&t, "nope").add_part(
                "file",
                Part::bytes(b"select 1;".to_vec()).file_name("d.sql"),
            ))
            .await;
        assert_eq!(wrong.status_code(), 422);
        assert!(wrong.text().contains("Type db to import into it."));
        assert!(dumper.calls().is_empty());

        let res = server
            .post("/apps/db/import")
            .add_header("x-csrf-token", &t)
            .multipart(form(&t, "db").add_text("url", "").add_part(
                "file",
                Part::bytes(b"CREATE TABLE t(id int);".to_vec()).file_name("d.sql"),
            ))
            .await;
        res.assert_status_see_other();
        let row = finished(&ctx, last_id(&ctx).await).await;
        assert_eq!(row.status, "done", "{:?}", row.error);
        assert!(dumper.calls()[0].ends_with("CREATE TABLE t(id int);"));
        let settings = server.get("/apps/db/settings").await.text();
        assert!(settings.contains("upload d.sql"));
        assert!(settings.contains("Loading a plain SQL dump into roolify-db-1 with psql"));

        // A URL to a private address is refused before anything starts.
        let res = server
            .post("/apps/db/import")
            .add_header("x-csrf-token", &t)
            .multipart(form(&t, "db").add_text("url", "https://10.0.0.5/d.sql"))
            .await;
        assert_eq!(res.status_code(), 422);
        assert!(res.text().contains("public address"));
        assert_eq!(
            dump_imports::Entity::find()
                .all(&ctx.db)
                .await
                .unwrap()
                .len(),
            1
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_viewer_neither_imports_nor_reads_an_import_log() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (dumper, _) = db(&ctx).await;
        let a = signed_in(&mut server, &ctx).await;
        server
            .post("/apps/db/import")
            .add_header("x-csrf-token", &a)
            .multipart(form(&a, "db").add_part(
                "file",
                Part::bytes(b"select 'secret row';".to_vec()).file_name("d.sql"),
            ))
            .await
            .assert_status_see_other();
        finished(&ctx, last_id(&ctx).await).await;

        let viewer = member(&ctx, "viewer@example.com", Role::Viewer).await;
        let t = as_member(&mut server, &ctx, &viewer).await;
        let settings = server.get("/apps/db/settings").await.text();
        assert!(settings.contains("upload d.sql"), "the status shows");
        assert!(
            !settings.contains("Loading a plain SQL"),
            "the log does not"
        );
        assert!(!settings.contains("href=\"/apps/db/import\""));
        let res = server
            .post("/apps/db/import")
            .add_header("x-csrf-token", &t)
            .multipart(form(&t, "db").add_part(
                "file",
                Part::bytes(b"drop table t;".to_vec()).file_name("d.sql"),
            ))
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(dumper.calls().len(), 1);
    })
    .await;
}

async fn token(ctx: &AppContext, role: &str) -> String {
    let owner = member(ctx, &format!("{role}@example.com"), Role::Admin).await;
    api_tokens::issue(&ctx.db, "ci", role, owner.id)
        .await
        .unwrap()
        .1
}

#[tokio::test]
#[serial]
async fn the_api_imports_an_upload_or_a_storage_file() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let (dumper, op) = db(&ctx).await;
        let dev = token(&ctx, "developer").await;

        let res = server
            .post("/api/apps/db/import/upload")
            .authorization_bearer(&dev)
            .bytes(b"PGDMP custom".to_vec().into())
            .await;
        assert_eq!(res.status_code(), 202);
        let id = res.json::<Value>()["import"]["id"].as_i64().unwrap();
        finished(&ctx, id).await;
        let read = server
            .get(&format!("/api/imports/{id}"))
            .authorization_bearer(&dev)
            .await;
        read.assert_status_ok();
        let body: Value = read.json();
        assert_eq!(body["import"]["status"], "done", "{body}");
        assert_eq!(body["import"]["component"], "db");
        assert!(dumper.calls()[0].contains("pg_restore"));

        op.write("dumps/app.sql", b"CREATE TABLE u();".to_vec())
            .await
            .unwrap();
        let res = server
            .post("/api/apps/db/import")
            .authorization_bearer(&dev)
            .json(&json!({"key": "dumps/app.sql"}))
            .await;
        assert_eq!(res.status_code(), 202, "{}", res.text());
        let id = res.json::<Value>()["import"]["id"].as_i64().unwrap();
        assert_eq!(finished(&ctx, id).await.status, "done");
        assert!(dumper.calls()[1].ends_with("CREATE TABLE u();"));

        for (body, says) in [
            (json!({"url": "http://example.com/d.sql"}), "https://"),
            (
                json!({"url": "https://169.254.169.254/x"}),
                "public address",
            ),
            (json!({}), "Give a file"),
        ] {
            let res = server
                .post("/api/apps/db/import")
                .authorization_bearer(&dev)
                .json(&body)
                .await;
            assert_eq!(res.status_code(), 400);
            assert!(res.text().contains(says), "{}", res.text());
        }

        // A Roolify backup is never read by an import, whoever asks.
        op.write("roolify/prod-db/42/dump", b"roolify-backup sealed".to_vec())
            .await
            .unwrap();
        let rows = dump_imports::Entity::find()
            .all(&ctx.db)
            .await
            .unwrap()
            .len();
        for key in ["roolify/prod-db/42/dump", "roolify/panel/1/roolify.db"] {
            let res = server
                .post("/api/apps/db/import")
                .authorization_bearer(&dev)
                .json(&json!({"key": key}))
                .await;
            assert_eq!(res.status_code(), 400);
            assert!(res.text().contains("Use Restore for Roolify backups"));
        }
        assert_eq!(
            dump_imports::Entity::find()
                .all(&ctx.db)
                .await
                .unwrap()
                .len(),
            rows,
            "nothing started"
        );
        assert_eq!(dumper.calls().len(), 2);

        // A viewer token neither imports nor reads an import.
        let viewer = token(&ctx, "viewer").await;
        let res = server
            .post("/api/apps/db/import/upload")
            .authorization_bearer(&viewer)
            .bytes(b"drop table t;".to_vec().into())
            .await;
        assert_eq!(res.status_code(), 403);
        let res = server
            .get(&format!("/api/imports/{id}"))
            .authorization_bearer(&viewer)
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(dumper.calls().len(), 2);
    })
    .await;
}

async fn rpc(server: &axum_test::TestServer, tok: &str, method: &str, params: Value) -> Value {
    let res = server
        .post("/api/mcp")
        .authorization_bearer(tok)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .await;
    res.assert_status_ok();
    res.json()
}

#[tokio::test]
#[serial]
async fn the_mcp_tool_says_what_it_would_do_until_confirmed() {
    request_with_config::<App, _, _>(config(), |server, ctx| async move {
        let (dumper, op) = db(&ctx).await;
        op.write("d.sql", b"CREATE TABLE v();".to_vec())
            .await
            .unwrap();
        let dev = token(&ctx, "developer").await;
        let call = |args: Value| {
            rpc(
                &server,
                &dev,
                "tools/call",
                json!({"name": "import_dump", "arguments": args}),
            )
        };
        let asked = call(json!({"app": "db", "key": "d.sql"})).await;
        assert_eq!(asked["result"]["isError"], true);
        let text = asked["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("import_dump would load the dump into db"),
            "{text}"
        );
        assert!(dumper.calls().is_empty());

        let done = call(json!({"app": "db", "key": "d.sql", "confirm": true})).await;
        assert_eq!(done["result"]["isError"], false, "{done}");
        let text = done["result"]["content"][0]["text"].as_str().unwrap();
        let id = serde_json::from_str::<Value>(text).unwrap()["import"]["id"]
            .as_i64()
            .unwrap();
        finished(&ctx, id).await;
        let read = rpc(
            &server,
            &dev,
            "tools/call",
            json!({"name": "get_import", "arguments": {"id": id}}),
        )
        .await;
        assert!(read["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"done\""));

        let viewer = token(&ctx, "viewer").await;
        let list = rpc(&server, &viewer, "tools/list", json!({})).await;
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(!names.contains(&"import_dump") && !names.contains(&"get_import"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn an_admin_copies_a_container_from_the_drawer_the_api_or_mcp() {
    request_with_config::<App, _, _>(config(), |mut server, ctx| async move {
        let (dumper, _) = db(&ctx).await;
        *dumper.foreign.lock().unwrap() = vec![("x9k2".into(), "postgres:16".into())];
        *dumper.piped.lock().unwrap() = 100;

        dumper.probes.lock().unwrap().insert("x9k2".into(), "100|1".into());
        let t = signed_in(&mut server, &ctx).await;
        let page = server.get("/apps/db/import").await.text();
        assert!(page.contains("action=\"/settings/import/copy\""));
        assert!(page.contains("1 other stay behind"));
        assert!(page.contains("name=\"replace\""));
        assert!(page.contains("<option value=\"x9k2\">x9k2 (postgres 16; only its main database, 1 other stay behind)</option>"));
        let wrong = server
            .post("/settings/import/copy")
            .add_header("x-csrf-token", &t)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("source", "x9k2"),
                ("target", "db"),
                ("confirm", "no"),
            ])
            .await;
        assert_eq!(wrong.status_code(), 422);
        assert!(wrong.text().contains("Type db to copy into it."));
        let res = server
            .post("/settings/import/copy")
            .add_header("x-csrf-token", &t)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("source", "x9k2"),
                ("target", "db"),
                ("confirm", "db"),
            ])
            .await;
        res.assert_status_see_other();
        let row = finished(&ctx, last_id(&ctx).await).await;
        assert_eq!(row.status, "done", "{:?}", row.error);
        assert!(server
            .get("/apps/db/settings")
            .await
            .text()
            .contains("container x9k2"));

        let admin = token(&ctx, "admin").await;
        let res = server
            .post("/api/import-copies")
            .authorization_bearer(&admin)
            .json(&json!({"source": "x9k2", "target": "db"}))
            .await;
        assert_eq!(res.status_code(), 202, "{}", res.text());
        let id = res.json::<Value>()["import"]["id"].as_i64().unwrap();
        assert_eq!(finished(&ctx, id).await.status, "done");
        let res = server
            .post("/api/import-copies")
            .authorization_bearer(&admin)
            .json(&json!({"source": "gone", "target": "db"}))
            .await;
        assert_eq!(res.status_code(), 400, "{}", res.text());

        let dev = token(&ctx, "developer").await;
        let res = server
            .post("/api/import-copies")
            .authorization_bearer(&dev)
            .json(&json!({"source": "x9k2", "target": "db"}))
            .await;
        assert_eq!(res.status_code(), 403);

        let call = |args: Value| {
            rpc(
                &server,
                &admin,
                "tools/call",
                json!({"name": "import_copy", "arguments": args}),
            )
        };
        let pipes = || {
            dumper
                .calls()
                .iter()
                .filter(|c| c.starts_with("pipe"))
                .count()
        };
        let asked = call(json!({"source": "x9k2", "target": "db"})).await;
        let text = asked["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("import_copy would load the data of container x9k2 into db"),
            "{text}"
        );
        assert_eq!(pipes(), 2);
        let done = call(json!({"source": "x9k2", "target": "db", "confirm": true})).await;
        assert_eq!(done["result"]["isError"], false, "{done}");
        let text = done["result"]["content"][0]["text"].as_str().unwrap();
        let id = serde_json::from_str::<Value>(text).unwrap()["import"]["id"]
            .as_i64()
            .unwrap();
        assert_eq!(finished(&ctx, id).await.status, "done");
        assert_eq!(pipes(), 3);

        // A developer sees no copy form and cannot post it.
        let m = member(&ctx, "dev2@example.com", Role::Developer).await;
        let t = as_member(&mut server, &ctx, &m).await;
        assert!(!server
            .get("/apps/db/import")
            .await
            .text()
            .contains("/settings/import/copy"));
        let res = server
            .post("/settings/import/copy")
            .add_header("x-csrf-token", &t)
            .form(&[
                ("authenticity_token", t.as_str()),
                ("source", "x9k2"),
                ("target", "db"),
                ("confirm", "db"),
            ])
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(pipes(), 3);
    })
    .await;
}
