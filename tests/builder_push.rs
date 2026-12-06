//! The real builder's push and prune against a stand-in `docker` on PATH,
//! in a binary of their own so changing PATH races no other test.

use std::{path::Path, sync::Mutex};

use roolify::{
    builder::{Builder, CliBuilder},
    registry::Login,
};

/// A `docker` that records each call (`DOCKER_HOST|args`), what `login`
/// read on stdin, and the config dir it was given; `image ls` lists `images`.
fn fake_docker(dir: &Path, images: &[&str]) {
    std::fs::create_dir_all(dir).unwrap();
    let script = format!(
        r#"#!/bin/sh
echo "$DOCKER_HOST|$*" >> "{log}"
case "$*" in
  *" login "*) cat > "{stdin}"; echo "$2" > "{config}"; echo '{{}}' > "$2/config.json"; echo "WARNING! Your credentials are stored unencrypted in '$2/config.json'." >&2; echo "Configure a credential helper to remove this warning. See" >&2; echo "https://docs.docker.com/go/credential-store/" >&2; echo; echo "Login Succeeded" ;;
  *"image ls"*) printf '%s\n' {images} ;;
esac
"#,
        log = dir.join("calls").display(),
        stdin = dir.join("stdin").display(),
        config = dir.join("config").display(),
        images = images.join(" "),
    );
    let bin = dir.join("docker");
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{path}", dir.display()));
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

#[tokio::test]
async fn push_logs_in_through_stdin_and_a_throwaway_config_then_prunes_by_prefix() {
    let dir = std::env::temp_dir().join(format!("roolify-push-{}", uuid::Uuid::new_v4()));
    fake_docker(
        &dir,
        &[
            "ghcr.io/acme/web:web_1",
            "ghcr.io/acme/web:web_2",
            "ghcr.io/acme/web:web-api_3",
        ],
    );
    let b = CliBuilder {
        docker_host: Some("unix:///srv/docker.sock".into()),
        ..CliBuilder::local(dir.join("known_hosts"))
    };
    let lines = Mutex::new(Vec::new());
    let on = |l: String| lines.lock().unwrap().push(l);
    let login = Login {
        host: "ghcr.io".into(),
        username: "bot".into(),
        password: "s3cret-pass".into(),
    };
    b.push("ghcr.io/acme/web:web_2", &login, &on).await.unwrap();

    let calls = read(&dir.join("calls"));
    assert!(!calls.contains("s3cret-pass"), "never an argument: {calls}");
    assert_eq!(read(&dir.join("stdin")), "s3cret-pass");
    let config = read(&dir.join("config")).trim().to_string();
    assert!(
        !Path::new(&config).exists(),
        "the throwaway config is gone: {config}"
    );
    assert!(
        Path::new(&config).starts_with(dir.join("push")),
        "kept in the panel's data dir, which boot clears: {config}"
    );
    let calls: Vec<&str> = calls.lines().collect();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].starts_with("unix:///srv/docker.sock|--config "));
    assert!(calls[0].ends_with("login --username bot --password-stdin ghcr.io"));
    assert!(calls[1].ends_with("push ghcr.io/acme/web:web_2"));
    assert_eq!(
        calls[2],
        "unix:///srv/docker.sock|image rm ghcr.io/acme/web:web_2"
    );
    let shown = lines.lock().unwrap().clone();
    assert!(shown.contains(&"Login Succeeded".to_string()));
    assert!(
        !shown
            .iter()
            .any(|l| l.contains("unencrypted") || l.contains("credential")),
        "Docker's warning about the throwaway config stays out of the log: {shown:?}"
    );

    std::fs::remove_file(dir.join("calls")).unwrap();
    let removed = b
        .prune("ghcr.io/acme/web:web_", &["ghcr.io/acme/web:web_2".into()])
        .await
        .unwrap();
    assert_eq!(removed, ["ghcr.io/acme/web:web_1"], "web-api's tags stay");
    let _ = std::fs::remove_dir_all(&dir);
}
