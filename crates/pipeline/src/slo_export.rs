//! Portable SLO definitions (S9.5, R15): OpenSLO YAML and Prometheus alerting rules, written from an
//! agreed SLO, its SLI and the three standard burn-rate alerts in `sre_core::budget` (R13: the
//! thresholds are computed there, not here).
//!
//! The queries assume the OpenTelemetry collector's `spanmetrics` connector, which turns spans into
//! `traces_span_metrics_calls_total` and `traces_span_metrics_duration_milliseconds_bucket` with the
//! labels `service_name`, `span_name` and `status_code`. An SLI that cannot be written that way is
//! refused with a reason, never exported as something close.
//!
//! An SLO backed by simulation carries an annotation saying so (R8).

use std::fmt;

use serde_json::{Map, Value, json};
use sre_core::budget::{BURN_ALERTS, BurnAlert, Severity, WINDOW_DAYS};
use sre_core::{Comparison, Condition, ConditionValue, EventSource, Scalar, Sli, Slo};

use crate::slo::{Origin, SloRecord};

const CALLS: &str = "traces_span_metrics_calls_total";
const BUCKET: &str = "traces_span_metrics_duration_milliseconds_bucket";

/// The annotation key every export carries when simulation backs the SLO (R8).
pub const ORIGIN_ANNOTATION: &str = "workbench.sre/origin";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    OpenSlo,
    Prometheus,
}

#[derive(Debug)]
pub enum ExportError {
    /// The SLI or SLO cannot be written in this format; says why.
    NotExportable(String),
    Render(String),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotExportable(m) => write!(f, "this SLO cannot be exported: {m}"),
            Self::Render(m) => write!(f, "the export could not be written: {m}"),
        }
    }
}

impl std::error::Error for ExportError {}

fn not_exportable<T>(why: impl Into<String>) -> Result<T, ExportError> {
    Err(ExportError::NotExportable(why.into()))
}

/// The export of `record` in `format`.
pub fn export(record: &SloRecord, sli: &Sli, format: Format) -> Result<String, ExportError> {
    let slo: Slo = serde_json::from_value(record.slo.clone())
        .map_err(|e| ExportError::Render(format!("the SLO fact is unreadable: {e}")))?;
    let queries = Queries::of(sli)?;
    match format {
        Format::OpenSlo => openslo(record, &slo, sli, &queries),
        Format::Prometheus => prometheus(record, &slo, sli, &queries),
    }
}

/// Annotations that say what backs the numbers. Empty for an SLO that only observed data backs.
fn origin_annotations(origin: Origin) -> Map<String, Value> {
    let mut m = Map::new();
    let text = match origin {
        Origin::Synthetic => Some(
            "synthetic: the target was chosen from simulated data only. Observe production before relying on it.",
        ),
        Origin::Mixed => {
            Some("mixed: the target was chosen with simulated data as well as observed data.")
        }
        Origin::Observed => None,
    };
    if let Some(t) = text {
        m.insert(ORIGIN_ANNOTATION.to_owned(), json!(t));
    }
    m
}

// ---- queries ------------------------------------------------------------------------------------

/// PromQL for the good and valid event rates, each with a `{window}` hole.
struct Queries {
    good: String,
    valid: String,
}

impl Queries {
    fn of(sli: &Sli) -> Result<Self, ExportError> {
        if sli.valid.source != EventSource::Span {
            return not_exportable(
                "only SLIs measured from spans can be written as spanmetrics queries",
            );
        }
        let mut valid_matchers = vec![
            format!("service_name=\"{}\"", escape(&sli.valid.service)),
            format!("span_name=\"{}\"", escape(&sli.valid.name)),
        ];
        for c in &sli.valid.filters {
            valid_matchers.push(matcher(c)?);
        }
        let mut good_matchers = valid_matchers.clone();
        let mut le: Option<String> = None;
        for c in &sli.good.conditions {
            if matches!(c.field.as_str(), "duration_ms" | "duration" | "latency_ms") {
                let Some(bound) = duration_bound(c) else {
                    return not_exportable(
                        "a latency condition must be `at most` a number of milliseconds",
                    );
                };
                if le.replace(bound).is_some() {
                    return not_exportable("more than one latency bound");
                }
            } else {
                good_matchers.push(matcher(c)?);
            }
        }
        let valid = format!(
            "sum(rate({CALLS}{{{}}}[{{window}}]))",
            valid_matchers.join(",")
        );
        let good = match le {
            Some(bound) => {
                good_matchers.push(format!("le=\"{bound}\""));
                format!(
                    "sum(rate({BUCKET}{{{}}}[{{window}}]))",
                    good_matchers.join(",")
                )
            }
            None => format!(
                "sum(rate({CALLS}{{{}}}[{{window}}]))",
                good_matchers.join(",")
            ),
        };
        Ok(Self { good, valid })
    }

