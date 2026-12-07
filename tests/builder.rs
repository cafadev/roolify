//! The real builder against a local repository: no network, no Docker.

use std::{path::Path, process::Command, sync::Mutex};

use roolify::builder::{Builder, CliBuilder};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "-C"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn repo(dir: &Path) -> (String, String) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("index.js"), "one").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "one"]);
    let first = git(dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("index.js"), "two").unwrap();
    git(dir, &["commit", "-q", "-am", "two"]);
    // Let a shallow fetch of an older commit through.
    git(
        dir,
        &["config", "uploadpack.allowReachableSHA1InWant", "true"],
    );
    (first, git(dir, &["rev-parse", "HEAD"]))
}

#[tokio::test]
async fn clones_the_branch_head_or_a_given_commit() {
    let tmp = std::env::temp_dir().join(format!("roolify-builder-{}", uuid::Uuid::new_v4()));
    let (first, head) = repo(&tmp.join("origin"));
    let url = format!("file://{}", tmp.join("origin").display());
    let b = CliBuilder::local(tmp.join("known_hosts"));
    let lines = Mutex::new(Vec::new());
    let on = |l: String| lines.lock().unwrap().push(l);

    let sha = b
        .checkout(&url, "main", None, None, &tmp.join("w1"), &on)
        .await
        .unwrap();
    assert_eq!(sha, head);
    assert_eq!(
        std::fs::read_to_string(tmp.join("w1/src/index.js")).unwrap(),
        "two"
    );

    let sha = b
        .checkout(&url, "main", Some(&first), None, &tmp.join("w2"), &on)
        .await
        .unwrap();
    assert_eq!(sha, first);
    assert_eq!(
        std::fs::read_to_string(tmp.join("w2/src/index.js")).unwrap(),
        "one"
    );

    // Running the step again starts from a clean checkout.
    let sha = b
        .checkout(&url, "main", None, None, &tmp.join("w1"), &on)
        .await
        .unwrap();
    assert_eq!(sha, head);

    let err = b
        .checkout(&url, "nope", None, None, &tmp.join("w3"), &on)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn makes_an_ed25519_deploy_key() {
    let b = CliBuilder::local(std::env::temp_dir().join("kh"));
    let (private, public) = b.keygen("roolify-web").await.unwrap();
    assert!(private.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
    assert!(public.starts_with("ssh-ed25519 ") && public.ends_with(" roolify-web"));
}

#[test]
fn the_containerd_image_store_is_detected_from_docker_info() {
    use roolify::builder::containerd_store;
    assert!(containerd_store(
        r#"[["driver-type","io.containerd.snapshotter.v1"]]"#
    ));
    assert!(!containerd_store(
        r#"[["Backing Filesystem","btrfs"],["Supports d_type","true"]]"#
    ));
    assert!(!containerd_store(""));
}

#[test]
fn a_small_free_disk_drops_the_whole_build_cache() {
    use roolify::builder::cache_trim_args;
    let gib = 1024 * 1024 * 1024;
    // A $4 droplet had 3 GiB free before a Node build that needed 2.6 GiB.
    assert_eq!(cache_trim_args(3 * gib), ["--all"]);
    assert_eq!(cache_trim_args(20 * gib), ["--max-used-space", "2gb"]);
}

#[tokio::test]
async fn a_dropped_command_takes_its_children_with_it() {
    let pidfile = std::env::temp_dir().join(format!("roolify-group-{}", uuid::Uuid::new_v4()));
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(format!("sleep 60 & echo $! > {}; wait", pidfile.display()));
    let cut = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        roolify::builder::run_cmd(&mut cmd, &|_| {}),
    )
    .await;
    assert!(cut.is_err(), "still running when dropped");
    let pid = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .to_string();
    let alive = || {
        Command::new("kill")
            .args(["-0", &pid])
            .status()
            .unwrap()
            .success()
    };
    for _ in 0..50 {
        if !alive() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive(), "the grandchild sleep {pid} was killed");
    let _ = std::fs::remove_file(&pidfile);
}
