// What the component detail drawer says about a fact. Plain functions over the generated API types;
// there is no SLO arithmetic here (R13), only wording.
import type { components } from "../api/schema";
import type { RuleKind } from "../api/types";

type Envelope = components["schemas"]["FactEnvelope"];

export const SOURCE_LABELS: Record<Envelope["source"], string> = {
  trace: "traces",
  code: "code",
  manifest: "manifest",
  doc: "documents",
  llm: "model",
  human: "a person",
};

/** How far a fact can be trusted, in words. A rule that only a model proposed and no check has
 *  confirmed says so; it is shown, never hidden. */
export function statusLabel(status: Envelope["status"]): string {
  switch (status) {
    case "verified":
      return "cited code checked";
    case "approved":
      return "approved";
    case "proposed":
      return "unverified";
    case "rejected":
      return "rejected";
  }
}

export function percent(confidence: number): string {
  return `${Math.round(confidence * 100)}%`;
}

export function timeoutText(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return "no timeout found";
  return ms >= 1000 && ms % 1000 === 0 ? `${ms / 1000} s` : `${ms} ms`;
}

export function retriesText(n: number | null | undefined): string {
  if (n === null || n === undefined) return "no retries found";
  return n === 0 ? "no retries" : n === 1 ? "1 retry" : `${n} retries`;
}

/** A `Record` over the generated `RuleKind`: a kind added to the contract fails to compile here. */
export const RULE_KIND_LABELS: Record<RuleKind, string> = {
  timeout: "Timeout",
  retry: "Retry",
  fallback: "Fallback",
  business: "Business rule",
  error_handling: "Error handling",
};
export const RULE_KINDS = Object.keys(RULE_KIND_LABELS) as RuleKind[];
