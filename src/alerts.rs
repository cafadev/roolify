//! Threshold alerts over the last 5 minutes of metrics. Open alerts live in
//! the `alerts` table, so a restart neither repeats nor loses one.

use std::collections::BTreeSet;

use loco_rs::Result;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};
use serde::Serialize;

use crate::models::_entities::{alert_rules, alerts, apps, metrics};

pub const WINDOW_SECS: i64 = 300;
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
        _ => "Disk",
    }
}

fn at(unix: i64) -> sea_orm::prelude::DateTimeWithTimeZone {
    chrono::DateTime::from_timestamp(unix, 0)
        .unwrap_or_default()
        .into()
}

/// Open an alert for each series that breached a rule and has none open;
/// resolve each open alert whose latest sample is under its threshold, whose
/// series stopped reporting, or whose rule was turned off.
///
/// # Errors
/// Database failure.
pub async fn evaluate(db: &DatabaseConnection, now: i64) -> Result<Vec<Transition>> {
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
    let mut series: BTreeSet<Option<i64>> = recent.iter().map(|r| r.app_id).collect();
    series.extend(open.iter().map(|a| a.app_id));
    let mut out = Vec::new();
    for app_id in series {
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
                Some(a) if !rule.enabled || last.is_none_or(|v| v < a.threshold) => {
                    let mut row: alerts::ActiveModel = a.clone().into();
                    row.resolved_at = Set(Some(at(now)));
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
    Ok(out)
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
    Ok(rows
        .into_iter()
        .map(|a| {
            let slug = a.app_id.and_then(|id| slugs.get(&id).cloned());
            Open {
                app_id: a.app_id,
                who: slug.clone().unwrap_or_else(|| "Server".into()),
                slug,
                label: label(&a.metric),
                value: format!("{:.0} %", a.value),
                threshold: format!("{:.0} %", a.threshold),
                since: a.created_at.format("%Y-%m-%d %H:%M").to_string(),
            }
        })
        .collect())
}

/// What the channels hear about a transition.
///
/// # Errors
/// Database failure.
pub async fn message(
    db: &DatabaseConnection,
    settings: &crate::settings::Settings,
    t: &Transition,
) -> Result<crate::notify::Message> {
    let slug = match t.app_id {
        Some(id) => apps::Entity::find_by_id(id).one(db).await?.map(|a| a.slug),
        None => None,
    };
    let who = slug.clone().unwrap_or_else(|| "Server".into());
    let what = label(&t.metric);
    let (event, title, text) = if t.opened {
        (
            crate::notify::Event::AlertOpened,
            format!("{who}: {what} at {:.0} %", t.value),
            format!("Over {:.0} % for 5 minutes.", t.threshold),
        )
    } else {
        (
            crate::notify::Event::AlertResolved,
            format!("{who}: {what} back to {:.0} %", t.value),
            format!("Under {:.0} % again.", t.threshold),
        )
    };
    let page = slug.map_or_else(|| "/projects".to_string(), |s| format!("/apps/{s}"));
    Ok(crate::notify::Message {
        event,
        title,
        text,
        url: crate::notify::panel_url(settings).map(|u| format!("{u}{page}")),
    })
}
