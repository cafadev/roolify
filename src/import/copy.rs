//! Copy a database from a container Roolify does not manage (Coolify's,
//! say) into a database component on the same server. The engine's dump
//! tool runs in the source container and its output is piped into the
//! restore tool in the target container through `docker exec`: no file,
//! nothing over the network, and the source is only read. It runs as a
//! dump import does: under the target's restore claim and lock, bounded in
//! size and time, logged step by step on the component's import panel.

use std::time::Duration;

use loco_rs::{app::AppContext, Error, Result};
use serde::Serialize;

use crate::{
    dump_import::{self, Import, Source},
    models::{_entities::apps, servers},
};

/// The longest a copy may take.
/// ponytail: fixed; a setting if real databases need longer.
const MIB: u64 = 1024 * 1024;

pub const LIMIT: Duration = Duration::from_secs(2 * 60 * 60);

/// A database container on a server that Roolify does not manage.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SourceDb {
    pub container: String,
    /// Roolify's kind: postgres, mysql, mariadb, mongodb or redis.
    pub engine: String,
    /// The image tag, `latest` when it has none.
    pub version: String,
    /// A name to give its component: the container name, for Coolify its uuid.
    pub guess_name: String,
    /// The size of what a copy reads, as the engine reports it; 0 unknown.
    pub bytes: u64,
    /// Postgres: the other databases in the container, which stay behind.
    pub others: u32,
}

/// What a finished copy left.
#[derive(Debug, Clone, Serialize)]
pub struct CopyReport {
    /// The import row; its log is on the component's import panel.
    pub import: i64,
    pub log: String,
}

/// The engine and version of an official database image, like
/// `postgres:16-alpine` or `docker.io/library/mongo:7`.
#[must_use]
pub fn engine_of(image: &str) -> Option<(&'static str, String)> {
    let image = image.split('@').next().unwrap_or_default();
    let (repo, tag) = match image.rsplit_once(':') {
        Some((r, t)) if !t.contains('/') => (r, t),
        _ => (image, "latest"),
    };
    let repo = repo.strip_prefix("docker.io/").unwrap_or(repo);
    let repo = repo.strip_prefix("library/").unwrap_or(repo);
    let kind = match repo {
        "postgres" => "postgres",
        "mysql" => "mysql",
        "mariadb" => "mariadb",
        "mongo" => "mongodb",
        "redis" => "redis",
        _ => return None,
    };
    Some((kind, tag.to_string()))
}

/// The shell snippets that dump a source container of `kind` and load it
/// into a Roolify component, or `None` for an engine copy does not do.
/// The source's credentials come from its own environment, as the official
/// images set them; system schemas (MySQL's `mysql`, Mongo's `admin`) stay
/// behind so the target keeps its own users and passwords.
#[must_use]
pub fn scripts(kind: &str) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "postgres" => (
            "pg_dump -Fc -U \"${POSTGRES_USER:-postgres}\" -d \"${POSTGRES_DB:-${POSTGRES_USER:-postgres}}\"",
            "pg_restore --single-transaction --clean --if-exists --no-owner --no-privileges -U postgres -d postgres",
        ),
        "mysql" => (
            "mysqldump -uroot -p\"$MYSQL_ROOT_PASSWORD\" --single-transaction --routines --events --databases $(mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" -N -e 'SHOW DATABASES' | grep -Ev '^(mysql|information_schema|performance_schema|sys)$')",
            "mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\"",
        ),
        "mariadb" => (
            "P=\"${MARIADB_ROOT_PASSWORD:-$MYSQL_ROOT_PASSWORD}\"; mariadb-dump -uroot -p\"$P\" --single-transaction --routines --events --databases $(mariadb -uroot -p\"$P\" -N -e 'SHOW DATABASES' | grep -Ev '^(mysql|information_schema|performance_schema|sys)$')",
            "mariadb -uroot -p\"$MARIADB_ROOT_PASSWORD\"",
        ),
        "mongodb" => (
            "mongodump --username \"$MONGO_INITDB_ROOT_USERNAME\" --password \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --archive",
            "mongorestore --username root --password \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --archive --drop --nsExclude='admin.*' --nsExclude='config.*'",
        ),
        _ => return None,
    })
}

