//! Threshold alerts over the last 5 minutes of metrics. Open alerts live in
//! the `alerts` table, so a restart neither repeats nor loses one.

use std::collections::BTreeSet;

use loco_rs::Result;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};
use serde::Serialize;

use crate::models::_entities::{alert_rules, alerts, apps, metrics, servers};

pub const WINDOW_SECS: i64 = 300;
/// The metric of an uploaded certificate close to expiry: its value and
/// threshold are days.
pub const CERT: &str = "cert";
/// 5 minutes of 15 s ticks, less two for jitter.
pub const MIN_SAMPLES: usize = 18;

/// Whether every sample of the last 5 minutes is at or over `threshold`,
/// and there are enough of them to cover the window.
#[must_use]
pub fn breach(samples: &[(i64, f64)], threshold: f64, now: i64) -> bool {
    let mut n = 0;
    for (_, v) in samples.iter().filter(|(at, _)| *at > now - WINDOW_SECS) {
        if *v < threshold {
            return false;
        }
        n += 1;
    }
    n >= MIN_SAMPLES
}

/// An alert that opened or resolved on this evaluation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Transition {
    pub opened: bool,
    /// `None` is the host.
    pub app_id: Option<i64>,
    pub metric: String,
    pub value: f64,
    pub threshold: f64,
}

fn value(r: &metrics::Model, metric: &str) -> Option<f64> {
    match metric {
        "cpu" => Some(r.cpu),
        "mem" => Some(r.mem_pct),
        "disk" => r.disk_pct,
        _ => None,
    }
}

#[must_use]
pub fn label(metric: &str) -> &'static str {
    match metric {
        "cpu" => "CPU",
        "mem" => "Memory",
        CERT => "TLS certificate",
        crate::health::CRASH => "Container",
        crate::health::RESTARTS => "Restarts",
        crate::health::UNREACHABLE => "Server",
        crate::health::BACKUP => "Backup",
        crate::health::DRILL | crate::health::DRILL_SKIPPED => "Restore drill",
        _ => "Disk",
    }
}

fn at(unix: i64) -> sea_orm::prelude::DateTimeWithTimeZone {
    chrono::DateTime::from_timestamp(unix, 0)
        .unwrap_or_default()
        .into()
}

/// Open an alert for each series that breached a rule and has none open;
/// resolve each open alert whose latest sample is under the rule's
/// threshold, whose rule was turned off, or whose series stopped while the
/// host kept reporting. With no host samples (the panel was down) nothing
/// is known, so nothing resolves; nor does an App in `unread`, whose
/// server could not be read.
///
/// # Errors
/// Database failure.
pub async fn evaluate(
    db: &DatabaseConnection,
    now: i64,
    unread: &std::collections::HashSet<i64>,
) -> Result<Vec<Transition>> {
    let rules = alert_rules::Entity::find().all(db).await?;
    let recent = metrics::Entity::find()
        .filter(metrics::Column::At.gt(now - WINDOW_SECS))
        .order_by_asc(metrics::Column::At)
        .all(db)
        .await?;
    let open = alerts::Entity::find()
        .filter(alerts::Column::ResolvedAt.is_null())
        .all(db)
        .await?;
    let sampling = recent.iter().filter(|r| r.app_id.is_none()).count() >= MIN_SAMPLES;
    let mut series: BTreeSet<Option<i64>> = recent.iter().map(|r| r.app_id).collect();
    series.extend(open.iter().map(|a| a.app_id));
    let mut out = Vec::new();
    for app_id in series {
        // A silent series is idle only while its source reports.
        let known = sampling && !app_id.is_some_and(|id| unread.contains(&id));
        for rule in &rules {
            let samples: Vec<(i64, f64)> = recent
                .iter()
                .filter(|r| r.app_id == app_id)
                .filter_map(|r| Some((r.at, value(r, &rule.metric)?)))
                .collect();
            let last = samples.last().map(|s| s.1);
            let current = open
                .iter()
                .find(|a| a.app_id == app_id && a.metric == rule.metric);
            match current {
                None if rule.enabled && breach(&samples, rule.threshold, now) => {
                    let v = last.unwrap_or_default();
                    alerts::ActiveModel {
                        app_id: Set(app_id),
                        metric: Set(rule.metric.clone()),
                        value: Set(v),
                        threshold: Set(rule.threshold),
                        open_sent: Set(false),
                        resolve_sent: Set(false),
                        ..Default::default()
                    }
                    .insert(db)
                    .await?;
                    out.push(Transition {
                        opened: true,
                        app_id,
                        metric: rule.metric.clone(),
                        value: v,
                        threshold: rule.threshold,
                    });
                }
                Some(a) if !rule.enabled || last.map_or(known, |v| v < rule.threshold) => {
                    let mut row: alerts::ActiveModel = a.clone().into();
                    row.resolved_at = Set(Some(at(now)));
                    row.resolved_value = Set(last);
                    row.update(db).await?;
                    out.push(Transition {
                        opened: false,
                        app_id,
                        metric: a.metric.clone(),
                        value: last.unwrap_or(a.value),
                        threshold: a.threshold,
                    });
                }
                _ => {}
            }
        }
    }
    certificates(db, now, &open, &mut out).await?;
    Ok(out)
}

