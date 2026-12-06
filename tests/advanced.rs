//! Compose-style container settings and variable references.
use std::collections::BTreeMap;

use roolify::{
    advanced::{self, PortMap},
    vars::interpolate,
};

fn parse(yaml: &str) -> advanced::Advanced {
    advanced::parse(yaml).expect("valid settings")
}

#[test]
fn healthcheck_string_becomes_cmd_shell() {
    let a = parse("healthcheck:\n  test: pg_isready\n  interval: 5s\n  retries: 10\n");
    let h = a.healthcheck.expect("a healthcheck");
    assert_eq!(h.test, vec!["CMD-SHELL", "pg_isready"]);
    assert_eq!(h.interval_secs, 5);
    assert_eq!(h.retries, 10);
    assert_eq!(h.timeout_secs, 30);
}

#[test]
fn healthcheck_list_and_disable() {
    let a = parse("healthcheck:\n  test: [CMD, curl, -f, http://x]\n  timeout: 1m\n");
    let h = a.healthcheck.expect("a healthcheck");
    assert_eq!(h.test, vec!["CMD", "curl", "-f", "http://x"]);
    assert_eq!(h.timeout_secs, 60);
    assert!(parse("healthcheck:\n  disable: true\n")
        .healthcheck
        .is_none());
}

#[test]
fn depends_on_list_and_map() {
    assert_eq!(
        parse("depends_on: [postgresql]\n").depends_on,
        vec!["postgresql"]
    );
    assert_eq!(
        parse("depends_on:\n  postgresql:\n    condition: service_healthy\n").depends_on,
        vec!["postgresql"]
    );
}

#[test]
fn ports_host_container_udp() {
    let a = parse("ports:\n  - '22000:22000/udp'\n  - '8080:80'\n  - '3000'\n");
    assert_eq!(
        a.ports,
        vec![
            PortMap {
                host: 22000,
                container: 22000,
                udp: true
            },
            PortMap {
                host: 8080,
                container: 80,
                udp: false
            },
        ]
    );
    assert!(a.ignored.iter().any(|i| i.contains("3000")));
}

#[test]
fn refuses_privileged() {
    assert_eq!(
        advanced::parse("privileged: true\n").unwrap_err(),
        "Runs privileged."
    );
}

#[test]
fn refuses_docker_socket() {
    let err =
        advanced::parse("volumes:\n  - /var/run/docker.sock:/var/run/docker.sock\n").unwrap_err();
    assert_eq!(err, "Needs full control of the server (Docker socket).");
}

#[test]
fn refuses_host_network() {
    assert_eq!(
        advanced::parse("network_mode: host\n").unwrap_err(),
        "Uses the host network."
    );
}

#[test]
fn refuses_sys_admin() {
    assert_eq!(
        advanced::parse("cap_add: [SYS_ADMIN]\n").unwrap_err(),
        "Asks for capability SYS_ADMIN."
    );
    assert_eq!(parse("cap_add: [SYS_PTRACE]\n").cap_add, vec!["SYS_PTRACE"]);
}

#[test]
fn refuses_system_paths() {
    assert!(advanced::parse("volumes: ['/run/dbus:/run/dbus']\n").is_err());
}

#[test]
fn allows_localtime_read_only() {
    let a = parse("volumes:\n  - /etc/localtime:/etc/localtime\n");
    assert_eq!(a.host_files, vec!["/etc/localtime:/etc/localtime:ro"]);
}

#[test]
fn container_name_and_hostname_become_aliases() {
    let a = parse("container_name: db\nhostname: database\n");
    assert_eq!(a.aliases, vec!["db", "database"]);
}

#[test]
fn unknown_keys_are_ignored_and_listed() {
    let a = parse("platform: linux/amd64\nshm_size: 256m\ninit: true\n");
    assert_eq!(a.ignored, vec!["platform"]);
    assert_eq!(a.shm_size, Some(268_435_456));
    assert_eq!(a.init, Some(true));
}

#[test]
fn options_are_kept() {
    let a = parse(
        "ulimits:\n  nofile:\n    soft: 1024\n    hard: 2048\n  nproc: 65535\nsysctls:\n  net.core.somaxconn: 1024\nentrypoint: /bin/sh -c 'run me'\nuser: '1000'\nworking_dir: /app\n",
    );
    assert_eq!(
        a.ulimits,
        vec![
            ("nofile".to_string(), 1024, 2048),
            ("nproc".to_string(), 65535, 65535)
        ]
    );
    assert_eq!(
        a.sysctls,
        vec![("net.core.somaxconn".to_string(), "1024".to_string())]
    );
    assert_eq!(
        a.entrypoint,
        Some(vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "run me".to_string()
        ])
    );
    assert_eq!(a.user.as_deref(), Some("1000"));
    assert_eq!(a.working_dir.as_deref(), Some("/app"));
    assert!(advanced::parse("sysctls:\n  kernel.shmmax: 1\n").is_err());
}

