//! The real builder's `docker build` against a stand-in `docker` on PATH,
//! in a binary of its own so changing PATH races no other test.

use std::{path::Path, sync::Mutex};

use roolify::builder::{BuildOptions, Builder, CliBuilder};

/// A `docker` that records each call (`DOCKER_HOST|args`) and the value of
/// the first two build secrets' variables.
fn fake_docker(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let script = format!(
        "#!/bin/sh\necho \"$DOCKER_HOST|$*\" >> \"{log}\"\necho \"$ROOLIFY_BUILD_SECRET_0|$DOCKER_BUILDKIT|$ROOLIFY_BUILD_SECRET_1\" >> \"{env}\"\n",
        log = dir.join("calls").display(),
        env = dir.join("env").display(),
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

// Both change PATH: one at a time.
#[tokio::test]
#[serial_test::serial]
async fn a_build_uses_its_folder_dockerfile_args_and_secrets_through_the_environment() {
    let dir = std::env::temp_dir().join(format!("roolify-build-{}", uuid::Uuid::new_v4()));
    fake_docker(&dir.join("bin"));
    let work = dir.join("work");
    let api = work.join("src/services/api");
    std::fs::create_dir_all(api.join("docker")).unwrap();
    std::fs::write(api.join("docker/Prod.Dockerfile"), "FROM scratch").unwrap();
    // Outside the repository, reached through a link inside it.
    std::fs::create_dir_all(dir.join("outside")).unwrap();
    std::fs::write(dir.join("outside/Dockerfile"), "FROM scratch").unwrap();
    std::os::unix::fs::symlink(dir.join("outside"), work.join("src/escape")).unwrap();
    std::fs::create_dir_all(work.join("src/linked")).unwrap();
    std::os::unix::fs::symlink(
        dir.join("outside/Dockerfile"),
        work.join("src/linked/Dockerfile"),
    )
    .unwrap();

    // A build server: the same build, aimed at its Docker.
    let b = CliBuilder {
        docker_host: Some("ssh://root@203.0.113.9".into()),
        ..CliBuilder::local(dir.join("known_hosts"))
    };
    let lines = Mutex::new(Vec::new());
    let on = |l: String| lines.lock().unwrap().push(l);
    let opts = BuildOptions {
        dir: "services/api".into(),
        dockerfile: "docker/Prod.Dockerfile".into(),
        args: vec![("NODE_VERSION".into(), "22".into())],
        secrets: vec![("NPM_TOKEN".into(), "npm-very-secret".into())],
    };
    b.build(&work, "roolify/web:7", "web", &opts, &on)
        .await
        .unwrap();

    let calls = read(&dir.join("bin/calls"));
    assert!(
        !calls.contains("npm-very-secret"),
        "never an argument: {calls}"
    );
    let build = calls.lines().next().unwrap();
    let api = api.canonicalize().unwrap();
    assert_eq!(
        build,
        format!(
            "ssh://root@203.0.113.9|build --progress plain -t roolify/web:7 --label roolify.app=web -f {} --build-arg NODE_VERSION=22 --secret id=NPM_TOKEN,env=ROOLIFY_BUILD_SECRET_0 {}",
            api.join("docker/Prod.Dockerfile").display(),
            api.display()
        )
    );
    assert_eq!(
        read(&dir.join("bin/env")).lines().next(),
        Some("npm-very-secret|1|")
    );

    std::fs::remove_file(dir.join("bin/calls")).unwrap();
    for (dir_, file, why) in [
        ("escape", "", "outside the repository"),
        ("", "escape/Dockerfile", "outside the repository"),
        ("linked", "", "outside the repository"),
        ("services/api", "Nope.Dockerfile", "not found"),
        ("nope", "", "not found"),
    ] {
        let opts = BuildOptions {
            dir: dir_.into(),
            dockerfile: file.into(),
            ..BuildOptions::default()
        };
        let err = b
            .build(&work, "roolify/web:8", "web", &opts, &on)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(why), "{dir_} {file}: {err}");
    }
    assert_eq!(read(&dir.join("bin/calls")), "", "docker never ran");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn redact_masks_every_secret_value() {
    let opts = BuildOptions {
        secrets: vec![("A".into(), "alpha".into()), ("B".into(), String::new())],
        ..BuildOptions::default()
    };
    assert_eq!(
        opts.redact("token alpha and alpha"),
        "token ******** and ********"
    );
    assert_eq!(opts.redact("nothing"), "nothing");
}

#[tokio::test]
#[serial_test::serial]
async fn railpack_plans_with_secret_names_only() {
    let dir = std::env::temp_dir().join(format!("roolify-railpack-{}", uuid::Uuid::new_v4()));
    fake_docker(&dir.join("bin"));
    let railpack = dir.join("bin/railpack");
    std::fs::write(
        &railpack,
        format!(
            "#!/bin/sh\necho \"$*\" >> \"{}\"\n",
            dir.join("bin/railpack-calls").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &railpack,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let work = dir.join("work");
    std::fs::create_dir_all(work.join("src")).unwrap();
    let b = CliBuilder::local(dir.join("known_hosts"));
    let opts = BuildOptions {
        args: vec![("RAILPACK_NODE_VERSION".into(), "22".into())],
        secrets: vec![("NPM_TOKEN".into(), "npm-very-secret".into())],
        ..BuildOptions::default()
    };
    b.build(&work, "roolify/web:9", "web", &opts, &|_| {})
        .await
        .unwrap();
    let prepare = read(&dir.join("bin/railpack-calls"));
    assert!(
        prepare.contains("--env RAILPACK_NODE_VERSION=22"),
        "{prepare}"
    );
    assert!(
        prepare.contains(&format!(
            "--env NPM_TOKEN={}",
            roolify::builder::RAILPACK_PLACEHOLDER
        )),
        "{prepare}"
    );
    let calls = read(&dir.join("bin/calls"));
    let everything = format!("{prepare}{calls}");
    assert!(
        !everything.contains("npm-very-secret"),
        "never an argument: {everything}"
    );
    let build = calls.lines().find(|l| l.contains("buildx build")).unwrap();
    assert!(
        build.contains("--secret id=NPM_TOKEN,env=ROOLIFY_BUILD_SECRET_1"),
        "{build}"
    );
    assert!(read(&dir.join("bin/env")).contains("22|1|npm-very-secret"));
    let _ = std::fs::remove_dir_all(&dir);
}
