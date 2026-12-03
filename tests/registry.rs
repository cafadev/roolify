//! Which registry an image comes from, and how a typed host is read.
use roolify::registry::{host_of, normalize_host};

#[test]
fn an_image_names_its_registry() {
    assert_eq!(host_of("nginx"), "docker.io");
    assert_eq!(host_of("nginx:1.27"), "docker.io");
    assert_eq!(host_of("acme/web:1"), "docker.io");
    assert_eq!(host_of("ghcr.io/acme/web:1"), "ghcr.io");
    assert_eq!(
        host_of("registry.example.com:5000/web@sha256:abc"),
        "registry.example.com:5000"
    );
    assert_eq!(host_of("localhost/web"), "localhost");
    assert_eq!(host_of("docker.io/library/nginx"), "docker.io");
}

#[test]
fn a_typed_host_is_reduced_to_the_registry_name() {
    assert_eq!(
        normalize_host("https://ghcr.io/").as_deref(),
        Some("ghcr.io")
    );
    assert_eq!(normalize_host(" GHCR.io ").as_deref(), Some("ghcr.io"));
    assert_eq!(
        normalize_host("index.docker.io").as_deref(),
        Some("docker.io")
    );
    assert_eq!(
        normalize_host("registry-1.docker.io").as_deref(),
        Some("docker.io")
    );
    assert_eq!(
        normalize_host("registry.example.com:5000").as_deref(),
        Some("registry.example.com:5000")
    );
    assert_eq!(normalize_host(""), None);
    assert_eq!(normalize_host("ghcr.io/acme"), None);
    assert_eq!(normalize_host("my registry"), None);
}
