use std::collections::BTreeMap;

use roolify::engine::{ContainerSpec, DockerEngine, Engine};

fn spec(name: &str, slug: &str, env: Vec<(String, String)>) -> ContainerSpec {
    ContainerSpec {
        name: name.into(),
        image: "traefik/whoami:v1.11.0".into(),
        env,
        labels: BTreeMap::from([("roolify.app".into(), slug.into())]),
        network: "roolify-test".into(),
        ..ContainerSpec::default()
    }
}

async fn env_of(name: &str) -> std::collections::HashMap<String, String> {
    let docker = bollard::Docker::connect_with_local_defaults().unwrap();
    let info = docker.inspect_container(name, None).await.unwrap();
    info.config
        .and_then(|c| c.env)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|kv| {
            kv.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs docker"]
async fn run_is_idempotent_and_remove_tolerates_missing() {
    let e = DockerEngine::connect().unwrap();
    e.remove("roolify-t-1").await.unwrap();
    e.ensure_network("roolify-test").await.unwrap();
    e.ensure_network("roolify-test").await.unwrap();
    e.pull("traefik/whoami:v1.11.0", None, &|_| {})
        .await
        .unwrap();
    let weird = "a=b\n\"c\" 🚀".to_string();
    let spec = spec("roolify-t-1", "t", vec![("WEIRD".into(), weird.clone())]);
    e.run(&spec).await.unwrap();
    e.run(&spec).await.unwrap();
    assert!(e
        .ip("roolify-t-1", "roolify-test")
        .await
        .unwrap()
        .is_private());
    assert_eq!(
        e.containers_for_app("t").await.unwrap(),
        vec!["roolify-t-1".to_string()]
    );
    assert_eq!(env_of("roolify-t-1").await["WEIRD"], weird);
    e.remove("roolify-t-1").await.unwrap();
    e.remove("roolify-t-1").await.unwrap();
    assert!(e.containers_for_app("t").await.unwrap().is_empty());
}

#[tokio::test]
#[ignore = "needs docker"]
async fn pull_of_a_missing_image_returns_the_registry_message() {
    let e = DockerEngine::connect().unwrap();
    let err = e
        .pull("roolify/does-not-exist:nope", None, &|_| {})
        .await
        .unwrap_err();
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("not found") || msg.contains("denied") || msg.contains("does not exist"),
        "{msg}"
    );
}

#[tokio::test]
#[ignore = "needs docker and network"]
async fn the_login_reaches_the_registry() {
    // A public image pulls without a login; a wrong login makes the
    // registry refuse, so the login was sent.
    let e = DockerEngine::connect().unwrap();
    let login = roolify::registry::Login {
        host: "ghcr.io".into(),
        username: "roolify-test".into(),
        password: "wrong".into(),
    };
    let err = e
        .pull(
            "ghcr.io/linuxcontainers/alpine:latest",
            Some(&login),
            &|_| {},
        )
        .await
        .unwrap_err();
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("unauthorized") || msg.contains("denied") || msg.contains("authentication"),
        "{msg}"
    );
}