    fn good_over(&self, window: &str) -> String {
        self.good.replace("{window}", window)
    }
    fn valid_over(&self, window: &str) -> String {
        self.valid.replace("{window}", window)
    }
    /// The share of valid events that were bad over `window`.
    fn error_ratio(&self, window: &str) -> String {
        format!(
            "1 - ({}) / ({})",
            self.good_over(window),
            self.valid_over(window)
        )
    }
}

/// A PromQL string with the characters that would end it escaped.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn duration_bound(c: &Condition) -> Option<String> {
    match (c.op, &c.value) {
        (Comparison::Lte, ConditionValue::One(Scalar::Number(n))) if n.is_finite() && *n > 0.0 => {
            Some(number(*n))
        }
        _ => None,
    }
}

fn number(n: f64) -> String {
    let s = format!("{n}");
    s.strip_suffix(".0").map_or(s.clone(), str::to_owned)
}

/// A label matcher for a condition on a span's status or attribute.
fn matcher(c: &Condition) -> Result<String, ExportError> {
    let ConditionValue::One(Scalar::Text(v)) = &c.value else {
        return not_exportable(format!(
            "the condition on `{}` is not a single text value",
            c.field
        ));
    };
    let op = match c.op {
        Comparison::Eq => "=",
        Comparison::Neq => "!=",
        _ => {
            return not_exportable(format!(
                "the condition on `{}` is not an equals or not-equals test",
                c.field
            ));
        }
    };
    let (label, value) = if c.field == "status_code" {
        let v = match v.to_ascii_uppercase().as_str() {
            "ERROR" | "STATUS_CODE_ERROR" => "STATUS_CODE_ERROR",
            "OK" | "STATUS_CODE_OK" => "STATUS_CODE_OK",
            "UNSET" | "STATUS_CODE_UNSET" => "STATUS_CODE_UNSET",
            _ => return not_exportable(format!("unknown status code `{v}`")),
        };
        ("status_code".to_owned(), v.to_owned())
    } else {
        let label: String = c
            .field
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
            .collect();
        if label.is_empty() || label.starts_with(|ch: char| ch.is_ascii_digit()) {
            return not_exportable(format!("`{}` cannot be a label name", c.field));
        }
        (label, v.clone())
    };
    Ok(format!("{label}{op}\"{}\"", escape(&value)))
}

// ---- time ---------------------------------------------------------------------------------------

/// `5m`, `1h`, `3d`: a window in Prometheus and OpenSLO duration syntax.
pub fn window_text(minutes: u32) -> String {
    if minutes.is_multiple_of(1_440) {
        format!("{}d", minutes / 1_440)
    } else if minutes.is_multiple_of(60) {
        format!("{}h", minutes / 60)
    } else {
        format!("{minutes}m")
    }
}

fn slug(id: &str) -> String {
    let s: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    s.trim_matches('_').to_owned()
}

fn severity(a: &BurnAlert) -> &'static str {
    match a.severity {
        Severity::Page => "page",
        Severity::Ticket => "ticket",
    }
}

/// Round away float noise (14.4 * 0.005 is 0.07200000000000001).
fn tidy(x: f64) -> f64 {
    (x * 1e12).round() / 1e12
}

fn to_yaml(v: &Value) -> Result<String, ExportError> {
    serde_yaml_ng::to_string(v).map_err(|e| ExportError::Render(e.to_string()))
}

// ---- OpenSLO ------------------------------------------------------------------------------------

