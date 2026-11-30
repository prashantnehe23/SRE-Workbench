// S13.10: one visual language for trust (R2). A fact's trust state, the sources its evidence comes
// from, and the values the workbench computes are each drawn by one component here, used on every
// screen that shows a fact, so a model's suggestion never looks like a finding.
import type { ReactNode } from "react";
import type { components } from "../api/schema";

export type TrustStatus = components["schemas"]["Status"];
export type EvidenceSource = components["schemas"]["Source"];

/** What each state means, in words. `proposed` is what a model or parser offered and nothing has
 *  checked yet; it is shown, never hidden, and never styled like a finding. */
export const TRUST_TEXT: Record<TrustStatus, { label: string; meaning: string }> = {
  proposed: { label: "Proposed", meaning: "not yet checked" },
  verified: { label: "Verified", meaning: "its evidence was checked" },
  approved: { label: "Approved", meaning: "agreed by a named person" },
  rejected: { label: "Rejected", meaning: "turned down; not used" },
};

const STEPS: TrustStatus[] = ["proposed", "verified", "approved"];

/** The trust state of one fact: the three steps a fact moves through, with its own step lit, or
 *  "Rejected" on its own. The label is always in the text, not only in colour. */
export function TrustState({ status }: { status: TrustStatus }) {
  const { label, meaning } = TRUST_TEXT[status];
  return (
    <span
      className="trust"
      data-trust={status}
      role="status"
      aria-label={`Trust: ${label}, ${meaning}`}
      title={`${label}: ${meaning}`}
    >
      {status === "rejected" ? (
        <span className="trust-step on">{label}</span>
      ) : (
        STEPS.map((s) => (
          <span key={s} className={s === status ? "trust-step on" : "trust-step"} aria-hidden={s !== status}>
            {TRUST_TEXT[s].label}
          </span>
        ))
      )}
    </span>
  );
}

/** Where a fact's evidence comes from, in words. */
export const SOURCE_TEXT: Record<EvidenceSource, string> = {
  trace: "trace",
  code: "code",
  manifest: "manifest",
  doc: "document",
  llm: "model",
  human: "person",
};

/** One chip per source of evidence. A chip may hold the reference itself (a link to the cited lines,
 *  a span name) as its child. */
export function EvidenceChip({ source, children }: { source: EvidenceSource; children?: ReactNode }) {
  return (
    <span className="ev" data-source={source}>
      <span className="ev-source">{SOURCE_TEXT[source]}</span>
      {children !== undefined && <span className="ev-ref">{children}</span>}
    </span>
  );
}

/** The sources of a fact's evidence, de-duplicated, in a fixed order. */
export function EvidenceChips({ sources }: { sources: EvidenceSource[] }) {
  const order: EvidenceSource[] = ["trace", "code", "manifest", "doc", "human", "llm"];
  const shown = order.filter((s) => sources.includes(s));
  return (
    <span className="ev-list" aria-label={`Evidence from ${shown.map((s) => SOURCE_TEXT[s]).join(", ")}`}>
      {shown.map((s) => (
        <EvidenceChip key={s} source={s} />
      ))}
    </span>
  );
}

/** The frame around one fact: `proposed` facts get the distinct outline of a suggestion. Spread it
 *  onto the element that holds the fact (a list item, a card, a table row). */
export function factFrame(
  status: TrustStatus,
  id?: string,
): { className: string; "data-trust": TrustStatus; "data-fact-id"?: string } {
  return id === undefined
    ? { className: "fact", "data-trust": status }
    : { className: "fact", "data-trust": status, "data-fact-id": id };
}

/** A value the workbench worked out from stored facts (a criticality score, SLO figures). It is
 *  labelled as computed and never carries a model's styling. */
export function Computed({
  children,
  label = "computed",
  tag = true,
}: {
  children: ReactNode;
  label?: string;
  /** False inside a table or list that a `ComputedNote` already labels. */
  tag?: boolean;
}) {
  return (
    <span className="computed" data-computed="" title="Worked out by the workbench from stored facts, not by a model">
      {children}
      {tag && <span className="computed-tag">{label}</span>}
    </span>
  );
}

/** One label for a table or list of computed values. */
export function ComputedNote({ children }: { children: ReactNode }) {
  return (
    <p className="computed-note">
      <span className="computed-tag">computed</span> {children}
    </p>
  );
}

/** The envelope fields every fact carries, as one row: evidence source, confidence, trust state. */
export interface FactEnvelopeLike {
  source: EvidenceSource;
  status: TrustStatus;
  confidence?: number;
}

/** A fact's provenance (R1) in the shared language: where its evidence comes from, how confident the
 *  source was, and its trust state. */
export function FactBadges({ envelope, extraSources = [] }: { envelope: FactEnvelopeLike; extraSources?: EvidenceSource[] }) {
  return (
    <>
      <EvidenceChips sources={[envelope.source, ...extraSources]} />
      {envelope.confidence !== undefined && (
        <span className="tag">confidence {Math.round(envelope.confidence * 100)}%</span>
      )}
      <TrustState status={envelope.status} />
    </>
  );
}
