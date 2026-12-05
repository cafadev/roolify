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

fn alpine(name: &str, network: &str, cmd: &[&str]) -> ContainerSpec {
    ContainerSpec {
        name: name.into(),
        image: "alpine:3.20".into(),
        network: network.into(),
        cmd: Some(cmd.iter().map(|s| (*s).to_string()).collect()),
        ..ContainerSpec::default()
    }
}

#[tokio::test]
#[ignore = "needs docker"]
async fn a_job_reports_its_exit_code_and_lines() {
    let e = DockerEngine::connect().unwrap();
    e.ensure_network("roolify-test").await.unwrap();
    e.pull("alpine:3.20", None, &|_| {}).await.unwrap();
    let lines = std::sync::Mutex::new(Vec::new());
    let spec = alpine(
        "roolify-t-job",
        "roolify-test",
        &["sh", "-c", "echo hi; exit 3"],
    );
    let code = e
        .run_job(&spec, std::time::Duration::from_secs(30), &|l| {
            lines.lock().unwrap().push(l);
        })
        .await
        .unwrap();
    assert_eq!(code, 3);
    assert!(lines.lock().unwrap().iter().any(|l| l.trim() == "hi"));
    assert!(
        e.image_of("roolify-t-job").await.unwrap().is_none(),
        "removed"
    );

    let hang = alpine("roolify-t-hang", "roolify-test", &["sleep", "60"]);
    let err = e
        .run_job(&hang, std::time::Duration::from_secs(2), &|_| {})
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
    assert!(
        e.image_of("roolify-t-hang").await.unwrap().is_none(),
        "removed"
    );
}

#[tokio::test]
#[ignore = "needs docker"]
async fn a_connected_alias_resolves_on_the_new_network() {
    let e = DockerEngine::connect().unwrap();
    for n in ["roolify-test", "roolify-test-app"] {
        e.ensure_network(n).await.unwrap();
    }
    e.pull("alpine:3.20", None, &|_| {}).await.unwrap();
    let target = alpine("roolify-t-target", "roolify-test", &["sleep", "60"]);
    e.run(&target).await.unwrap();
    e.connect("roolify-t-target", "roolify-test-app", &["named".into()])
        .await
        .unwrap();
    e.connect("roolify-t-target", "roolify-test-app", &["named".into()])
        .await
        .unwrap();
    let probe = alpine(
        "roolify-t-probe",
        "roolify-test-app",
        &["getent", "hosts", "named"],
    );
    let code = e
        .run_job(&probe, std::time::Duration::from_secs(30), &|_| {})
        .await
        .unwrap();
    assert_eq!(code, 0);
    e.stop_graceful("roolify-t-target", std::time::Duration::from_secs(1))
        .await
        .unwrap();
    assert!(!e.is_running("roolify-t-target").await.unwrap());
    e.remove("roolify-t-target").await.unwrap();
    e.stop_graceful("roolify-t-target", std::time::Duration::from_secs(1))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "needs docker"]
async fn a_crashing_container_counts_restarts() {
    let e = DockerEngine::connect().unwrap();
    e.ensure_network("roolify-test").await.unwrap();
    e.pull("alpine:3.20", None, &|_| {}).await.unwrap();
    let crash = alpine("roolify-t-crash", "roolify-test", &["sh", "-c", "exit 1"]);
    e.run(&crash).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(e.restarts("roolify-t-crash").await.unwrap() >= 1);
    e.remove("roolify-t-crash").await.unwrap();
}

#[tokio::test]
#[ignore = "needs docker"]
async fn a_healthcheck_and_options_reach_docker() {
    let e = DockerEngine::connect().unwrap();
    e.remove("roolify-t-health").await.unwrap();
    e.ensure_network("roolify-test").await.unwrap();
    e.pull("alpine:3.20", None, &|_| {}).await.unwrap();
    let mut spec = spec("roolify-t-health", "t", vec![]);
    spec.image = "alpine:3.20".into();
    spec.cmd = Some(vec!["sleep".into(), "60".into()]);
    spec.advanced = roolify::advanced::parse(
        "healthcheck:\n  test: [CMD, 'true']\n  interval: 1s\ninit: true\nshm_size: 64m\nulimits:\n  nofile: 4096\n",
    )
    .unwrap();
    e.run(&spec).await.unwrap();
    let mut status = None;
    for _ in 0..20 {
        status = e.health_status("roolify-t-health").await.unwrap();
        if status.as_deref() == Some("healthy") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    e.remove("roolify-t-health").await.unwrap();
    assert_eq!(status.as_deref(), Some("healthy"));
}

#[tokio::test]
#[ignore = "needs docker"]
async fn a_shell_runs_in_a_container_and_answers_on_its_tty() {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let e = DockerEngine::connect().unwrap();
    e.remove("roolify-t-shell").await.unwrap();
    e.ensure_network("roolify-test").await.unwrap();
    e.pull("alpine:3.20", None, &|_| {}).await.unwrap();
    let shell = alpine("roolify-t-shell", "roolify-test", &["sleep", "60"]);
    e.run(&shell).await.unwrap();
    // Alpine has sh but no bash.
    assert!(!e
        .exec_ok("roolify-t-shell", &["bash", "-c", "exit 0"])
        .await
        .unwrap());
    let mut shell = roolify::terminal::open_shell(&e, "roolify-t-shell", 80, 24)
        .await
        .unwrap()
        .expect("sh");
    let tty = &mut shell.tty;
    e.resize_tty(&tty.id, 100, 30).await.unwrap();
    tty.input
        .write_all(b"stty size; echo done-$((40+2))\n")
        .await
        .unwrap();
    let mut seen = String::new();
    while !seen.contains("done-42") {
        let chunk = tokio::time::timeout(std::time::Duration::from_secs(5), tty.output.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(seen.contains("30 100"), "{seen}");
    // Hung up, the shell is gone from the container.
    shell.hang_up(&e).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!e
        .exec_ok(
            "roolify-t-shell",
            &["sh", "-c", "ps -o args | grep -q '^sh$'"]
        )
        .await
        .unwrap());
    e.remove("roolify-t-shell").await.unwrap();
}