const SYSTEM: &str = "('mysql','information_schema','performance_schema','sys')";

/// The snippet run in a source container of `kind` that prints the bytes a
/// copy reads (Postgres: and, after a `|`, how many other databases stay
/// behind).
fn size_script(kind: &str) -> Option<String> {
    Some(match kind {
        "postgres" => "psql -U \"${POSTGRES_USER:-postgres}\" -d \"${POSTGRES_DB:-${POSTGRES_USER:-postgres}}\" -tAc \"select pg_database_size(current_database()) || '|' || (select count(*) from pg_database where not datistemplate and datname not in (current_database(), 'postgres'))\"".into(),
        "mysql" => format!("mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" -N -e \"select coalesce(sum(data_length+index_length),0) from information_schema.tables where table_schema not in {SYSTEM}\""),
        "mariadb" => format!("mariadb -uroot -p\"${{MARIADB_ROOT_PASSWORD:-$MYSQL_ROOT_PASSWORD}}\" -N -e \"select coalesce(sum(data_length+index_length),0) from information_schema.tables where table_schema not in {SYSTEM}\""),
        "mongodb" => "mongosh --quiet -u \"$MONGO_INITDB_ROOT_USERNAME\" -p \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --eval 'db.adminCommand({listDatabases:1}).databases.filter(d=>![\"admin\",\"config\",\"local\"].includes(d.name)).reduce((a,d)=>a+d.sizeOnDisk,0)'".into(),
        _ => return None,
    })
}

/// The snippet run in a Roolify component of `kind` that prints how many
/// tables (Mongo: databases) of its own data it holds.
fn used_script(kind: &str) -> Option<String> {
    Some(match kind {
        "postgres" => "psql -U postgres -d postgres -tAc \"select count(*) from pg_tables where schemaname not in ('pg_catalog','information_schema')\"".into(),
        "mysql" => format!("mysql -uroot -p\"$MYSQL_ROOT_PASSWORD\" -N -e \"select count(*) from information_schema.tables where table_schema not in {SYSTEM}\""),
        "mariadb" => format!("mariadb -uroot -p\"$MARIADB_ROOT_PASSWORD\" -N -e \"select count(*) from information_schema.tables where table_schema not in {SYSTEM}\""),
        "mongodb" => "mongosh --quiet -u root -p \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin --eval 'db.adminCommand({listDatabases:1}).databases.filter(d=>![\"admin\",\"config\",\"local\"].includes(d.name)).length'".into(),
        _ => return None,
    })
}

/// Whether `name` is a Docker container name.
fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

async fn server(ctx: &AppContext, id: Option<i64>) -> Result<Option<servers::Model>> {
    use sea_orm::EntityTrait;
    match id {
        None => Ok(None),
        Some(id) => servers::Entity::find_by_id(id)
            .one(&ctx.db)
            .await?
            .map(Some)
            .ok_or_else(|| Error::BadRequest("No such server.".into())),
    }
}

async fn list(ctx: &AppContext, server: Option<&servers::Model>) -> Result<Vec<SourceDb>> {
    let dumper = crate::backup::dumper_on(ctx, server).await?;
    let mut found = Vec::new();
    for (name, image) in dumper.foreign().await? {
        let Some((engine, version)) = engine_of(&image).filter(|_| valid_name(&name)) else {
            continue;
        };
        // ponytail: the engine's data size, not the dump's; close enough for a cap check.
        let (bytes, others) = match size_script(engine) {
            Some(script) => {
                let out = dumper.probe(&name, &script).await.unwrap_or_default();
                let mut f = out.split('|');
                (
                    f.next().and_then(|n| n.trim().parse().ok()).unwrap_or(0),
                    f.next().and_then(|n| n.trim().parse().ok()).unwrap_or(0),
                )
            }
            None => (0, 0),
        };
        found.push(SourceDb {
            guess_name: name.clone(),
            container: name,
            engine: engine.into(),
            version,
            bytes,
            others,
        });
    }
    found.sort_by(|a, b| a.container.cmp(&b.container));
    Ok(found)
}

