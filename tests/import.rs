//! The shared import core: settling slugs, making each kind of item, and
//! never making the same thing twice.

use loco_rs::{app::AppContext, testing::prelude::*};
use roolify::{
    app::App,
    import::{self, Item, Make, Plan, Source, Status},
    models::{
        _entities::{app_groups, apps, env_vars},
        apps::AppForm,
    },
    secrets::SecretKey,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serial_test::serial;

fn item(key: &str, slug: &str, make: Make) -> Item {
    Item {
        key: key.into(),
        name: key.into(),
        project: "default".into(),
        environment: "production".into(),
        slug: slug.into(),
        what: String::new(),
        domains: Vec::new(),
        vars: 0,
        notes: Vec::new(),
        make,
        project_name: "Default".into(),
        joins: None,
        imported: None,
    }
}

fn image_app(image: &str, links: Vec<(String, String)>) -> Make {
    Make::App {
        form: Box::new(AppForm {
            source: "image".into(),
            image: image.into(),
            port: "80".into(),
            ..Default::default()
        }),
        build: (String::new(), String::new()),
        env: vec![("MODE".into(), "prod".into())],
        links,
    }
}

fn plan(items: Vec<Item>) -> Plan {
    Plan {
        source: Source::Dokku,
        host: "old.example.com".into(),
        items,
        skipped: Vec::new(),
    }
}

async fn find(ctx: &AppContext, slug: &str) -> apps::Model {
    apps::Entity::find()
        .filter(apps::Column::Slug.eq(slug))
        .one(&ctx.db)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("{slug} was not made"))
}

async fn var(ctx: &AppContext, app_id: i64, key: &str) -> Option<String> {
    let sk = ctx.shared_store.get::<SecretKey>().unwrap();
    env_vars::Entity::find()
        .filter(env_vars::Column::AppId.eq(app_id))
        .filter(env_vars::Column::Key.eq(key))
        .one(&ctx.db)
        .await
        .unwrap()
        .map(|v| sk.open(&v.value_sealed).unwrap())
}

fn keys(p: &Plan) -> Vec<String> {
    p.items.iter().map(|i| i.key.clone()).collect()
}

#[tokio::test]
#[serial]
async fn compose_items_become_compose_components_with_their_variables() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let yaml = "services:\n  web:\n    image: nginx:1.27\n  worker:\n    image: busybox\n";
    let p = plan(vec![item(
        "stack",
        "stack",
        Make::Compose {
            yaml: yaml.into(),
            env: vec![("TOKEN".into(), "t0k3n".into())],
        },
    )]);
    let mut p = p;
    import::settle(&ctx.db, &mut p).await.unwrap();
    let report = import::apply(&ctx, &p, &keys(&p), None).await.unwrap();
    assert_eq!(report[0].status, Status::Made, "{:?}", report[0].problem);
    let stack = find(&ctx, "stack").await;
    assert_eq!(stack.kind, "compose");
    assert_eq!(stack.compose.as_deref(), Some(yaml));
    assert_eq!(var(&ctx, stack.id, "TOKEN").await.as_deref(), Some("t0k3n"));
}

#[tokio::test]
#[serial]
async fn a_second_import_marks_what_was_made_and_makes_nothing_new() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let made = |slug: &str| item(slug, slug, image_app("nginx:1.27", Vec::new()));
    let mut first = plan(vec![made("web")]);
    import::settle(&ctx.db, &mut first).await.unwrap();
    import::apply(&ctx, &first, &keys(&first), None)
        .await
        .unwrap();
    let mut p = plan(vec![made("web")]);
    import::settle(&ctx.db, &mut p).await.unwrap();
    assert_eq!(p.items[0].imported.as_deref(), Some("web"));
    assert_eq!(p.items[0].slug, "web", "never a -2 copy");

    // The same source on another host is another thing.
    let mut other = plan(vec![made("web")]);
    other.host = "other.example.com".into();
    import::settle(&ctx.db, &mut other).await.unwrap();
    assert_eq!(other.items[0].imported, None);
    assert_eq!(other.items[0].slug, "web-2");

    let before = apps::Entity::find().count(&ctx.db).await.unwrap();
    let report = import::apply(&ctx, &p, &keys(&p), None).await.unwrap();
    assert_eq!(report[0].status, Status::Already);
    assert_eq!(report[0].slug.as_deref(), Some("web"));
    assert_eq!(apps::Entity::find().count(&ctx.db).await.unwrap(), before);

    // Deleted since: it is importable again, under its old name.
    apps::Entity::delete_many()
        .filter(apps::Column::Slug.eq("web"))
        .exec(&ctx.db)
        .await
        .unwrap();
    app_groups::Entity::delete_many()
        .filter(app_groups::Column::Slug.eq("web"))
        .exec(&ctx.db)
        .await
        .unwrap();
    let mut again = plan(vec![made("web")]);
    import::settle(&ctx.db, &mut again).await.unwrap();
    assert_eq!(again.items[0].imported, None);
    assert_eq!(again.items[0].slug, "web");
}

#[tokio::test]
#[serial]
async fn a_joined_item_reuses_its_apps_image_and_links_reach_the_database() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context;
    let mut worker = item("worker", "worker", image_app("nginx:1.27", Vec::new()));
    if let Make::App { form, .. } = &mut worker.make {
        form.name = "worker".into();
        form.role = "worker".into();
    }
    worker.joins = Some("web".into());
    let mut p = plan(vec![
        item(
            "db",
            "shop-db",
            Make::Database {
                kind: "postgres",
                image: "postgres:16-alpine".into(),
            },
        ),
        item(
            "web",
            "web",
            image_app("nginx:1.27", vec![("DATABASE_URL".into(), "db".into())]),
        ),
        worker,
    ]);
    import::settle(&ctx.db, &mut p).await.unwrap();
    let report = import::apply(&ctx, &p, &keys(&p), None).await.unwrap();
    for o in &report {
        assert_eq!(o.status, Status::Made, "{}: {:?}", o.name, o.problem);
    }
    let web = find(&ctx, "web").await;
    let db = find(&ctx, "shop-db").await;
    let url = var(&ctx, web.id, "DATABASE_URL").await.unwrap();
    let password = var(&ctx, db.id, "POSTGRES_PASSWORD").await.unwrap();
    assert!(url.starts_with("postgres://"), "{url}");
    assert!(url.contains(&password) && url.contains("shop-db"), "{url}");
    assert_eq!(p.items[2].slug, "web-worker", "named inside its App");
    let w = find(&ctx, "web-worker").await;
    assert_eq!(w.group_id, web.group_id);
    assert_eq!(w.image_from, Some(web.id));

    // The parent not picked: the child is not made, and says why.
    let mut lone = item("job", "job", image_app("nginx:1.27", Vec::new()));
    lone.joins = Some("api".into());
    let mut p = plan(vec![
        item("api", "api", image_app("nginx:1.27", Vec::new())),
        lone,
    ]);
    import::settle(&ctx.db, &mut p).await.unwrap();
    let report = import::apply(&ctx, &p, &["job".to_string()], None)
        .await
        .unwrap();
    assert_eq!(report.len(), 1);
    assert_eq!(report[0].status, Status::Failed);
    assert_eq!(report[0].problem.as_deref(), Some("api was not made."));
}
