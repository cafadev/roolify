//! `roolify task restore_panel [kind:s3|sftp|webdav] endpoint:<url or host>
//! region:<r> bucket:<bucket or folder> access_key:<key or user>
//! [key_file:<path>] [from:<backup id>] [force:true] [unencrypted:true]`
//! puts the panel back from its backup on a new server. The S3 secret key
//! (or the WebDAV password, ROOLIFY_WEBDAV_PASSWORD)
//! and the recovery key come from ROOLIFY_S3_SECRET and ROOLIFY_RECOVERY_KEY,
//! never the command line, so they stay out of the process list and shell
//! history. SFTP logs in with a private key of your own at `key_file`: the
//! key the panel made is sealed in the database being restored. Stop the
//! panel first: `systemctl stop roolify`, then run it with the panel's
//! environment: `set -a; . /etc/roolify/roolify.env; set +a`.

use loco_rs::prelude::*;
use migration::MigratorTrait;
use sea_orm::PaginatorTrait;

use crate::{
    backup::{self, PanelRestore},
    models::_entities::apps,
    settings::Settings,
};

pub struct RestorePanel;

fn env(name: &str) -> Result<String> {
    std::env::var(name).map_err(|_| Error::string(&format!("set {name} in the environment")))
}

/// The SQLite file behind a `sqlite://path?opts` URL.
fn db_path(uri: &str) -> Option<std::path::PathBuf> {
    let path = uri.strip_prefix("sqlite://")?.split('?').next()?;
    (!path.is_empty()).then(|| path.into())
}

#[async_trait]
impl Task for RestorePanel {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "restore_panel".to_string(),
            detail: "Restore the panel from its backup. Usage: roolify task restore_panel [kind:s3|sftp|webdav] endpoint:<url or host> region:<r> bucket:<bucket or folder> access_key:<key or user> [key_file:<path>] [from:<id>] [force:true] [unencrypted:true]; secrets in ROOLIFY_S3_SECRET (or ROOLIFY_WEBDAV_PASSWORD) and ROOLIFY_RECOVERY_KEY".to_string(),
        }
    }

    async fn run(&self, ctx: &AppContext, vars: &task::Vars) -> Result<()> {
        let arg = |n: &str| {
            vars.cli_arg(n)
                .map(ToString::to_string)
                .map_err(|_| Error::string(&format!("{n}:<value> is required")))
        };
        if std::os::unix::net::UnixStream::connect(format!("{}/web.sock", crate::boot::RUN_DIR))
            .is_ok()
        {
            return Err(Error::string(
                "the panel is running; stop it first: systemctl stop roolify",
            ));
        }
        let settings = Settings::from_ctx(ctx)?;
        let kind = vars
            .cli_arg("kind")
            .map_or_else(|_| "s3".into(), ToString::to_string);
        let target = crate::models::_entities::backup_targets::Model {
            created_at: chrono::Utc::now().into(),
            updated_at: chrono::Utc::now().into(),
            id: 0,
            endpoint: arg("endpoint")?,
            region: vars
                .cli_arg("region")
                .map_or_else(|_| "us-east-1".into(), ToString::to_string),
            bucket: if kind == "s3" {
                arg("bucket")?
            } else {
                vars.cli_arg("bucket")
                    .map_or_else(|_| String::new(), ToString::to_string)
            },
            access_key: arg("access_key")?,
            secret_sealed: Vec::new(),
            kind: kind.clone(),
            public_key: None,
        };
        // SFTP takes the private key's path; S3 and WebDAV their secret.
        let secret = match kind.as_str() {
            "sftp" => arg("key_file")?,
            "s3" => env("ROOLIFY_S3_SECRET")?,
            "webdav" => env("ROOLIFY_WEBDAV_PASSWORD")?,
            _ => return Err(Error::string("kind: is s3, sftp or webdav")),
        };
        let op = backup::operator(&target, &secret)?;
        migration::Migrator::up(&ctx.db, None).await?;
        // A fresh install has its admin and nothing else.
        let has_data = apps::Entity::find().count(&ctx.db).await? > 0
            || crate::models::_entities::backup_targets::Entity::find()
                .count(&ctx.db)
                .await?
                > 0
            || crate::models::_entities::api_tokens::Entity::find()
                .count(&ctx.db)
                .await?
                > 0;
        let db_path = db_path(&ctx.config.database.uri)
            .unwrap_or_else(|| settings.data_dir.join("roolify.db"));
        let plan = PanelRestore {
            db_path,
            data_dir: settings.data_dir.clone(),
            recovery_key: env("ROOLIFY_RECOVERY_KEY")?,
            from: vars.cli_arg("from").ok().map(ToString::to_string),
            has_data,
            force: vars.cli_arg("force").is_ok_and(|f| f == "true"),
            allow_unencrypted: vars.cli_arg("unencrypted").is_ok_and(|f| f == "true"),
        };
        let id = backup::restore_panel(&op, &plan).await?;
        println!("restored panel backup {id}; start the panel: systemctl start roolify");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn db_path_reads_sqlite_urls() {
        assert_eq!(
            super::db_path("sqlite:///var/lib/roolify/roolify.db?mode=rwc"),
            Some("/var/lib/roolify/roolify.db".into())
        );
        assert_eq!(super::db_path("postgres://x"), None);
    }
}
