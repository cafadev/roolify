//! Routing options: which name redirects, and which uploads pass.
use roolify::routing::{alias, check_certificate, APEX_TO_WWW, WWW_TO_APEX};

const CERT: &str = include_str!("support/tls/cert.pem");
const KEY: &str = include_str!("support/tls/key.pem");
const OTHER_KEY: &str = include_str!("support/tls/other-key.pem");

#[test]
fn the_other_name_redirects_to_the_domain() {
    assert_eq!(
        alias("example.com", Some(WWW_TO_APEX)).as_deref(),
        Some("www.example.com")
    );
    assert_eq!(
        alias("www.example.com", Some(APEX_TO_WWW)).as_deref(),
        Some("example.com")
    );
    assert_eq!(alias("example.com", None), None);
    // A mode that does not fit the domain adds no name.
    assert_eq!(alias("www.example.com", Some(WWW_TO_APEX)), None);
    assert_eq!(alias("example.com", Some(APEX_TO_WWW)), None);
    assert_eq!(alias("www.com", Some(APEX_TO_WWW)), None);
}

#[test]
fn a_matching_certificate_passes_until_it_expires() {
    // notAfter=Dec  2 00:49:20 2036 GMT, as `openssl x509 -enddate` reads it.
    let (not_after, chain) = check_certificate(CERT, KEY, 0).unwrap();
    assert_eq!(not_after, 2_111_791_760);
    // Stored re-encoded: only the certificate blocks, whatever came around them.
    assert_eq!(chain, CERT.trim());
    let messy = format!("subject=CN shop\r\n{}", CERT.replace('\n', "\r\n"));
    assert_eq!(check_certificate(&messy, KEY, 0).unwrap().1, CERT.trim());
    assert_eq!(
        check_certificate(CERT, KEY, not_after),
        Err("The certificate has expired.")
    );
}

#[test]
fn a_key_that_does_not_match_is_refused() {
    assert_eq!(
        check_certificate(CERT, OTHER_KEY, 0),
        Err("The private key does not match the certificate.")
    );
}

#[test]
fn a_key_pasted_with_the_certificate_is_refused() {
    let bundle = format!("{CERT}{KEY}");
    assert_eq!(
        check_certificate(&bundle, KEY, 0),
        Err("Paste the private key in its own field, not with the certificate.")
    );
}

#[test]
fn garbage_is_refused() {
    assert_eq!(
        check_certificate("nope", KEY, 0),
        Err("Paste the certificate as PEM.")
    );
    assert_eq!(
        check_certificate(CERT, "nope", 0),
        Err("Paste the private key as PEM, without a passphrase.")
    );
    // A truncated certificate never panics.
    let cut = CERT.replace("-----END CERTIFICATE-----", "");
    assert!(check_certificate(&cut[..cut.len() / 2], KEY, 0).is_err());
}

#[test]
fn a_certificate_names_its_hosts() {
    use roolify::routing::{cert_names, uncovered};
    assert_eq!(
        cert_names(CERT),
        ["shop.example.com", "www.shop.example.com"]
    );
    // No SAN: the CN names it.
    let cn_only = include_str!("support/tls/cn-only-cert.pem");
    assert_eq!(cert_names(cn_only), ["shop.example.com"]);
    assert_eq!(
        uncovered(cn_only, &["shop.example.com", "www.shop.example.com"]).as_deref(),
        Some("www.shop.example.com")
    );
    let other = include_str!("support/tls/other-cert.pem");
    assert_eq!(
        uncovered(other, &["shop.example.com"]).as_deref(),
        Some("shop.example.com")
    );
    assert_eq!(
        uncovered(CERT, &["SHOP.example.com", "www.shop.example.com"]),
        None
    );
    // A wildcard covers one label, no more and no less.
    let wild = include_str!("support/tls/wildcard-cert.pem");
    assert_eq!(uncovered(wild, &["a.example.com"]), None);
    assert!(uncovered(wild, &["example.com"]).is_some());
    assert!(uncovered(wild, &["a.b.example.com"]).is_some());
    // Garbage names nothing and never panics.
    assert!(cert_names("nope").is_empty());
}

#[test]
fn a_route_is_a_domain_or_a_domain_and_a_path() {
    use roolify::routing::{parse_route, Route};
    let r = |host: &str, path: Option<&str>| Route {
        host: host.into(),
        path: path.map(Into::into),
    };
    assert_eq!(parse_route("example.com"), Ok(r("example.com", None)));
    assert_eq!(
        parse_route("example.com/api/v2"),
        Ok(r("example.com", Some("/api/v2")))
    );
    for bad in [
        "example.com/",
        "example.com/api/",
        "example.com//api",
        "example.com/../admin",
        "example.com/a b",
        "example.com/*",
        "Example.com/api",
        "localhost/api",
    ] {
        assert!(parse_route(bad).is_err(), "{bad}");
    }
}

#[test]
fn only_one_label_under_a_base_domain_is_given_out() {
    use roolify::routing::under_base;
    assert!(under_base("shop.apps.example.com", "apps.example.com"));
    assert!(!under_base("apps.example.com", "apps.example.com"));
    assert!(!under_base("a.shop.apps.example.com", "apps.example.com"));
    assert!(!under_base("shopapps.example.com", "apps.example.com"));
}
