//! The environments migration puts every existing App in "production".
use loco_rs::testing::prelude::*;
use migration::{Migrator, MigratorTrait};
use roolify::{app::App, models::environments};
use sea_orm::{ConnectionTrait, Statement};
use serial_test::serial;

#[tokio::test]
#[serial]
async fn the_migration_puts_every_existing_app_in_production() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    // Back to the schema before environments, with two projects and an
    // App in each, as an upgraded install has them.
    let all = Migrator::migrations();
    let envs = all
        .iter()
        .position(|m| m.name() == "m20261210_000006_environments")
        .unwrap();
    let back = u32::try_from(all.len() - envs).unwrap();
    Migrator::down(db, Some(back)).await.unwrap();
    for sql in [
        "INSERT INTO projects (id, name, slug, created_at, updated_at) \
         VALUES (2, 'Shop', 'shop', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        "INSERT INTO app_groups (id, project_id, name, slug, created_at, updated_at) \
         VALUES (10, 1, 'blog', 'blog', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP), \
                (11, 2, 'cart', 'cart', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
    ] {
        db.execute_unprepared(sql).await.unwrap();
    }
    Migrator::up(db, None).await.unwrap();

    for (group, project) in [(10, 1), (11, 2)] {
        let env = environments::for_project(db, project).await.unwrap();
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].name, "production");
        let row = db
            .query_one_raw(Statement::from_string(
                db.get_database_backend(),
                format!("SELECT environment_id FROM app_groups WHERE id = {group}"),
            ))
            .await
            .unwrap()
            .unwrap();
        let id: Option<i64> = row.try_get("", "environment_id").unwrap();
        assert_eq!(id, Some(env[0].id));
    }
}
