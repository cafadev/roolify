//! Each tested catalog template starts the way Roolify deploys it, answers
//! HTTP on its public port, and fits in 150 MiB. Needs Docker; run with
//! `cargo test --test smoke_templates -- --ignored`, or one template with
//! `SMOKE=uptime-kuma`.

use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use roolify::{
    catalog::{self, TESTED},
    compose::{env_file, override_file, ENV, FILE, OVERRIDE},
};

const LIMIT_MIB: f64 = 150.0;
const SETTLE: Duration = Duration::from_secs(20);
const READY_WITHIN: Duration = Duration::from_secs(240);

/// `(ok, stdout, stderr)`; Compose warns on stderr, so data comes from stdout.
fn docker(args: &[&str]) -> (bool, String, String) {
    let out = Command::new("docker").args(args).output().expect("docker");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn compose(dir: &Path, project: &str, args: &[&str]) -> (bool, String, String) {
    let files = [FILE, OVERRIDE, "smoke.yaml"].map(|f| dir.join(f).display().to_string());
    let mut all = vec!["compose", "-p", project];
    for f in &files {
        all.extend(["-f", f.as_str()]);
    }
    all.extend(args);
    docker(&all)
}

/// `45.3MiB / 7.6GiB` -> 45.3
fn mib(usage: &str) -> f64 {
    let used = usage.split('/').next().unwrap_or("").trim();
    let split = used
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(used.len());
    let (n, unit) = used.split_at(split);
    let n: f64 = n.parse().unwrap_or(0.0);
    match unit {
        "GiB" => n * 1024.0,
        "KiB" => n / 1024.0,
        "B" => n / 1024.0 / 1024.0,
        _ => n,
    }
}

/// Start `name`, wait for HTTP on its public port, measure, tear down.
fn smoke(name: &str) -> Result<f64, String> {
    let t = catalog::find(name).unwrap().ok_or("no such template")?;
    let (service, port) = catalog::public(&t).ok_or("no public service")?;
    let dir = tempfile::tempdir().unwrap();
    let project = format!("smoke-{name}");
    let text = catalog::normalize(&t.compose).map_err(|e| e.to_string())?;
    std::fs::write(dir.path().join(FILE), &text).unwrap();
    std::fs::write(
        dir.path().join(OVERRIDE),
        override_file(&text, name, Some(&service)).unwrap(),
    )
    .unwrap();
    // The panel would route https traffic to it; the smoke test publishes
    // the port on loopback instead.
    let url = format!("http://{name}.127-0-0-1.sslip.io");
    let vars = catalog::project_env(&t.compose, Some(&url), catalog::secrets(&t.compose));
    std::fs::write(dir.path().join(ENV), env_file(&vars)).unwrap();
    std::fs::write(
        dir.path().join("smoke.yaml"),
        format!("services:\n  {service}:\n    ports:\n      - '127.0.0.1::{port}'\n"),
    )
    .unwrap();
    let _ = docker(&["network", "create", "roolify"]);

    let result = (|| {
        let (ok, _, err) = compose(dir.path(), &project, &["up", "-d", "--quiet-pull"]);
        if !ok {
            return Err(format!(
                "compose up failed: {}",
                err.trim().replace('\n', " | ")
            ));
        }
        let (_, mapped, _) = compose(dir.path(), &project, &["port", &service, &port.to_string()]);
        let host = mapped.trim().lines().last().unwrap_or("").to_string();
        let started = Instant::now();
        loop {
            let code = Command::new("curl")
                .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "-m", "5"])
                .arg(format!("http://{host}/"))
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            match code.parse::<u16>() {
                Ok(c) if (100..500).contains(&c) => break,
                _ if started.elapsed() > READY_WITHIN => {
                    let (_, logs, _) = compose(dir.path(), &project, &["logs", "--tail", "8"]);
                    return Err(format!(
                        "no HTTP answer on {host} (last {code:?}) | {}",
                        logs.trim().replace('\n', " | ")
                    ));
                }
                _ => std::thread::sleep(Duration::from_secs(3)),
            }
        }
        std::thread::sleep(SETTLE);
        let (_, ids, _) = compose(dir.path(), &project, &["ps", "-q"]);
        let ids: Vec<&str> = ids
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let mut args = vec!["stats", "--no-stream", "--format", "{{.MemUsage}}"];
        args.extend(&ids);
        let (ok, stats, err) = docker(&args);
        let lines: Vec<&str> = stats.lines().filter(|l| !l.trim().is_empty()).collect();
        if !ok || ids.is_empty() || lines.len() != ids.len() {
            return Err(format!("could not read memory for {ids:?}: {}", err.trim()));
        }
        Ok(lines.into_iter().map(mib).sum::<f64>())
    })();
    let _ = compose(dir.path(), &project, &["down", "-v", "--remove-orphans"]);
    let used = result?;
    if used > LIMIT_MIB {
        return Err(format!("uses {used:.0} MiB, over {LIMIT_MIB} MiB"));
    }
    Ok(used)
}

#[test]
fn memory_units_parse() {
    assert!((mib("45.3MiB / 7.6GiB") - 45.3).abs() < 1e-9);
    assert!((mib("1.5GiB / 8GiB") - 1536.0).abs() < 1e-9);
    assert!((mib("512KiB / 8GiB") - 0.5).abs() < 1e-9);
}

#[test]
#[ignore = "needs Docker and network"]
fn tested_templates_start_in_150_mib() {
    let only = std::env::var("SMOKE").ok();
    let names: Vec<&str> = TESTED
        .iter()
        .copied()
        .filter(|n| {
            only.as_deref()
                .is_none_or(|o| o.split(',').any(|x| x == *n))
        })
        .collect();
    assert!(!names.is_empty(), "SMOKE names no tested template");
    let mut failed = Vec::new();
    for name in names {
        match smoke(name) {
            Ok(mib) => println!("ok   {name:14} {mib:6.1} MiB"),
            Err(e) => {
                println!("FAIL {name:14} {e}");
                failed.push(name);
            }
        }
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}
