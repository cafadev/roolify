use roolify::preview::{copy_slug, parse, Action, PullRequest};
use serde_json::json;

fn github(action: &str, head_repo: serde_json::Value) -> Vec<u8> {
    json!({
        "action": action,
        "number": 12,
        "pull_request": {
            "number": 12,
            "merged": action == "closed",
            "head": {"ref": "feature/login", "sha": "c0ffee", "repo": head_repo},
            "base": {"ref": "main", "repo": {"id": 7, "full_name": "acme/web"}},
        },
    })
    .to_string()
    .into_bytes()
}

fn same_repo() -> serde_json::Value {
    json!({"id": 7, "full_name": "acme/web"})
}

fn gitlab(action: &str, oldrev: Option<&str>, source_project: i64) -> Vec<u8> {
    let mut attrs = json!({
        "iid": 5, "action": action,
        "source_branch": "feature/login", "target_branch": "main",
        "source_project_id": source_project, "target_project_id": 3,
    });
    if let Some(o) = oldrev {
        attrs["oldrev"] = json!(o);
    }
    json!({"object_kind": "merge_request", "object_attributes": attrs})
        .to_string()
        .into_bytes()
}

fn pr(number: i64, action: Option<Action>, fork: bool) -> PullRequest {
    PullRequest {
        number,
        action,
        head: "feature/login".into(),
        base: "main".into(),
        fork,
    }
}

#[test]
fn github_gitea_and_forgejo_pull_requests_parse() {
    // GitHub says synchronize, Gitea and Forgejo say synchronized.
    for (action, want) in [
        ("opened", Some(Action::Open)),
        ("reopened", Some(Action::Open)),
        ("synchronize", Some(Action::Update)),
        ("synchronized", Some(Action::Update)),
        ("closed", Some(Action::Close)),
        ("edited", None),
        ("labeled", None),
    ] {
        assert_eq!(
            parse(&github(action, same_repo())),
            Some(pr(12, want, false)),
            "{action}"
        );
    }
}

#[test]
fn a_pull_request_from_a_fork_says_so() {
    let fork = json!({"id": 99, "full_name": "stranger/web"});
    assert!(parse(&github("opened", fork)).unwrap().fork);
    // A deleted fork leaves no head repo.
    assert!(
        parse(&github("opened", serde_json::Value::Null))
            .unwrap()
            .fork
    );
}

#[test]
fn gitlab_merge_requests_parse() {
    for (action, oldrev, want) in [
        ("open", None, Some(Action::Open)),
        ("reopen", None, Some(Action::Open)),
        ("update", Some("abc"), Some(Action::Update)),
        // An update without oldrev changed the title, not the code.
        ("update", None, None),
        ("close", None, Some(Action::Close)),
        ("merge", None, Some(Action::Close)),
    ] {
        assert_eq!(
            parse(&gitlab(action, oldrev, 3)),
            Some(pr(5, want, false)),
            "{action}"
        );
    }
    assert!(parse(&gitlab("open", None, 4)).unwrap().fork);
}

#[test]
fn a_push_is_not_a_pull_request() {
    let push = json!({"ref": "refs/heads/main", "after": "c0ffee"}).to_string();
    assert_eq!(parse(push.as_bytes()), None);
    assert_eq!(parse(b"not json"), None);
}

#[test]
fn a_copy_keeps_its_name_under_the_previews_slug() {
    assert_eq!(
        copy_slug("web-pr-12", "web", "web", Some("web")),
        "web-pr-12"
    );
    assert_eq!(
        copy_slug("web-pr-12", "web", "web-api", Some("api")),
        "web-pr-12-api"
    );
    // A slug from before Apps had components: the name, as a host label.
    assert_eq!(
        copy_slug("shop-pr-3", "shop", "legacy", Some("my_db")),
        "shop-pr-3-my-db"
    );
    let long = copy_slug(
        &format!("{}-pr-123456", "a".repeat(32)),
        "b",
        "legacy",
        Some(&format!("{}-x", "n".repeat(28))),
    );
    assert!(long.len() <= 63, "{long}");
    assert!(!long.ends_with('-'), "{long}");
}
