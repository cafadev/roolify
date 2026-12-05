use loco_rs::{boot::run_task, task, testing::prelude::*};
use roolify::{app::App, models::_entities::users};
use sea_orm::{EntityTrait, PaginatorTrait};
use serial_test::serial;

async fn create(
    ctx: &loco_rs::app::AppContext,
    email: &str,
    password: &str,
) -> loco_rs::Result<()> {
    // Single-threaded under #[serial]; the task reads the password from env in CI.
    std::env::set_var("ROOLIFY_ADMIN_PASSWORD", password);
    let vars = task::Vars::from_cli_args(vec![("email".into(), email.into())]);
    let res = run_task::<App>(ctx, Some(&"create_admin".to_string()), &vars).await;
    std::env::remove_var("ROOLIFY_ADMIN_PASSWORD");
    res
}

#[tokio::test]
#[serial]
async fn creates_first_admin() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    create(ctx, "ops@example.com", "correct-horse-battery")
        .await
        .unwrap();
    assert_eq!(users::Entity::find().count(&ctx.db).await.unwrap(), 1);
    let u = roolify::models::users::Model::find_by_email(&ctx.db, "ops@example.com")
        .await
        .unwrap();
    assert!(u.verify_password("correct-horse-battery"));
    // The column defaults to the least access; the install's admin is Admin.
    assert_eq!(u.role(), roolify::models::users::Role::Admin);
}

#[tokio::test]
#[serial]
async fn refuses_a_second_admin() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    create(ctx, "ops@example.com", "correct-horse-battery")
        .await
        .unwrap();
    let err = create(ctx, "other@example.com", "correct-horse-battery")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("an admin already exists"), "{err}");
    assert_eq!(users::Entity::find().count(&ctx.db).await.unwrap(), 1);
}

#[tokio::test]
#[serial]
async fn refuses_short_passwords() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let err = create(ctx, "ops@example.com", "elevenchars")
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("password must be at least 12 characters"),
        "{err}"
    );
    assert_eq!(users::Entity::find().count(&ctx.db).await.unwrap(), 0);
}