/// The database containers on `server` (this one for `None`) that Roolify
/// does not manage, known by their official image.
///
/// # Errors
/// No such server, it cannot be reached, or Docker fails.
pub async fn sources(ctx: &AppContext, server_id: Option<i64>) -> Result<Vec<SourceDb>> {
    let s = server(ctx, server_id).await?;
    list(ctx, s.as_ref()).await
}

/// The leading number of a version tag: `16` of `16.2-alpine`.
fn major(version: &str) -> Option<u32> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|n| n.parse().ok())
}

/// Check that `source` can be copied into `target` and start the import
/// that does it: same server, same engine, a target that runs.
///
/// # Errors
/// `BadRequest` with why it cannot; Docker or the database failing.
pub async fn begin(
    ctx: &AppContext,
    source: &str,
    target: &apps::Model,
    replace: bool,
) -> Result<Import> {
    let source = source.trim();
    if !valid_name(source) {
        return Err(Error::BadRequest("Give the name of a container.".into()));
    }
    if scripts(&target.kind).is_none() {
        return Err(Error::BadRequest(
            "Only Postgres, MySQL, MariaDB and MongoDB components take a copy.".into(),
        ));
    }
    let server = crate::deploy::Deps::server_of(&ctx.db, target).await?;
    let found = list(ctx, server.as_ref()).await?;
    let Some(src) = found.into_iter().find(|s| s.container == source) else {
        return Err(Error::BadRequest(format!(
            "No database container named {source} that Roolify does not manage runs on the server {} runs on.",
            target.slug
        )));
    };
    if src.engine != target.kind {
        return Err(Error::BadRequest(format!(
            "{source} runs {}, {} is {}: a copy needs the same engine.",
            src.engine, target.slug, target.kind
        )));
    }
    // pg_restore refuses a dump from a newer pg_dump.
    if target.kind == "postgres" {
        let to = engine_of(&target.image).and_then(|(_, v)| major(&v));
        if let (Some(from), Some(to)) = (major(&src.version), to) {
            if from > to {
                return Err(Error::BadRequest(format!(
                    "{source} runs Postgres {from} and {} Postgres {to}: copy into Postgres {from} or newer.",
                    target.slug
                )));
            }
        }
    }
    let cap = dump_import::max_bytes(ctx);
    if src.bytes > cap {
        return Err(Error::BadRequest(format!(
            "{source} holds about {} MB, past the {} MB import limit (ROOLIFY_IMPORT_MAX_MB).",
            src.bytes / MIB,
            cap / MIB
        )));
    }
    // A migration target is a fresh database: copying over data that is
    // there could leave it half overwritten if the copy stops early.
    if !replace {
        let dumper = crate::backup::dumper_for(ctx, target).await?;
        let live = crate::backup::live_container(&ctx.db, target)
            .await?
            .ok_or_else(|| {
                Error::BadRequest("The database is not running: deploy it first.".into())
            })?;
        let script = used_script(&target.kind).unwrap_or_default();
        let used = dumper.probe(&live, &script).await.map_err(|e| {
            Error::BadRequest(format!(
                "Could not check that {} is empty: {}",
                target.slug,
                dump_import::message(&e)
            ))
        })?;
        if used.trim() != "0" {
            return Err(Error::BadRequest(format!(
                "{} already holds data. Copy into an empty database, or choose to replace what is there: if the copy then stops early, {} may hold part of it.",
                target.slug, target.slug
            )));
        }
    }
    Import::begin(ctx, target, Source::Container(src.container)).await
}

/// Copy `source` into component `target`, which must be empty, and wait
/// for it.
///
/// # Errors
/// `NotFound` for no such component; `BadRequest` with why it cannot run or
/// why it failed (the failure is also on the import's log).
pub async fn copy_into(ctx: &AppContext, source: &str, target: i64) -> Result<CopyReport> {
    use sea_orm::EntityTrait;
    let app = apps::Entity::find_by_id(target)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)?;
    let done = begin(ctx, source, &app, false)
        .await?
        .run(ctx, Ok(()))
        .await?;
    match done.error {
        Some(why) if done.status != "done" => Err(Error::BadRequest(why)),
        _ => Ok(CopyReport {
            import: done.id,
            log: done.log,
        }),
    }
}
