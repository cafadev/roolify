//! Cloudflare Tunnel: a `cloudflared` container per public component dials
//! out to Cloudflare and hands each request to Caddy's tunnel port, so the
//! domain works with no port open on the host. See `crate::proxy`.

use std::collections::BTreeMap;

use loco_rs::Result;

use crate::{
    deploy::NETWORK,
    engine::{ContainerSpec, Engine},
};

pub const IMAGE: &str = "cloudflare/cloudflared:2026.12.0";

/// `roolify-tunnel-<slug>`.
#[must_use]
pub fn container_name(slug: &str) -> String {
    format!("roolify-tunnel-{slug}")
}

/// The token in what was pasted: the token alone, or the install command
/// Cloudflare shows with the token last. It must be base64 JSON naming the
/// account, the tunnel and its secret.
///
/// # Errors
/// The reason, for the form.
pub fn read_token(pasted: &str) -> Result<String, &'static str> {
    use base64::Engine;
    const WHY: &str = "Paste the tunnel token from Cloudflare (it starts with eyJ).";
    let token = pasted.split_whitespace().last().ok_or(WHY)?;
    let json = base64::engine::general_purpose::STANDARD
        .decode(token)
        .map_err(|_| WHY)?;
    let fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&json).map_err(|_| WHY)?;
    if ["a", "t", "s"]
        .iter()
        .all(|k| fields.get(*k).is_some_and(serde_json::Value::is_string))
    {
        Ok(token.to_string())
    } else {
        Err(WHY)
    }
}

/// The `cloudflared` container of `slug`. The token goes in its
/// environment, never its command line. No `roolify.app` label: a deploy's
/// cleanup removes every container that has one.
#[must_use]
pub fn spec(slug: &str, token: &str) -> ContainerSpec {
    ContainerSpec {
        name: container_name(slug),
        image: IMAGE.into(),
        env: vec![("TUNNEL_TOKEN".into(), token.into())],
        labels: BTreeMap::from([("roolify.tunnel".into(), slug.into())]),
        network: NETWORK.into(),
        cmd: Some(vec!["tunnel".into(), "run".into()]),
        ..ContainerSpec::default()
    }
}

/// Start `slug`'s `cloudflared` with `token`, replacing a running one, or
/// remove it when there is no token.
///
/// # Errors
/// Docker failure.
pub async fn apply(engine: &dyn Engine, slug: &str, token: Option<&str>) -> Result<()> {
    // Removed first: a running container keeps its old token.
    engine.remove(&container_name(slug)).await?;
    if let Some(t) = token {
        if !engine.image_exists(IMAGE).await? {
            engine.pull(IMAGE, None, &|_| {}).await?;
        }
        engine.run(&spec(slug, t)).await?;
    }
    Ok(())
}
