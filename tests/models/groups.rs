//! Apps group components; a component inserted alone gets an App of one.
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{
        _entities::{app_groups, apps},
        apps::Role,
        projects::DEFAULT_ID,
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serial_test::serial;

async fn insert(db: &sea_orm::DatabaseConnection, slug: &str, kind: &str) -> apps::Model {
    apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set("img".into()),
        port: Set(80),
        kind: Set(kind.into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

#[tokio::test]
#[serial]
async fn a_component_inserted_alone_gets_an_app_of_one() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let web = insert(db, "web", "app").await;
    let g = app_groups::Entity::find_by_id(web.group_id.unwrap())
        .one(db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((g.slug.as_str(), g.name.as_str()), ("web", "web"));
    assert_eq!(g.project_id, DEFAULT_ID);
    assert_eq!(web.name.as_deref(), Some("web"));
    assert_eq!(web.role(), Role::Public);
}

#[tokio::test]
#[serial]
async fn databases_are_internal_and_stop_first() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let pg = insert(db, "pg", "postgres").await;
    assert_eq!(pg.role(), Role::Internal);
    assert!(pg.stops_first(false));

    let web = insert(db, "web", "app").await;
    assert!(!web.stops_first(false));
    assert!(web.stops_first(true));
    let mut once: apps::ActiveModel = web.into();
    once.one_at_a_time = Set(true);
    assert!(once.update(db).await.unwrap().stops_first(false));
}

#[tokio::test]
#[serial]
async fn image_from_stays_inside_the_app_and_one_level_deep() {
    use roolify::models::apps::validate_image_from;
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let web = insert(db, "web", "app").await;
    let other = insert(db, "other", "app").await;
    let g = web.group_id.unwrap();
    let mk = |slug: &str, role: &str, from: Option<i64>| apps::ActiveModel {
        slug: Set(slug.into()),
        image: Set(String::new()),
        port: Set(0),
        role: Set(role.into()),
        image_from: Set(from),
        group_id: Set(Some(g)),
        ..Default::default()
    };
    let w = mk("web-w", "worker", Some(web.id))
        .insert(db)
        .await
        .unwrap();
    let job = mk("web-job", "job", Some(web.id)).insert(db).await.unwrap();

    assert!(validate_image_from(db, g, None, web.id).await.is_ok());
    assert!(
        validate_image_from(db, g, None, other.id).await.is_err(),
        "another App"
    );
    assert!(
        validate_image_from(db, g, None, w.id).await.is_err(),
        "a dependent"
    );
    assert!(
        validate_image_from(db, g, None, job.id).await.is_err(),
        "a job"
    );
    assert!(
        validate_image_from(db, g, Some(web.id), web.id)
            .await
            .is_err(),
        "itself"
    );
}