#[test]
fn sizes_parse() {
    assert_eq!(advanced::sizes("1gb"), Some(1_073_741_824));
    assert_eq!(advanced::sizes("inf"), None);
    assert_eq!(advanced::sizes("1e300g"), None);
    assert_eq!(advanced::sizes("nan"), None);
    assert_eq!(advanced::sizes("256m"), Some(268_435_456));
    assert_eq!(advanced::sizes("1G"), Some(1_073_741_824));
    assert_eq!(advanced::sizes("512000"), Some(512_000));
    assert_eq!(advanced::sizes("lots"), None);
}

fn vars() -> BTreeMap<String, String> {
    BTreeMap::from([("A".to_string(), "x".to_string())])
}

#[test]
fn interpolation_follows_compose() {
    let v = vars();
    assert_eq!(interpolate("db://${A}/$A", &v), "db://x/x");
    assert_eq!(interpolate("${B:-d} ${B-e} ${A:-d}", &v), "d e x");
    assert_eq!(interpolate("$$A and $${A}", &v), "$A and ${A}");
    assert_eq!(interpolate("echo $HOME ${HOME}", &v), "echo $HOME ${HOME}");
    assert_eq!(interpolate("${B:?missing}", &v), "${B:?missing}");
    assert_eq!(interpolate("cost $5", &v), "cost $5");
}

/// What a non-admin's Compose file may not do, each with the reason shown.
#[test]
fn a_compose_file_is_screened_service_by_service() {
    let refused = [
        ("services:\n  x:\n    image: a\n    privileged: true\n", "x: Runs privileged."),
        ("services:\n  x:\n    image: a\n    volumes: ['/:/host']\n", "x: "),
        ("services:\n  x:\n    image: a\n    volumes: ['/home/me:/h']\n", "x: "),
        ("services:\n  x:\n    image: a\n    volumes: ['../../:/data']\n", "x: "),
        ("services:\n  x:\n    image: a\n    volumes: ['${ROOT}:/data']\n", "x: "),
        ("services:\n  x:\n    image: a\n    volumes:\n      - type: bind\n        source: /\n        target: /h\n", "x: "),
        ("services:\n  x:\n    image: a\n    pid: '${P}'\n", "x: "),
        ("services:\n  x:\n    image: a\n    pid: container:other\n", "x: "),
        ("services:\n  x:\n    image: a\n    userns_mode: host\n", "x: "),
        ("services:\n  x:\n    image: a\n    env_file: /etc/roolify/roolify.env\n", "x: "),
        ("services:\n  x:\n    image: a\n    security_opt: ['label:disable']\n", "x: "),
        ("services:\n  x:\n    image: a\n    network_mode: host\n", "x: Uses the host network."),
        ("services:\n  x:\n    image: a\n    volumes: ['/var/run/docker.sock:/s']\n", "x: "),
        ("x-bad: &bad\n  privileged: true\nservices:\n  x:\n    image: a\n    <<: *bad\n", "x: Runs privileged."),
        ("services:\n  x:\n    image: a\nvolumes:\n  d:\n    driver_opts: {type: none, o: bind, device: /}\n", "d"),
        ("services:\n  x:\n    image: a\nvolumes:\n  d:\n    external: true\n", "d"),
        ("include: [/etc/x.yml]\nservices:\n  x:\n    image: a\n", "include"),
        // A host port skips Caddy and its checks: Admins only.
        ("services:\n  x:\n    image: a\n    ports: ['8080:80']\n", "x: Only an Admin can publish host ports"),
    ];
    for (file, says) in refused {
        let err = advanced::screen_compose(file).expect_err(file);
        assert!(err.contains(says), "{file}: {err}");
    }
    let fine = "services:\n  web:\n    image: nginx:${TAG:-1}\n    environment:\n      A: ${A}\n    \
                volumes: ['./conf:/etc/nginx/conf.d:ro', 'data:/data', '/etc/localtime:/etc/localtime:ro']\n    \
                restart: unless-stopped\n    depends_on: [db]\n  \
                db:\n    image: postgres:16\nvolumes:\n  data: {}\n";
    advanced::screen_compose(fine).expect("a plain stack passes");
}