/// Open an alert for each uploaded certificate that expires within
/// `routing::CERT_WARN_DAYS`; resolve it once the certificate is replaced
/// or removed.
async fn certificates(
    db: &DatabaseConnection,
    now: i64,
    open: &[alerts::Model],
    out: &mut Vec<Transition>,
) -> Result<()> {
    let warn = crate::routing::CERT_WARN_DAYS;
    let expiring: Vec<(i64, f64)> = apps::Entity::find()
        .filter(apps::Column::TlsNotAfter.lte(now + warn * 86_400))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|a| Some((a.id, days_left(a.tls_not_after?, now))))
        .collect();
    let threshold = days_left(now + warn * 86_400, now);
    for (app_id, days) in &expiring {
        match open
            .iter()
            .find(|a| a.metric == CERT && a.app_id == Some(*app_id))
        {
            // Expiring is news: close the warning quietly and open anew.
            Some(a) if a.value >= 0.0 && *days < 0.0 => {
                let mut row: alerts::ActiveModel = a.clone().into();
                row.resolved_at = Set(Some(at(now)));
                row.resolved_value = Set(Some(*days));
                row.resolve_sent = Set(true);
                row.update(db).await?;
            }
            // The days left follow the clock.
            Some(a) => {
                if (a.value - days).abs() > 0.5 {
                    let mut row: alerts::ActiveModel = a.clone().into();
                    row.value = Set(*days);
                    row.update(db).await?;
                }
                continue;
            }
            None => {}
        }
        alerts::ActiveModel {
            app_id: Set(Some(*app_id)),
            metric: Set(CERT.into()),
            value: Set(*days),
            threshold: Set(threshold),
            open_sent: Set(false),
            resolve_sent: Set(false),
            ..Default::default()
        }
        .insert(db)
        .await?;
        out.push(Transition {
            opened: true,
            app_id: Some(*app_id),
            metric: CERT.into(),
            value: *days,
            threshold,
        });
    }
    for a in open.iter().filter(|a| a.metric == CERT) {
        if expiring.iter().any(|(id, _)| a.app_id == Some(*id)) {
            continue;
        }
        let mut row: alerts::ActiveModel = a.clone().into();
        row.resolved_at = Set(Some(at(now)));
        row.update(db).await?;
        out.push(Transition {
            opened: false,
            app_id: a.app_id,
            metric: CERT.into(),
            value: a.value,
            threshold: a.threshold,
        });
    }
    Ok(())
}

fn cert_title(who: &str, days: f64) -> String {
    if days < 0.0 {
        format!("{who}: TLS certificate expired")
    } else {
        format!("{who}: TLS certificate expires in {days:.0} days")
    }
}

/// Days from `now` to `t`, counting a started day; negative once past.
fn days_left(t: i64, now: i64) -> f64 {
    let secs = t - now;
    let days = if secs > 0 {
        (secs + 86_399) / 86_400
    } else {
        secs / 86_400 - 1
    };
    #[allow(clippy::cast_precision_loss)]
    let days = days as f64;
    days
}

