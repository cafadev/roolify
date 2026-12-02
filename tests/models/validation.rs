use roolify::models::{apps, env_vars};

#[test]
fn slug_rules() {
    for ok in ["ab", "my-app", "a1", "x23456789012345678901234567890yz"] {
        assert!(apps::validate_slug(ok).is_ok(), "{ok}");
    }
    for bad in [
        "a",
        "My-App",
        "my_app",
        "-app",
        "app-",
        "1app",
        "a b",
        "x234567890123456789012345678901yz",
    ] {
        assert!(apps::validate_slug(bad).is_err(), "{bad}");
    }
}

#[test]
fn domain_rules() {
    for ok in ["example.com", "app.example.co.uk", "a-b.example.com"] {
        assert!(apps::validate_domain(ok).is_ok(), "{ok}");
    }
    let long_label = format!("{}.com", "a".repeat(64));
    for bad in [
        "example",
        "Example.com",
        "exa mple.com",
        "-a.example.com",
        "a..b.com",
        "http://x.com",
        "x.com/path",
        "a-.example.com",
        long_label.as_str(),
    ] {
        assert!(apps::validate_domain(bad).is_err(), "{bad}");
    }
}

#[test]
fn health_path_and_env_key_rules() {
    assert!(apps::validate_health_path("/healthz").is_ok());
    assert!(apps::validate_health_path("healthz").is_err());
    assert!(apps::validate_health_path("/a b").is_err());
    assert!(env_vars::validate_key("DATABASE_URL").is_ok());
    assert!(env_vars::validate_key("_X1").is_ok());
    for bad in ["database_url", "1KEY", "KEY-NAME", ""] {
        assert!(env_vars::validate_key(bad).is_err(), "{bad}");
    }
}
