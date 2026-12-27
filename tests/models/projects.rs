use crate::requests::fakes::alone::Alone;
use loco_rs::testing::prelude::*;
use roolify::{
    app::App,
    models::{
        _entities::apps,
        apps::validate_slug,
        projects::{self, ProjectForm, DEFAULT_ID},
    },
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serial_test::serial;

#[tokio::test]
#[serial]
async fn default_project_exists_after_migration() {
    let boot = boot_test::<App>().await.unwrap();
    let p = projects::Model::find_by_slug(&boot.app_context.db, "default")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((p.id, p.name.as_str()), (DEFAULT_ID, "Default"));
}

#[tokio::test]
#[serial]
async fn apps_without_a_project_land_in_default() {
    let boot = boot_test::<App>().await.unwrap();
    let app = apps::ActiveModel {
        slug: Set("web".into()),
        image: Set("img".into()),
        port: Set(80),
        ..Default::default()
    }
    .insert_alone(&boot.app_context.db)
    .await
    .unwrap();
    assert_eq!(app.project_id, DEFAULT_ID);
}

#[tokio::test]
#[serial]
async fn project_form_rules() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let form = |name: &str, slug: &str| ProjectForm {
        name: name.into(),
        slug: slug.into(),
        description: String::new(),
    };
    for bad in ["A", "My-Shop", "shop_", "1shop"] {
        assert!(validate_slug(bad).is_err());
        let errs = form("Shop", bad)
            .validate(db, None)
            .await
            .unwrap_err()
            .unwrap();
        assert!(errs.contains_key("slug"), "{bad}");
    }
    let errs = form("  ", "shop")
        .validate(db, None)
        .await
        .unwrap_err()
        .unwrap();
    assert_eq!(
        errs.get("name").map(String::as_str),
        Some("Name is required.")
    );
    let errs = form("Default again", "default")
        .validate(db, None)
        .await
        .unwrap_err()
        .unwrap();
    assert_eq!(
        errs.get("slug").map(String::as_str),
        Some("default is already taken.")
    );
    // /projects/new is the form, so no project may be called "new".
    let errs = form("New", "new")
        .validate(db, None)
        .await
        .unwrap_err()
        .unwrap();
    assert_eq!(
        errs.get("slug").map(String::as_str),
        Some("new is reserved.")
    );
    // Renaming a project may keep its own slug.
    assert!(form("Default", "default")
        .validate(db, Some(DEFAULT_ID))
        .await
        .is_ok());
    let row = form("Shop", "shop").validate(db, None).await.unwrap();
    assert_eq!(row.insert(db).await.unwrap().slug, "shop");
}