/// All three rules, CPU first.
///
/// # Errors
/// Database failure.
pub async fn rules(db: &DatabaseConnection) -> Result<Vec<alert_rules::Model>> {
    Ok(alert_rules::Entity::find()
        .order_by_asc(alert_rules::Column::Id)
        .all(db)
        .await?)
}

/// # Errors
/// Database failure.
pub async fn save_rule(
    db: &DatabaseConnection,
    metric: &str,
    threshold: f64,
    enabled: bool,
) -> Result<()> {
    alert_rules::Entity::update_many()
        .col_expr(alert_rules::Column::Threshold, threshold.into())
        .col_expr(alert_rules::Column::Enabled, enabled.into())
        .filter(alert_rules::Column::Metric.eq(metric))
        .exec(db)
        .await?;
    Ok(())
}

/// An open alert as an alert row shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Open {
    pub app_id: Option<i64>,
    /// "Server" or the app's slug.
    pub who: String,
    pub slug: Option<String>,
    pub label: &'static str,
    pub value: String,
    pub threshold: String,
    pub since: String,
    /// The headline, for example "blog: CPU at 95 % for 5 minutes or more".
    pub title: String,
    /// Where to fix it, and the button's text.
    pub href: String,
    pub action: &'static str,
}

/// Open alerts, newest first.
///
/// # Errors
/// Database failure.
pub async fn open(db: &DatabaseConnection) -> Result<Vec<Open>> {
    let rows = alerts::Entity::find()
        .filter(alerts::Column::ResolvedAt.is_null())
        .order_by_desc(alerts::Column::Id)
        .all(db)
        .await?;
    let slugs: std::collections::HashMap<i64, String> = apps::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|a| (a.id, a.slug))
        .collect();
    let servers: std::collections::HashMap<i64, String> = servers::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|s| (s.id, s.name))
        .collect();
    Ok(rows
        .into_iter()
        .map(|a| {
            let slug = a.app_id.and_then(|id| slugs.get(&id).cloned());
            let who = slug.clone().unwrap_or_else(|| "Server".into());
            let server = a
                .subject_id
                .and_then(|id| servers.get(&id))
                .map(String::as_str);
            if let Some(w) = health_words(&a, slug.as_deref(), server) {
                return Open {
                    app_id: a.app_id,
                    who,
                    slug,
                    label: label(&a.metric),
                    value: w.value,
                    threshold: w.threshold,
                    since: a.created_at.format("%Y-%m-%d %H:%M").to_string(),
                    title: w.title,
                    href: w.href,
                    action: w.action,
                };
            }
            let (title, unit, href, action) = if a.metric == CERT {
                (
                    cert_title(&who, a.value),
                    "days",
                    slug.as_deref().map_or_else(
                        || "/projects".into(),
                        |s| format!("/apps/{s}/settings#routing"),
                    ),
                    "Upload a new one",
                )
            } else {
                (
                    format!(
                        "{who}: {} at {:.0} % for 5 minutes or more",
                        label(&a.metric),
                        a.value
                    ),
                    "%",
                    "/settings/alerts".into(),
                    "Alert settings",
                )
            };
            Open {
                app_id: a.app_id,
                who,
                slug,
                label: label(&a.metric),
                value: format!("{:.0} {unit}", a.value),
                threshold: format!("{:.0} {unit}", a.threshold),
                since: a.created_at.format("%Y-%m-%d %H:%M").to_string(),
                title,
                href,
                action,
            }
        })
        .collect())
}