fn openslo(record: &SloRecord, slo: &Slo, sli: &Sli, q: &Queries) -> Result<String, ExportError> {
    let name = slug(slo.id.as_str());
    let annotations = origin_annotations(record.origin);
    let mut metadata = json!({"name": name, "displayName": slo.name});
    if !annotations.is_empty() {
        metadata["annotations"] = Value::Object(annotations.clone());
    }
    let source =
        |query: String| json!({"metricSource": {"type": "Prometheus", "spec": {"query": query}}});
    let window = "30d";
    let slo_doc = json!({
        "apiVersion": "openslo/v1",
        "kind": "SLO",
        "metadata": metadata,
        "spec": {
            "description": sli.good.description,
            "service": sli.valid.service,
            "indicator": {
                "metadata": {"name": format!("{name}_sli"), "displayName": sli.name},
                "spec": {"ratioMetric": {
                    "counted": true,
                    "good": source(q.good_over(window)),
                    "total": source(q.valid_over(window)),
                }}
            },
            "timeWindow": [{"duration": format!("{WINDOW_DAYS}d"), "isRolling": true}],
            "budgetingMethod": "Occurrences",
            "objectives": [{"displayName": slo.name, "target": tidy(slo.target.get())}],
            "alertPolicies": [format!("{name}_burn_rate")],
        }
    });
    let mut conditions = Vec::new();
    for a in &BURN_ALERTS {
        conditions.push(json!({
            "kind": "AlertCondition",
            "metadata": {"name": format!("{name}_burn_{}", window_text(a.long_window_minutes))},
            "spec": {
                "description": format!(
                    "Burning the error budget {} times faster than allowed over {}, confirmed over {}.",
                    a.burn_rate, window_text(a.long_window_minutes), window_text(a.short_window_minutes)
                ),
                "severity": severity(a),
                "condition": {
                    "kind": "burnrate",
                    "op": "gte",
                    "threshold": a.burn_rate,
                    "lookbackWindow": window_text(a.long_window_minutes),
                    "alertAfter": "0m",
                },
            },
        }));
    }
    let policy = json!({
        "apiVersion": "openslo/v1",
        "kind": "AlertPolicy",
        "metadata": {"name": format!("{name}_burn_rate"), "displayName": format!("{} burn rate", slo.name)},
        "spec": {
            "description": "Multi-window burn-rate alerts: each fires only when its long and its short window agree.",
            "alertWhenNoData": false,
            "alertWhenResolved": false,
            "alertWhenBreaching": true,
            "conditions": conditions,
            "notificationTargets": [],
        }
    });
    Ok(format!("{}---\n{}", to_yaml(&slo_doc)?, to_yaml(&policy)?))
}

// ---- Prometheus ---------------------------------------------------------------------------------

fn prometheus(
    record: &SloRecord,
    slo: &Slo,
    sli: &Sli,
    q: &Queries,
) -> Result<String, ExportError> {
    let name = slug(slo.id.as_str());
    let origin = origin_annotations(record.origin);
    let label_slo = slo.id.as_str();
    let mut windows: Vec<u32> = BURN_ALERTS
        .iter()
        .flat_map(|a| [a.long_window_minutes, a.short_window_minutes])
        .collect();
    windows.sort_unstable();
    windows.dedup();
    let record_name = |w: u32| format!("slo:sli_error:ratio_rate{}", window_text(w));
    let mut rules: Vec<Value> = windows
        .iter()
        .map(|&w| {
            json!({
                "record": record_name(w),
                "expr": q.error_ratio(&window_text(w)),
                "labels": {"slo": label_slo, "sli": sli.id.as_str()},
            })
        })
        .collect();
    for a in &BURN_ALERTS {
        let threshold = tidy(a.error_ratio_threshold(slo.target));
        let sel = |w: u32| format!("{}{{slo=\"{}\"}}", record_name(w), escape(label_slo));
        let mut annotations = Map::new();
        annotations.insert(
            "summary".into(),
            json!(format!(
                "{}: error budget burning {} times faster than allowed",
                slo.name, a.burn_rate
            )),
        );
        annotations.insert(
            "description".into(),
            json!(format!(
                "More than {} of valid events were bad over the last {} and the last {}. At this rate {}% of the {}-day error budget goes in {}.",
                format_args!("{}%", tidy(threshold * 100.0)),
                window_text(a.long_window_minutes),
                window_text(a.short_window_minutes),
                tidy(a.budget_share() * 100.0),
                WINDOW_DAYS,
                window_text(a.long_window_minutes),
            )),
        );
        for (k, v) in &origin {
            annotations.insert(k.clone(), v.clone());
        }
        rules.push(json!({
            "alert": format!("{name}_burn_{}", window_text(a.long_window_minutes)),
            "expr": format!(
                "{} > {threshold} and {} > {threshold}",
                sel(a.long_window_minutes),
                sel(a.short_window_minutes)
            ),
            "labels": {"severity": severity(a), "slo": label_slo},
            "annotations": Value::Object(annotations),
        }));
    }
    let doc = json!({"groups": [{"name": format!("slo_{name}"), "rules": rules}]});
    to_yaml(&doc)
}
