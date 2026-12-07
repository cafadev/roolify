//! Which images a cleanup removes, and how Docker's output is read.
use roolify::disk::{self, Image};

#[test]
fn names_read_the_way_docker_lists_them() {
    assert_eq!(disk::canonical("nginx"), vec!["nginx:latest"]);
    assert_eq!(
        disk::canonical("docker.io/library/nginx:1.27"),
        vec!["nginx:1.27"]
    );
    assert_eq!(
        disk::canonical("registry.example.com:5000/team/app"),
        vec!["registry.example.com:5000/team/app:latest"]
    );
    assert_eq!(
        disk::canonical("postgres:16@sha256:abc"),
        vec!["postgres:16", "postgres@sha256:abc"]
    );
    assert!(disk::canonical(" ").is_empty());
}

fn image(id: &str, refs: &[&str]) -> Image {
    Image {
        id: id.into(),
        refs: refs.iter().map(|r| (*r).to_string()).collect(),
    }
}

#[test]
fn only_images_no_deployment_names_go() {
    let images = vec![
        // The rollback image of a Git component: kept.
        image("sha256:a", &["roolify/blog:41"]),
        // Pulled by name and by digest: kept through either.
        image("sha256:b", &["nginx:latest", "nginx@sha256:n"]),
        image("sha256:c", &["postgres@sha256:p"]),
        // Nobody names these.
        image("sha256:d", &["alpine:3.20", "alpine@sha256:x"]),
        image("sha256:e", &[]),
        image("sha256:f", &["redis@sha256:r"]),
    ];
    let keep = vec![
        "roolify/blog:41".to_string(),
        "docker.io/library/nginx".to_string(),
        "postgres:16@sha256:p".to_string(),
    ];
    assert_eq!(
        disk::removable(&images, &keep),
        vec![
            vec!["alpine:3.20".to_string()],
            vec!["sha256:e".to_string()],
            vec!["sha256:f".to_string()],
        ]
    );
}

#[test]
fn docker_output_is_read_line_by_line() {
    let df = vec![
        r#"{"Active":"2","Reclaimable":"1.1GB (45%)","Size":"2.4GB","TotalCount":"5","Type":"Images"}"#.to_string(),
        "WARNING: something".to_string(),
    ];
    let rows = disk::parse_usage(&df);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "Images");
    assert_eq!(rows[0].reclaimable, "1.1GB (45%)");

    let ls = vec![
        r#"{"ID":"sha256:b","Repository":"nginx","Tag":"latest","Digest":"sha256:n"}"#.to_string(),
        r#"{"ID":"sha256:b","Repository":"nginx","Tag":"1.27","Digest":"sha256:n"}"#.to_string(),
        r#"{"ID":"sha256:e","Repository":"<none>","Tag":"<none>","Digest":"<none>"}"#.to_string(),
    ];
    assert_eq!(
        disk::parse_images(&ls),
        vec![
            image(
                "sha256:b",
                &["nginx:latest", "nginx@sha256:n", "nginx:1.27"]
            ),
            image("sha256:e", &[]),
        ]
    );
}
