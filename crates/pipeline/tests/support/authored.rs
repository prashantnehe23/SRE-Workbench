//! The authored model answers for the golden fixture, shared by `fmea_fixture.rs` (S6.2, S7.2) and the
//! server's end-to-end test (S12.1).
//!
//! READ THIS BEFORE TRUSTING A RESULT BUILT ON THEM. These answers are written by hand, after reading
//! the demo's code and its answer key, and recorded into `fixtures/llm/` by
//! `REGENERATE_LLM_FIXTURES=1`. They show the machinery, not how well a real model would do.
#![allow(dead_code)]

use llm::config::ProviderId;
use llm::provider::{ChatRequest, ChatResponse, Provider, ProviderError, Usage};
use serde_json::{Value, json};
use sre_core::redact::Redactor;

/// The FMEA model.
pub struct AuthoredModel;

impl Provider for AuthoredModel {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let user = request.user.as_str();
        let line = |prefix: &str| {
            user.lines()
                .find_map(|l| l.strip_prefix(prefix))
                .unwrap_or("")
                .trim()
                .to_owned()
        };
        let cid = line("component: ");
        let behaviour: String = user
            .split("extracted behaviour:\n")
            .nth(1)
            .and_then(|r| r.split("seen in traces").next())
            .unwrap_or("")
            .to_owned();
        let evidence: Vec<String> = user
            .split("evidence ids you may cite:\n")
            .nth(1)
            .unwrap_or("")
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .take(3)
            .map(str::to_owned)
            .collect();
        let swallowed = behaviour.contains("is ignored")
            || behaviour.contains("only logged")
            || behaviour.contains("carries on");
        let no_timeout = user.contains("timeout_ms=none found");
        // What an analyst who has read the code treats as the costliest failures: taking the
        // customer's money, and what is done after it has been taken.
        let money = cid.contains("payment") || cid.contains("ship-order");
        let mut out: Vec<Value> = vec![];
        let mut add = |cat: &str,
                       name: &str,
                       cause: &str,
                       effect: &str,
                       s: u8,
                       o: u8,
                       d: u8,
                       why: &str| {
            out.push(json!({
                "component": cid, "catalogue_id": cat, "name": name, "cause": cause, "effect": effect,
                "tenet": "availability", "severity": s, "occurrence": o, "detection": d,
                "rationale": why, "evidence": evidence
            }));
        };
        let s = if money { 10 } else { 8 };
        match line("kind: ").as_str() {
            "synchronous_call" => {
                let d_err = if swallowed { 8 } else { 3 };
                add(
                    "sync_call.error",
                    "The call returns an error",
                    "The service called fails the request.",
                    if swallowed {
                        "The failure is not shown to the shopper and nothing acts on it."
                    } else {
                        "The order fails and the shopper sees an error."
                    },
                    s,
                    5,
                    d_err,
                    if swallowed {
                        "The code swallows the error, so nobody is told."
                    } else {
                        "The error is returned up to the shopper."
                    },
                );
                add(
                    "sync_call.unavailable",
                    "The service cannot be reached",
                    "The callee is down or unreachable.",
                    "The call fails at once.",
                    s,
                    3,
                    d_err,
                    "Same handling as an error from the call.",
                );
                if no_timeout {
                    add(
                        "sync_call.timeout",
                        "A slow service is waited for without limit",
                        "The callee is slow and nothing limits the wait.",
                        "The shopper's request is held open for as long as the callee takes.",
                        s,
                        6,
                        5,
                        "No deadline on the call.",
                    );
                }
            }
            "queue" => {
                add(
                    "queue.lost",
                    "The placed order is not published",
                    "Publishing to the queue fails.",
                    "The order succeeds but accounting and fraud detection never see it.",
                    7,
                    4,
                    if swallowed { 8 } else { 4 },
                    "The failure is only logged.",
                );
            }
            _ => {
                add(
                    "compute.crash",
                    "The handler crashes",
                    "An unhandled error stops the handler.",
                    "Requests to it fail until it restarts.",
                    8,
                    3,
                    3,
                    "A crash is visible in the traces.",
                );
            }
        }
        let content = json!({ "failure_modes": out }).to_string();
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&content),
            usage: Usage {
                input_tokens: 1200,
                output_tokens: 300,
            },
        })
    }
}

