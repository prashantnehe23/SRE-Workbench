//! A draft error budget policy for an agreed SLO (S9.4). Written by code from the SLO's own numbers
//! (the target, its budget in minutes and in events, the three burn-rate alerts: all from
//! `sre_core::budget`) and the names of the people who agreed it. It is a starting point for people
//! to edit and approve, not a decision: nobody has agreed these words until they approve them (R4).

use sre_core::Target;
use sre_core::budget::{
    BURN_ALERTS, BurnAlert, Severity, WINDOW_DAYS, budget_minutes, error_budget,
};

use crate::slo::SloRecord;

/// A number with at most two decimals and no trailing zeros: `216`, `0.5`, `99.5`.
fn num(x: f64) -> String {
    let s = format!("{x:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// `5 minutes`, `1 hour`, `6 hours`, `3 days`.
fn span(minutes: u32) -> String {
    let (n, unit) = if minutes.is_multiple_of(1_440) {
        (minutes / 1_440, "day")
    } else if minutes.is_multiple_of(60) {
        (minutes / 60, "hour")
    } else {
        (minutes, "minute")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

fn role_label(role: &str) -> &'static str {
    match role {
        "sre" => "SRE",
        "development" => "Development",
        "business" => "Business",
        _ => "Approver",
    }
}

fn alert_line(a: &BurnAlert) -> String {
    let what = match a.severity {
        Severity::Page => "Page the on-call engineer",
        Severity::Ticket => "Open a ticket for the owning team",
    };
    format!(
        "- {what} when the budget is being spent {} times faster than allowed over {}, confirmed over the last {}.",
        num(a.burn_rate),
        span(a.long_window_minutes),
        span(a.short_window_minutes)
    )
}

/// The draft policy for `record`: four sections (spent, unspent, escalation, review).
pub fn draft(record: &SloRecord) -> String {
    let name = record.slo["name"].as_str().unwrap_or("this SLO");
    let target = record.slo["target"]
        .as_f64()
        .and_then(|t| Target::new(t).ok());
    let intro = match target {
        Some(t) => format!(
            "The target is {}% over a {WINDOW_DAYS}-day rolling window. The error budget is {}% of valid events, which is {} minutes of full outage in {WINDOW_DAYS} days.",
            num(t.get() * 100.0),
            num(error_budget(t) * 100.0),
            num(budget_minutes(t)),
        ),
        None => format!("The target is over a {WINDOW_DAYS}-day rolling window."),
    };
    let people: Vec<String> = record
        .approvals
        .iter()
        .map(|a| format!("{} ({})", a.name, role_label(&a.role)))
        .collect();
    let people = if people.is_empty() {
        "the people who agreed this SLO".to_owned()
    } else {
        people.join(", ")
    };
    let alerts: Vec<String> = BURN_ALERTS.iter().map(alert_line).collect();
    let sections = [
        format!("Error budget policy for {name}"),
        intro,
        "When the budget is spent\n- Development: stop releasing new features that touch this service. Only reliability fixes and security patches go out until the budget has recovered.\n- Operations: review each incident that spent the budget, fix the alerts and runbooks that failed, and report what changed to the people named under Escalation.".to_owned(),
        format!("When the budget goes unspent\n- If less than half of the budget was used in each of three {WINDOW_DAYS}-day windows in a row, the people who agreed this SLO choose between two options: raise the target, so users get a more reliable service; or spend the spare budget on change velocity, by shipping more often and running riskier experiments."),
        format!("Escalation\n{}\n- If the budget is spent, tell {people}.", alerts.join("\n")),
        format!("Review\n- Review this policy and the target every quarter, and after any incident that spends more than half of the budget. Reviewers: {people}. A changed policy is approved again by named people before it counts."),
    ];
    sections.join("\n\n")
}
