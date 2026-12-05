//! `roolify task create_admin email:<e>` creates the one admin. The password
//! is read twice from the terminal, or from `ROOLIFY_ADMIN_PASSWORD` (CI).

use loco_rs::prelude::*;
use migration::MigratorTrait;
use sea_orm::PaginatorTrait;

use crate::models::{_entities::users as users_entity, users};

pub const MIN_PASSWORD: usize = 12;

pub struct CreateAdmin;

fn read_password() -> Result<String> {
    if let Ok(p) = std::env::var("ROOLIFY_ADMIN_PASSWORD") {
        return Ok(p);
    }
    let first = rpassword::prompt_password("Admin password: ").map_err(Error::wrap)?;
    let second = rpassword::prompt_password("Repeat it: ").map_err(Error::wrap)?;
    if first == second {
        Ok(first)
    } else {
        Err(Error::string("the passwords do not match"))
    }
}

#[async_trait]
impl Task for CreateAdmin {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "create_admin".to_string(),
            detail: "Create the panel admin. Usage: roolify task create_admin email:<email>"
                .to_string(),
        }
    }

    async fn run(&self, ctx: &AppContext, vars: &task::Vars) -> Result<()> {
        let email = vars
            .cli_arg("email")
            .map_err(|_| Error::string("email is required: create_admin email:<email>"))?;
        // Install runs this before the panel's first start, and tasks do not
        // auto-migrate: bring the schema up first. Idempotent.
        migration::Migrator::up(&ctx.db, None).await?;
        if users_entity::Entity::find().count(&ctx.db).await? > 0 {
            return Err(Error::string("an admin already exists"));
        }
        let password = read_password()?;
        if password.chars().count() < MIN_PASSWORD {
            return Err(Error::string("password must be at least 12 characters"));
        }
        let params = users::RegisterParams {
            email: email.to_string(),
            password,
            name: "admin".into(),
        };
        users::Model::create_admin_with_password(&ctx.db, &params).await?;
        println!("admin {email} created");
        Ok(())
    }
}