/// What the channels hear when `a` opened, or when it resolved.
fn message(
    a: &alerts::Model,
    slug: Option<&str>,
    server: Option<&str>,
    resolved: bool,
    base: Option<&str>,
) -> crate::notify::Message {
    use crate::notify::{Event, Message};
    if let Some(w) = health_words(a, slug, server) {
        let (event, title, text) = if resolved {
            (Event::AlertResolved, w.resolved_title, w.resolved_text)
        } else {
            (Event::AlertOpened, w.title, w.text)
        };
        return Message {
            event,
            title,
            text,
            url: base.map(|u| format!("{u}{}", w.href)),
        };
    }
    let who = slug.unwrap_or("Server");
    let what = label(&a.metric);
    let (event, title, text) = match (resolved, a.resolved_value) {
        (false, _) if a.metric == CERT => (
            Event::AlertOpened,
            cert_title(who, a.value),
            "Upload a new certificate on its Settings page.".to_string(),
        ),
        (true, _) if a.metric == CERT => (
            Event::AlertResolved,
            format!("{who}: TLS certificate replaced"),
            "It no longer expires soon.".to_string(),
        ),
        (false, _) => (
            Event::AlertOpened,
            format!("{who}: {what} at {:.0} %", a.value),
            format!("Over {:.0} % for 5 minutes.", a.threshold),
        ),
        (true, Some(v)) => (
            Event::AlertResolved,
            format!("{who}: {what} back to {v:.0} %"),
            format!("Under {:.0} % again.", a.threshold),
        ),
        (true, None) => (
            Event::AlertResolved,
            format!("{who}: {what} alert closed"),
            "It stopped reporting; the app may have stopped.".to_string(),
        ),
    };
    let page = slug.map_or_else(|| "/projects".to_string(), |s| format!("/apps/{s}"));
    Message {
        event,
        title,
        text,
        url: base.map(|u| format!("{u}{page}")),
    }
}

/// Send every open or resolve not sent yet, oldest first, and mark each
/// sent. The table is the outbox, so a crash only delays a message.
///
/// # Errors
/// Database failure.
pub async fn deliver(
    db: &DatabaseConnection,
    settings: &crate::settings::Settings,
    key: &crate::secrets::SecretKey,
    notifier: &dyn crate::notify::Notifier,
) -> Result<()> {
    use sea_orm::Condition;
    let pending = alerts::Entity::find()
        .filter(
            Condition::any()
                .add(alerts::Column::OpenSent.eq(false))
                .add(
                    Condition::all()
                        .add(alerts::Column::ResolvedAt.is_not_null())
                        .add(alerts::Column::ResolveSent.eq(false)),
                ),
        )
        .order_by_asc(alerts::Column::Id)
        .all(db)
        .await?;
    if pending.is_empty() {
        return Ok(());
    }
    let base = crate::notify::panel_url(settings);
    for a in pending {
        let slug = match a.app_id {
            Some(id) => apps::Entity::find_by_id(id).one(db).await?.map(|p| p.slug),
            None => None,
        };
        let server = match a.subject_id {
            Some(id) if a.metric == crate::health::UNREACHABLE => servers::Entity::find_by_id(id)
                .one(db)
                .await?
                .map(|s| s.name),
            _ => None,
        };
        let mut row: alerts::ActiveModel = a.clone().into();
        if !a.open_sent {
            let m = message(
                &a,
                slug.as_deref(),
                server.as_deref(),
                false,
                base.as_deref(),
            );
            crate::notify::send(db, key, notifier, &m).await?;
            row.open_sent = Set(true);
        }
        if a.resolved_at.is_some() && !a.resolve_sent {
            let m = message(
                &a,
                slug.as_deref(),
                server.as_deref(),
                true,
                base.as_deref(),
            );
            crate::notify::send(db, key, notifier, &m).await?;
            row.resolve_sent = Set(true);
        }
        row.update(db).await?;
    }
    Ok(())
}

/// What a health alert (see [`crate::health`]) says, open and resolved.
struct Words {
    title: String,
    text: String,
    resolved_title: String,
    resolved_text: String,
    href: String,
    action: &'static str,
    value: String,
    threshold: String,
}

/// "30 hours", or "2 days" from 48 hours on.
fn age(hours: f64) -> String {
    if hours >= 48.0 {
        format!("{:.0} days", (hours / 24.0).floor())
    } else {
        format!("{hours:.0} hours")
    }
}

