use roolify::settings::Settings;

#[test]
fn empty_env_values_mean_none() {
    let s: Settings = serde_json::from_value(serde_json::json!({
        "public_ip": "", "panel_domain": "  ", "acme_email": "", "manage_runtime": true
    }))
    .unwrap();
    assert_eq!(
        (s.public_ip, s.panel_domain, s.acme_email),
        (None, None, None)
    );
    assert!(s.manage_runtime);
}

#[test]
fn set_values_parse_and_bad_ip_is_an_error() {
    let s: Settings = serde_json::from_value(serde_json::json!({
        "public_ip": "203.0.113.7", "panel_domain": "panel.example.com"
    }))
    .unwrap();
    assert_eq!(s.public_ip, Some("203.0.113.7".parse().unwrap()));
    assert_eq!(s.panel_domain.as_deref(), Some("panel.example.com"));
    assert!(!s.manage_runtime);
    assert!(serde_json::from_value::<Settings>(serde_json::json!({"public_ip": "nope"})).is_err());
}
