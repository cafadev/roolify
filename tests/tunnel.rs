use base64::Engine as _;
use roolify::tunnel::{container_name, read_token, spec, IMAGE, NETWORK};

fn token(json: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(json)
}

#[test]
fn a_tunnel_token_is_base64_json_with_account_tunnel_and_secret() {
    let good = token(r#"{"a":"acc","t":"0b4c-uuid","s":"c2VjcmV0"}"#);
    assert_eq!(read_token(&good), Ok(good.clone()));
    // Cloudflare shows the token inside a command; the command is fine too.
    assert_eq!(
        read_token(&format!(" cloudflared service install {good}\n")),
        Ok(good.clone())
    );
    for bad in [
        "",
        "not a token",
        &token(r#"{"a":"acc","t":"uuid"}"#),
        &token(r#"{"a":"acc","t":"uuid","s":5}"#),
        &token("[1,2]"),
    ] {
        assert!(read_token(bad).is_err(), "{bad} must be refused");
    }
}

#[test]
fn the_tunnel_container_gets_the_token_only_through_its_environment() {
    let s = spec("shop", "TOKEN");
    assert_eq!(s.name, container_name("shop"));
    // No slug has an underscore: no other container can have this name.
    assert_eq!(s.name, "roolify_tunnel_shop");
    assert_eq!(s.image, IMAGE);
    assert!(IMAGE.starts_with("cloudflare/cloudflared:2"), "pinned");
    // Its own network, shared with Caddy only: a hostname added in
    // Cloudflare cannot reach the Apps or databases on `roolify`.
    assert_eq!(s.network, NETWORK);
    assert_ne!(NETWORK, roolify::deploy::NETWORK);
    assert!(s.extra_networks.is_empty());
    assert_eq!(s.env, vec![("TUNNEL_TOKEN".into(), "TOKEN".into())]);
    let cmd = s.cmd.unwrap();
    assert_eq!(cmd, vec!["tunnel", "run"]);
    // A deploy's cleanup removes every container labelled with the App.
    assert!(!s.labels.contains_key("roolify.app"));
    assert!(s.ports.is_empty(), "nothing is published on the host");
}

#[test]
fn caddy_joins_the_tunnel_network() {
    let caddy = roolify::boot::caddy_spec(std::path::Path::new("/data/caddy"), true);
    assert_eq!(caddy.network, roolify::deploy::NETWORK);
    assert_eq!(caddy.extra_networks, vec![(NETWORK.to_string(), vec![])]);
}
