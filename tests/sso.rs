//! Sign-in providers: which answers count as a verified email, and the
//! authorization request the browser is sent with.
use roolify::sso::{self, Config, Flow, Identity, Provider};
use serde_json::json;

#[test]
fn github_counts_only_the_primary_verified_email() {
    let list = json!([
        {"email": "old@example.com", "primary": false, "verified": true},
        {"email": "Ops@Example.com", "primary": true, "verified": true},
    ]);
    assert_eq!(
        sso::verified(Provider::Github, &list),
        Some(Identity {
            email: "ops@example.com".into(),
            name: None
        })
    );
    let unverified = json!([{"email": "ops@example.com", "primary": true, "verified": false}]);
    assert_eq!(sso::verified(Provider::Github, &unverified), None);
    let no_primary = json!([{"email": "ops@example.com", "primary": false, "verified": true}]);
    assert_eq!(sso::verified(Provider::Github, &no_primary), None);
}

#[test]
fn oidc_needs_email_verified_true() {
    let ok = json!({"sub": "1", "email": "ops@example.com", "email_verified": true, "name": "Ops"});
    assert_eq!(
        sso::verified(Provider::Oidc, &ok),
        Some(Identity {
            email: "ops@example.com".into(),
            name: Some("Ops".into())
        })
    );
    // Some providers send the flag as a string.
    let text = json!({"email": "ops@example.com", "email_verified": "true"});
    assert!(sso::verified(Provider::Google, &text).is_some());
    for body in [
        json!({"email": "ops@example.com", "email_verified": false}),
        json!({"email": "ops@example.com"}),
        json!({"email_verified": true}),
        json!({"email": "not-an-email", "email_verified": true}),
    ] {
        assert_eq!(sso::verified(Provider::Oidc, &body), None, "{body}");
    }
}

#[test]
fn the_pkce_challenge_is_s256() {
    // Python: base64.urlsafe_b64encode(hashlib.sha256(v).digest()).rstrip(b"=")
    assert_eq!(
        sso::challenge("dBjftJeZ4CVP-mJ92K9iOMt6p5_y2-AZ6zLzPLMaIF4"),
        "0tVwYmAGojZjRQTCOw59U56T3DFeycfHajIbtqSXlO4"
    );
    assert_ne!(sso::random_token().unwrap(), sso::random_token().unwrap());
}

#[test]
fn github_asks_only_for_the_email_scope() {
    let c = Config {
        client_id: "cid".into(),
        client_secret: "never-in-the-url".into(),
        ..Config::default()
    };
    let url = sso::authorize_url(
        Provider::Github,
        &c,
        "https://panel.example.com/cb",
        "st",
        "ver",
    )
    .unwrap();
    assert!(url.starts_with("https://github.com/login/oauth/authorize?"));
    assert!(url.contains("scope=user%3Aemail&"));
    assert!(url.contains("client_id=cid"));
    assert!(url.contains("state=st"));
    assert!(url.contains(&format!("code_challenge={}", sso::challenge("ver"))));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("redirect_uri=https%3A%2F%2Fpanel.example.com%2Fcb"));
    assert!(!url.contains("never-in-the-url"));
    assert!(!url.contains("ver&"), "the verifier stays in the session");
}

#[test]
fn oidc_endpoints_must_be_https() {
    assert!(sso::is_https("https://id.example.com/token"));
    assert!(!sso::is_https("http://id.example.com/token"));
    assert!(!sso::is_https("id.example.com/token"));
    assert!(!sso::is_https("file:///etc/passwd"));
}

#[test]
fn a_flow_matches_only_its_provider_state_and_ten_minutes() {
    let flow = Flow {
        provider: "github".into(),
        state: "st".into(),
        verifier: "v".into(),
        at: 1_000,
    };
    assert!(flow.matches("github", Some("st"), 1_000));
    assert!(flow.matches("github", Some("st"), 1_000 + 599));
    assert!(!flow.matches("github", Some("st"), 1_000 + 600), "expired");
    assert!(!flow.matches("github", Some("st"), 999), "from the future");
    assert!(
        !flow.matches("google", Some("st"), 1_000),
        "another provider"
    );
    assert!(!flow.matches("github", Some("other"), 1_000));
    assert!(!flow.matches("github", None, 1_000));
}

#[test]
fn allowed_domains_match_the_whole_domain() {
    let open = Config::default();
    assert!(open.allows("anyone@anywhere.com"));
    let c = Config {
        allowed_domains: vec!["company.com".into()],
        ..Config::default()
    };
    assert!(c.allows("dev@company.com"));
    assert!(c.allows("Dev@Company.COM"));
    assert!(!c.allows("dev@evilcompany.com"));
    assert!(!c.allows("dev@sub.company.com"));
    assert!(!c.allows("dev@company.com.evil.io"));
    assert!(!c.allows("company.com"));
}

#[test]
fn the_domain_list_is_parsed_forgivingly() {
    assert_eq!(
        sso::parse_domains(" Company.com, @other.org\nthird.io ,, "),
        Ok(vec![
            "company.com".to_string(),
            "other.org".into(),
            "third.io".into()
        ])
    );
    assert!(sso::parse_domains("not a domain!").is_err());
    assert!(sso::parse_domains("dev@company.com").is_err());
    assert_eq!(sso::parse_domains(""), Ok(vec![]));
}