/// The words for a health alert; `None` for a threshold or certificate one.
fn health_words(a: &alerts::Model, slug: Option<&str>, server: Option<&str>) -> Option<Words> {
    use crate::health::{BACKUP, CRASH, DRILL, DRILL_SKIPPED, QUIET_SECS, RESTARTS, UNREACHABLE};
    let app = slug.unwrap_or("A component");
    let page = slug.map_or_else(|| "/projects".to_string(), |s| format!("/apps/{s}"));
    let quiet = format!("No restart for {} minutes.", QUIET_SECS / 60);
    let w = match a.metric.as_str() {
        CRASH if a.value > 0.0 => Words {
            title: format!("{app}: container crashed and was restarted"),
            text: "It exited and Docker started it again. Its logs say why.".into(),
            resolved_title: format!("{app}: running steadily again"),
            resolved_text: quiet,
            href: page,
            action: "Open app",
            value: format!("{:.0} restarts", a.value),
            threshold: String::new(),
        },
        CRASH => Words {
            title: format!("{app}: container stopped"),
            text: "Its container is not running, so it serves nothing.".into(),
            resolved_title: format!("{app}: running again"),
            resolved_text: "Its container runs again.".into(),
            href: page,
            action: "Open app",
            value: String::new(),
            threshold: String::new(),
        },
        RESTARTS => Words {
            title: format!(
                "{app}: restarting over and over ({:.0} restarts in {} minutes)",
                a.value,
                QUIET_SECS / 60
            ),
            text: "It exits soon after each start. Check its logs, or roll back.".into(),
            resolved_title: format!("{app}: restarts stopped"),
            resolved_text: quiet,
            href: page,
            action: "Open app",
            value: format!("{:.0} restarts", a.value),
            threshold: format!("{:.0} in {} minutes", a.threshold, QUIET_SECS / 60),
        },
        UNREACHABLE => {
            // No subject: the panel's own host.
            let name = server.map_or_else(|| "This server".to_string(), |n| format!("Server {n}"));
            Words {
                title: format!("{name}: out of reach"),
                text: "The panel cannot reach it over SSH, or its Docker does not answer. \
                       Its Apps may still run; deploys and checks there fail until it is back."
                    .into(),
                resolved_title: format!("{name}: reachable again"),
                resolved_text: "Its Docker answers again.".into(),
                href: "/settings/servers".into(),
                action: "Check servers",
                value: String::new(),
                threshold: String::new(),
            }
        }
        BACKUP => {
            let who = slug.map_or_else(|| "Panel".to_string(), str::to_string);
            Words {
                title: format!("{who} backup: no good backup for {}", age(a.value)),
                text: "Backups run daily; none has finished since. Check the bucket on the \
                       Settings page and the backup schedule."
                    .into(),
                resolved_title: format!("{who} backup: a backup finished again"),
                resolved_text: "The schedule works again.".into(),
                href: slug.map_or_else(
                    || "/settings".to_string(),
                    |s| format!("/apps/{s}/settings"),
                ),
                action: "Backup settings",
                value: format!("{:.0} h", a.value),
                threshold: format!("{:.0} h", a.threshold),
            }
        }
        DRILL => {
            let who = slug.map_or_else(|| "Panel".to_string(), str::to_string);
            Words {
                title: format!("{who} backup: restore drill failed"),
                text: "The newest backup did not restore into a throwaway container. The \
                       backup settings say why; until a drill passes, do not count on it."
                    .into(),
                resolved_title: format!("{who} backup: restore drill passed"),
                resolved_text: "The newest backup restored and passed its check.".into(),
                href: slug.map_or_else(
                    || "/settings".to_string(),
                    |s| format!("/apps/{s}/settings"),
                ),
                action: "Backup settings",
                value: String::new(),
                threshold: String::new(),
            }
        }
        DRILL_SKIPPED => {
            let who = slug.map_or_else(|| "Panel".to_string(), str::to_string);
            Words {
                title: format!(
                    "{who} backup: no restore drill for {:.0} tries, not enough room on the server",
                    a.value
                ),
                text: "Each drill was skipped: the server had less free disk than twice the \
                       backup, or under 256 MiB of free memory. Free some room, or turn drills \
                       off for this job."
                    .into(),
                resolved_title: format!("{who} backup: a restore drill ran again"),
                resolved_text: "The server had room for it.".into(),
                href: slug.map_or_else(
                    || "/settings".to_string(),
                    |s| format!("/apps/{s}/settings"),
                ),
                action: "Backup settings",
                value: format!("{:.0} skipped", a.value),
                threshold: format!("{:.0} in a row", a.threshold),
            }
        }
        _ => return None,
    };
    Some(w)
}
