//! Docker's disk on each server, and a cleanup that keeps rollbacks
//! working: it removes the build cache and the images no deployment the
//! panel records names. Docker itself refuses an image a container uses,
//! and volumes and stopped containers are never touched.

use std::{collections::BTreeMap, collections::HashSet, time::Duration};

use loco_rs::{Error, Result};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter};
use serde::{Deserialize, Serialize};

use crate::{
    deploy::Deps,
    models::{
        _entities::{apps, deployments},
        deployments::Status,
    },
};

/// How long `docker system df` may take: it sums every layer.
pub const USAGE_TIMEOUT: Duration = Duration::from_secs(60);
pub const CLEAN_TIMEOUT: Duration = Duration::from_secs(600);

/// One line of `docker system df --format '{{json .}}'`, as Docker words it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskRow {
    #[serde(rename(deserialize = "Type"))]
    pub kind: String,
    #[serde(rename(deserialize = "TotalCount"))]
    pub total: String,
    #[serde(rename(deserialize = "Active"))]
    pub active: String,
    #[serde(rename(deserialize = "Size"))]
    pub size: String,
    #[serde(rename(deserialize = "Reclaimable"))]
    pub reclaimable: String,
}

/// What a cleanup removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Cleaned {
    /// Each image removed, by the names it had (or its ID).
    pub images: Vec<String>,
    /// Docker's last line about the build cache ("Total: 1.2GB").
    pub cache: String,
}

/// An image on a Docker host: its ID and every name it goes by
/// (`repo:tag`, `repo@sha256:...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub id: String,
    pub refs: Vec<String>,
}

/// The rows of `docker system df --format '{{json .}}'`; lines that are not
/// JSON are skipped.
#[must_use]
pub fn parse_usage(lines: &[String]) -> Vec<DiskRow> {
    lines
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// The images of `docker image ls --all --digests --no-trunc --format
/// '{{json .}}'`, one per ID with all its names.
#[must_use]
pub fn parse_images(lines: &[String]) -> Vec<Image> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Line {
        #[serde(rename = "ID")]
        id: String,
        #[serde(rename = "Repository")]
        repo: String,
        #[serde(rename = "Tag")]
        tag: String,
        #[serde(rename = "Digest")]
        digest: String,
    }
    let named = |s: &str| !s.is_empty() && s != "<none>";
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for l in lines
        .iter()
        .filter_map(|l| serde_json::from_str::<Line>(l).ok())
    {
        if l.id.is_empty() {
            continue;
        }
        let refs = by_id.entry(l.id).or_default();
        let tag = (named(&l.repo) && named(&l.tag)).then(|| format!("{}:{}", l.repo, l.tag));
        let digest =
            (named(&l.repo) && named(&l.digest)).then(|| format!("{}@{}", l.repo, l.digest));
        for r in [tag, digest].into_iter().flatten() {
            if !refs.contains(&r) {
                refs.push(r);
            }
        }
    }
    by_id
        .into_iter()
        .map(|(id, refs)| Image { id, refs })
        .collect()
}

/// The names Docker lists `image` under: Docker Hub's prefix gone, `:latest`
/// when no tag is given, and a tag pinned to a digest as both.
#[must_use]
pub fn canonical(image: &str) -> Vec<String> {
    let image = image.trim();
    if image.is_empty() {
        return Vec::new();
    }
    let (name, digest) = match image.split_once('@') {
        Some((n, d)) => (n, Some(d)),
        None => (image, None),
    };
    let name = name.strip_prefix("docker.io/").unwrap_or(name);
    let name = name.strip_prefix("library/").unwrap_or(name);
    // A registry port is a ':' before the last '/', not a tag.
    let last = name.rfind('/').map_or(0, |i| i + 1);
    let (repo, tag) = match name[last..].rfind(':') {
        Some(i) => (&name[..last + i], Some(&name[last + i + 1..])),
        None => (name, None),
    };
    match (tag, digest) {
        (Some(t), Some(d)) => vec![format!("{repo}:{t}"), format!("{repo}@{d}")],
        (None, Some(d)) => vec![format!("{repo}@{d}")],
        (Some(t), None) => vec![format!("{repo}:{t}")],
        (None, None) => vec![format!("{repo}:latest")],
    }
}

/// What to pass `docker image rm` for each image no name in `keep` names:
/// its tags (removing the last tag removes the image), or its ID when it
/// has none.
#[must_use]
pub fn removable(images: &[Image], keep: &[String]) -> Vec<Vec<String>> {
    let keep: HashSet<String> = keep.iter().flat_map(|k| canonical(k)).collect();
    images
        .iter()
        .filter(|i| {
            !i.refs
                .iter()
                .flat_map(|r| canonical(r))
                .any(|r| keep.contains(&r))
        })
        .map(|i| {
            let tags: Vec<String> = i
                .refs
                .iter()
                .filter(|r| !r.contains('@'))
                .cloned()
                .collect();
            if tags.is_empty() {
                vec![i.id.clone()]
            } else {
                tags
            }
        })
        .collect()
}

/// Every image a deployment the panel records ran, every component's
/// configured image, and the image backups run: rollbacks reuse them from
/// the host, and a backup should not need a registry.
///
/// # Errors
/// Database failure.
pub async fn kept(db: &DatabaseConnection) -> Result<Vec<String>> {
    let mut keep: Vec<String> = deployments::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|d| d.image)
        .chain(
            apps::Entity::find()
                .all(db)
                .await?
                .into_iter()
                .map(|a| a.image),
        )
        .chain([crate::backup::HELPER_IMAGE.to_string()])
        .filter(|i| !i.is_empty())
        .collect();
    keep.sort();
    keep.dedup();
    Ok(keep)
}

/// Why a cleanup waits.
pub const BUSY: &str = "A deploy is running. Clean up once it has finished.";

/// Clean up the Docker `deps` reach, unless a deploy is running anywhere:
/// its image may not be named by a container yet.
///
/// # Errors
/// A deploy is running, a database failure, or Docker failing.
pub async fn clean(deps: &Deps) -> Result<Cleaned> {
    let running = deployments::Entity::find()
        .filter(
            deployments::Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]),
        )
        .count(&deps.db)
        .await?;
    if running > 0 {
        return Err(Error::BadRequest(BUSY.into()));
    }
    // Every component's lock: a deploy queued meanwhile waits, so it cannot
    // pull an image this cleanup then removes.
    let ids: Vec<i64> = apps::Entity::find()
        .all(&deps.db)
        .await?
        .into_iter()
        .map(|a| a.id)
        .collect();
    let held = crate::runtime::hold(&ids).await;
    let keep = kept(&deps.db).await?;
    let out = tokio::time::timeout(CLEAN_TIMEOUT, deps.builder.clean(&keep))
        .await
        .map_err(|_| Error::string("Docker did not finish the cleanup in 10 minutes"))?;
    drop(held);
    out
}

/// What Docker's disk holds on the host `deps` reach.
///
/// # Errors
/// Docker failing or too slow.
pub async fn usage(deps: &Deps) -> Result<Vec<DiskRow>> {
    tokio::time::timeout(USAGE_TIMEOUT, deps.builder.disk_usage())
        .await
        .map_err(|_| Error::string("Docker did not answer within a minute"))?
}