/// Authored like the FMEA model above: one boundary pair at the checkout handler and component SLIs at
/// the payment call and the cart-clearing call, linking failure modes it finds in the prompt.
pub struct AuthoredSli;

impl AuthoredSli {
    fn links(user: &str, component: &str, modes: &[&str]) -> Vec<String> {
        user.lines()
            .filter_map(|l| l.strip_prefix("- "))
            .filter_map(|l| l.split(" | ").next())
            .filter(|id| {
                id.starts_with("failure_mode:")
                    && id.contains(component)
                    && modes.iter().any(|m| id.ends_with(m))
            })
            .map(str::to_owned)
            .collect()
    }
}

impl Provider for AuthoredSli {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }
    fn supports_json_schema(&self) -> bool {
        true
    }
    fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let user = request.user.as_str();
        let sli = |name: &str,
                   tenet: &str,
                   scope: &str,
                   at: &str,
                   service: &str,
                   span: &str,
                   ms: Option<u32>,
                   fms: Vec<String>| {
            json!({
                "name": name, "tenet": tenet, "scope": scope, "measured_at": at,
                "valid": {"description": format!("Every {span} span of {service}."), "source": "span", "service": service, "name": span, "filters": []},
                "good": {"description": if ms.is_some() { "Answered within the threshold." } else { "Did not end in an error." },
                         "conditions": match ms {
                             Some(v) => json!([{"field": "duration_ms", "op": "lte", "value": v}]),
                             None => json!([{"field": "status_code", "op": "neq", "value": "ERROR"}]),
                         }},
                "threshold": ms.map_or(Value::Null, |v| json!({"value": v, "unit": "ms"})),
                "failure_modes": fms, "instrumentation_needed": null,
                "rationale": "Chosen from the highest-priority failure modes on this path."
            })
        };
        let pay = Self::links(
            user,
            "checkout.call.payment.Charge",
            &["sync_call.error", "sync_call.unavailable"],
        );
        let pay_slow = Self::links(user, "checkout.call.payment.Charge", &["sync_call.timeout"]);
        let cart = Self::links(user, "checkout.call.cart.EmptyCart", &["sync_call.error"]);
        let all_pay: Vec<String> = pay.iter().chain(pay_slow.iter()).cloned().collect();
        let place = "component:checkout.handler.PlaceOrder";
        let charge = "component:checkout.call.payment.Charge";
        let mut slis = vec![
            sli(
                "Checkout availability",
                "availability",
                "boundary",
                place,
                "checkout",
                "oteldemo.CheckoutService/PlaceOrder",
                None,
                all_pay.clone(),
            ),
            sli(
                "Checkout latency",
                "latency",
                "boundary",
                place,
                "checkout",
                "oteldemo.CheckoutService/PlaceOrder",
                Some(2000),
                pay_slow.clone(),
            ),
            sli(
                "Payment call availability",
                "availability",
                "component",
                charge,
                "checkout",
                "oteldemo.PaymentService/Charge",
                None,
                pay,
            ),
            sli(
                "Payment call latency",
                "latency",
                "component",
                charge,
                "checkout",
                "oteldemo.PaymentService/Charge",
                Some(500),
                pay_slow,
            ),
        ];
        if !cart.is_empty() {
            slis.push(sli(
                "Cart clearing availability",
                "availability",
                "component",
                "component:checkout.call.cart.EmptyCart",
                "checkout",
                "oteldemo.CartService/EmptyCart",
                None,
                cart,
            ));
        }
        let content = json!({ "slis": slis }).to_string();
        Ok(ChatResponse {
            content: Redactor::standard().redact_text(&content),
            usage: Usage {
                input_tokens: 2500,
                output_tokens: 700,
            },
        })
    }
}
