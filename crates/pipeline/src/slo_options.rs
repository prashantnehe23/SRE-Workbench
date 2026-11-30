//! The explanation of the candidate SLO targets (S9.2, R3).
//!
//! `core` has already worked out the targets, budgets and what the baseline would have meant
//! ([`sre_core::slo_options`]). This module turns them into text. Every NUMBER in that text is
//! written by code, from those figures. A model, if there is one, may add a sentence or two to
//! each option; what it adds is redacted (R12), cut to length, matched only to options that were
//! offered, and dropped if it quotes a number the input did not contain. If the model is missing,
//! fails or answers badly, the code-written text is the answer.

use std::collections::BTreeSet;

use graph::GraphStore;
use llm::provider::{ChatRequest, Provider};
use llm::structured::{ValidityTally, run_structured};
use sre_core::budget::{Counts, WINDOW_DAYS};
use sre_core::redact::Redactor;
use sre_core::slo_options::SloOption;
use sre_core::{Id, Stage};

use crate::context::{ContextRequest, build as build_context};
use crate::skills::skill_for;

/// The longest a model's sentence may be, in characters.
const MAX_NOTE_CHARS: usize = 600;

/// What the options were worked out from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaselineFacts {
    /// The synthetic baseline's good and valid counts.
    pub baseline: Counts,
    /// How many valid events imported telemetry holds for the same SLI, if any.
    pub observed_valid: Option<u64>,
}

/// Whom to ask, and with what.
pub struct ExplainRun<'a> {
    pub graph: &'a dyn GraphStore,
    pub journey: &'a Id,
    pub provider: &'a dyn Provider,
    pub model: &'a str,
    pub redactor: &'a Redactor,
    pub tally: &'a ValidityTally,
    pub budget_tokens: usize,
}

/// The explanation, and how many of the model's notes were used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explained {
    pub text: String,
    pub notes_used: usize,
}

/// A number as text: at most two decimals, no trailing zeros. `99.5`, `43.2`, `2160`.
fn num(x: f64) -> String {
    let s = format!("{x:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn percent(ratio: f64) -> String {
    num(ratio * 100.0)
}

/// `cautious (95%)`: how an option is named to people and to the model.
fn label(o: &SloOption) -> String {
    format!("{} ({}%)", o.name.as_str(), percent(o.target.get()))
}

fn line(o: &SloOption, valid: u64) -> String {
    let outcome = if o.baseline_met {
        "The baseline would meet it"
    } else {
        "The baseline would miss it"
    };
    format!(
        "{}: the budget is {} bad events in {valid} ({} minutes of full outage in {WINDOW_DAYS} days). {outcome} and would use {}% of the budget.",
        label(o),
        o.budget_events,
        num(o.budget_minutes),
        percent(o.consumed),
    )
}

fn opening(f: &BaselineFacts) -> String {
    let b = f.baseline;
    let ratio = sre_core::sli_ratio(b.good, b.valid).map_or_else(|| "no".to_owned(), percent);
    match f.observed_valid {
        Some(n) if n > 0 => format!(
            "These targets come from a synthetic baseline of {} simulated requests ({ratio}% good). Imported telemetry of {n} valid events also exists and is shown separately: compare the two before committing.",
            b.valid
        ),
        _ => format!(
            "These targets come from a synthetic baseline of {} simulated requests ({ratio}% good). A synthetic baseline is not production: observe production for a period before committing to any of them.",
            b.valid
        ),
    }
}

/// What the model is shown: the figures `core` computed, as plain lines.
fn prompt_body(options: &[SloOption; 3], f: &BaselineFacts) -> String {
    let mut body = format!("{}\noptions:\n", opening(f));
    for o in options {
        body.push_str(&format!("- {}\n", line(o, f.baseline.valid)));
    }
    body
}

/// Every number in `text`, normalised (`1,000` and `1000` agree; `99.50` is `99.5`).
fn numbers(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_numeric() {
            let mut j = i;
            let mut token = String::new();
            while j < chars.len() {
                let c = chars[j];
                let continues = c.is_numeric()
                    || ((c == '.' || c == ',') && chars.get(j + 1).is_some_and(|n| n.is_numeric()));
                if !continues {
                    break;
                }
                if c != ',' {
                    token.push(c);
                }
                j += 1;
            }
            if token.contains('.') {
                token = token.trim_end_matches('0').trim_end_matches('.').to_owned();
            }
            out.insert(token);
            i = j.max(i + 1); // always move on, so a character that is not a digit cannot stall the scan
        } else {
            i += 1;
        }
    }
    out
}

/// Ask the model for notes on the options it was shown. `None` on any failure.
fn ask(run: &ExplainRun<'_>, body: &str) -> Option<Vec<(String, String)>> {
    let skill = skill_for(Stage::Slo).ok().flatten()?;
    let schema = skill.output_schema();
    let preamble = "You are an SRE assistant. The candidate SLO targets below are already worked out. \
         Explain what each means over 30 days and what it trades off, in plain words. Do not produce, \
         change or round any number, and do not recommend one as if it were decided. Use the option \
         labels exactly as given.";
    let inputs = [("slo_options", body)];
    let ctx = build_context(&ContextRequest {
        graph: run.graph,
        journey: run.journey,
        stage: Stage::Slo,
        preamble,
        inputs: &inputs,
        budget_tokens: run.budget_tokens,
        redactor: run.redactor,
    })
    .ok()?;
    let answer = run_structured(
        run.provider,
        run.redactor,
        Stage::Slo,
        ChatRequest::new(run.model, ctx.system, ctx.user),
        &schema,
        run.tally,
    )
    .ok()?;
    let allowed: BTreeSet<String> = numbers(body)
        .into_iter()
        .chain([WINDOW_DAYS.to_string(), "1".into(), "2".into(), "3".into()])
        .collect();
    let mut notes = Vec::new();
    for n in answer.value["option_notes"].as_array()? {
        let (Some(l), Some(m), Some(t)) = (
            n["option_label"].as_str(),
            n["meaning"].as_str(),
            n["trade_off"].as_str(),
        ) else {
            continue;
        };
        // Redact first, so a secret's digits are not mistaken for a number the model brought.
        let words: String = run
            .redactor
            .redact(&format!("{} {}", m.trim(), t.trim()))
            .chars()
            .take(MAX_NOTE_CHARS)
            .collect();
        // R3: a note may only quote numbers it was given.
        if !numbers(&words).is_subset(&allowed) {
            continue;
        }
        let safe = words;
        notes.push((l.trim().to_lowercase(), safe));
    }
    Some(notes)
}

/// The explanation: code-written figures, then any words from the model that passed the checks.
/// With no `run`, or if the model fails, only the code-written text.
pub fn explain(
    run: Option<&ExplainRun<'_>>,
    options: &[SloOption; 3],
    f: &BaselineFacts,
) -> Explained {
    let body = prompt_body(options, f);
    let notes = run.and_then(|r| ask(r, &body)).unwrap_or_default();
    let mut used = 0;
    let mut paragraphs = vec![opening(f)];
    for o in options {
        let mut p = line(o, f.baseline.valid);
        if let Some((_, words)) = notes.iter().find(|(l, _)| *l == label(o).to_lowercase()) {
            p.push(' ');
            p.push_str(words);
            used += 1;
        }
        paragraphs.push(p);
    }
    Explained {
        text: paragraphs.join("\n\n"),
        notes_used: used,
    }
}