/// Files Compose runs with host access although a plain reading skips them:
/// a tag hides a value, a long form hides a path.
const BYPASSES: [&str; 6] = [
    "services:\n  x:\n    image: a\n    volumes: [ !x \"/:/host\" ]\n",
    "services:\n  x:\n    image: a\n    env_file: !x /etc/roolify/roolify.env\n",
    "services:\n  x:\n    image: a\n    env_file: [{path: /etc/roolify/roolify.env, required: false}]\n",
    "services:\n  x:\n    image: a\n    cap_add: !x [SYS_ADMIN]\n",
    "services:\n  x:\n    image: a\n    security_opt: !x [\"apparmor=unconfined\"]\n",
    "services:\n  x:\n    image: a\n    build: {context: ., dockerfile: /etc/roolify/roolify.env}\n",
];

#[test]
fn a_compose_file_cannot_hide_a_value_from_the_screen() {
    for file in BYPASSES {
        assert!(advanced::screen_compose(file).is_err(), "{file}");
    }
}

/// Any refused file stays refused when one of its values carries a tag.
#[test]
fn a_tag_never_turns_a_refused_file_into_an_accepted_one() {
    let refused = [
        "services:\n  x:\n    image: a\n    privileged: true\n",
        "services:\n  x:\n    image: a\n    volumes: ['/:/host']\n",
        "services:\n  x:\n    image: a\n    env_file: /etc/roolify/roolify.env\n",
        "services:\n  x:\n    image: a\n    cap_add: [SYS_ADMIN]\n",
        "services:\n  x:\n    image: a\n    security_opt: ['apparmor=unconfined']\n",
        "services:\n  x:\n    image: a\n    network_mode: host\n",
        "services:\n  x:\n    image: a\n    pid: host\n",
        "services:\n  x:\n    image: a\n    build: {context: /}\n",
    ];
    for file in refused {
        assert!(advanced::screen_compose(file).is_err(), "{file}");
        // Tag the value after the last key: `key: value` -> `key: !x value`.
        let (head, value) = file.trim_end().rsplit_once(": ").unwrap();
        for tag in ["!x", "!override", "!reset"] {
            let tagged = format!("{head}: {tag} {value}\n");
            assert!(advanced::screen_compose(&tagged).is_err(), "{tagged}");
        }
    }
    // A tag on a key is refused too.
    let key = "services:\n  x:\n    image: a\n    !x volumes: ['./d:/d']\n";
    assert!(advanced::screen_compose(key).is_err(), "{key}");
}

/// Host files mount read-only, the shared network is not the file's to
/// join or name itself on, and a volume's subpath stays inside it.
#[test]
fn a_compose_file_keeps_to_its_own_files_and_names() {
    let refused = [
        "services:\n  x:\n    image: a\n    volumes: ['/etc/localtime:/etc/localtime']\n",
        "services:\n  x:\n    image: a\n    volumes: ['/etc/timezone:/etc/timezone:rw']\n",
        "services:\n  x:\n    image: a\n    volumes:\n      - {type: bind, source: /dev/urandom, target: /dev/urandom}\n",
        "services:\n  x:\n    image: a\n    volumes:\n      - {type: bind, source: /etc/localtime, target: /t, read_only: false}\n",
        "services:\n  x:\n    image: a\n    networks: [roolify]\n",
        "services:\n  x:\n    image: a\n    networks:\n      roolify: {}\n",
        "services:\n  x:\n    image: a\n    networks:\n      default:\n        aliases: [blog-web]\n",
        "services:\n  x:\n    image: a\n    networks:\n      default:\n        ipv4_address: 172.18.0.2\n",
        "services:\n  x:\n    image: a\n    networks:\n      default:\n        ipv6_address: fd00::2\n",
        "services:\n  x:\n    image: a\n    networks:\n      default:\n        link_local_ips: [169.254.1.1]\n",
        "services:\n  x:\n    image: a\n    volumes:\n      - {type: volume, source: d, target: /d, volume: {subpath: ../other}}\n",
    ];
    for file in refused {
        assert!(advanced::screen_compose(file).is_err(), "{file}");
    }
    let fine = [
        "services:\n  x:\n    image: a\n    volumes: ['/etc/localtime:/etc/localtime:ro']\n",
        "services:\n  x:\n    image: a\n    volumes:\n      - {type: bind, source: /etc/localtime, target: /t, read_only: true}\n",
        "services:\n  x:\n    image: a\n    networks: [default, back]\nnetworks:\n  back: {}\n",
        "services:\n  x:\n    image: a\n    networks:\n      back: {priority: 1}\nnetworks:\n  back: {}\n",
        "services:\n  x:\n    image: a\n    volumes:\n      - {type: volume, source: d, target: /d, volume: {subpath: sub/dir}}\nvolumes:\n  d: {}\n",
    ];
    for file in fine {
        advanced::screen_compose(file).unwrap_or_else(|e| panic!("{file}: {e}"));
    }
}
