// The topology screen's model: turns the API's `Topology` into what is drawn and what a click opens.
// Pure functions, no DOM, so they are tested without a browser. No SLO or budget arithmetic here
// (R13); this only reshapes facts the server has already decided.
import type { ElementDefinition } from "cytoscape";
import type { components } from "../api/schema";

type Schemas = components["schemas"];
export type Topology = Schemas["Topology"];
export type Conflict = Schemas["Conflict"];
type FactNode = Topology["nodes"][number];
type FactEdge = Topology["edges"][number];
type Envelope = Schemas["FactEnvelope"];

export type Selection = { type: "node" | "edge" | "evidence"; id: string } | null;

export interface CallsView {
  id: string;
  from: string;
  to: string;
  fromName: string;
  toName: string;
  protocol: string;
  mode: "sync" | "async";
  callCount: number | null;
  envelope: Envelope;
  /** Declared in a manifest and never seen in traces (S3.5): manifest fact with zero observed calls. */
  declaredOnly: boolean;
  conflicted: boolean;
}

export interface ServiceView {
  id: string;
  name: string;
  envelope: Envelope;
}

export interface TopologyModel {
  services: ServiceView[];
  calls: CallsView[];
  conflicts: Conflict[];
}

/** `CALLS|service:a|service:b` as the id of the edge a conflict's winning fact refers to. */
function conflictedEdgeIds(conflicts: Conflict[]): Set<string> {
  const ids = new Set<string>();
  for (const c of conflicts) {
    for (const ref of [c.winning_fact, c.losing_fact]) {
      if (ref.type === "edge") ids.add(ref.id);
    }
  }
  return ids;
}

function isService(n: FactNode): n is Extract<FactNode, { kind: "service" }> {
  return n.kind === "service";
}

function isCalls(e: FactEdge): e is Extract<FactEdge, { kind: "CALLS" }> {
  return e.kind === "CALLS";
}

export function toModel(t: Topology): TopologyModel {
  const services = t.nodes.filter(isService).map((n) => ({ id: n.id, name: n.name, envelope: n.body.envelope }));
  const names = new Map(services.map((s) => [s.id, s.name]));
  const conflicted = conflictedEdgeIds(t.conflicts);
  // Service-to-service calls only: a call that starts at a component belongs to that component.
  const calls = t.edges.filter(isCalls).filter((e) => !e.from.startsWith("component:")).map((e) => ({
    id: e.id,
    from: e.from,
    to: e.to,
    fromName: names.get(e.from) ?? e.from,
    toName: names.get(e.to) ?? e.to,
    protocol: e.body.protocol,
    mode: e.body.mode,
    callCount: e.body.call_count ?? null,
    envelope: e.body.envelope,
    declaredOnly: e.body.envelope.source === "manifest" && e.body.call_count === 0,
    conflicted: conflicted.has(e.id),
  }));
  return { services, calls, conflicts: t.conflicts };
}

/** The elements Cytoscape draws. Sync and async calls get different classes, so they differ in
 *  line style and label, not by colour alone; conflicted edges are labelled and thick, declared-only
 *  edges are dotted. */
export function toElements(m: TopologyModel): ElementDefinition[] {
  const nodes: ElementDefinition[] = m.services.map((s) => ({
    group: "nodes",
    data: { id: s.id, label: s.name },
    classes: `source-${s.envelope.source}`,
  }));
  const present = new Set(m.services.map((s) => s.id));
  const edges: ElementDefinition[] = m.calls
    // An edge needs both ends on the screen.
    .filter((c) => present.has(c.from) && present.has(c.to))
    .map((c) => {
      const classes: string[] = [c.mode];
      if (c.conflicted) classes.push("conflicted");
      if (c.declaredOnly) classes.push("declared-only");
      // Only what a person needs to spot on the drawing is written on the edge; a declared-only
      // edge is dotted (and tagged in the lists) rather than labelled, or its label crowds the graph.
      const marks = [c.mode === "async" ? "async" : "", c.conflicted ? "conflict" : ""].filter(Boolean).join(", ");
      return {
        group: "edges" as const,
        data: { id: c.id, source: c.from, target: c.to, label: marks },
        classes: classes.join(" "),
      };
    });
  return [...nodes, ...edges];
}

export interface Detail {
  kind: "service" | "call" | "evidence";
  title: string;
  /** Label/value pairs: the fact's envelope first (R1). */
  facts: { label: string; value: string }[];
  notices: string[];
  /** The evidence the fact cites, to open next. */
  evidence: { id: string; name: string } | null;
  conflicts: { id: string; reason: string; losing: { id: string; name: string } | null }[];
}

function envelopeFacts(e: Envelope): { label: string; value: string }[] {
  return [
    { label: "Source", value: e.source },
    { label: "Confidence", value: e.confidence.toFixed(2) },
    { label: "Status", value: e.status },
    { label: "Evidence", value: e.evidence_ref },
    ...(e.commit ? [{ label: "Commit", value: e.commit }] : []),
  ];
}

function locatorFacts(loc: Schemas["EvidenceLocator"]): { label: string; value: string }[] {
  switch (loc.type) {
    case "code":
      return [
        { label: "File", value: loc.file },
        { label: "Lines", value: `${loc.line_start}-${loc.line_end}` },
        ...(loc.symbol ? [{ label: "Symbol", value: loc.symbol }] : []),
      ];
    case "trace":
      return [
        { label: "Trace", value: loc.trace_id },
        { label: "Span", value: loc.span_id },
      ];
    case "manifest":
      return [
        { label: "File", value: loc.file },
        { label: "Key", value: loc.key },
      ];
    case "doc":
      return [{ label: "Reference", value: loc.reference }];
  }
}

/** What a click opens: the fact's own envelope (source, confidence, evidence, R1) and its context. */
export function describe(t: Topology, selection: Selection): Detail | null {
  if (!selection) return null;
  const evidenceNode = (id: string) => t.nodes.find((n) => n.kind === "evidence" && n.id === id);
  const evidenceRef = (id: string) => {
    const n = evidenceNode(id);
    return n ? { id, name: n.name } : null;
  };
  const m = toModel(t);

  if (selection.type === "node") {
    const s = m.services.find((x) => x.id === selection.id);
    if (!s) return null;
    return {
      kind: "service",
      title: s.name,
      facts: envelopeFacts(s.envelope),
      notices: [],
      evidence: evidenceRef(s.envelope.evidence_ref),
      conflicts: [],
    };
  }
  if (selection.type === "edge") {
    const c = m.calls.find((x) => x.id === selection.id);
    if (!c) return null;
    const notices: string[] = [];
    if (c.declaredOnly) notices.push("Declared, not observed: a manifest declares this call and no trace shows it.");
    if (c.mode === "async") notices.push("Asynchronous: the caller does not wait for the callee.");
    return {
      kind: "call",
      title: `${c.fromName} → ${c.toName}`,
      facts: [
        { label: "Mode", value: c.mode },
        { label: "Protocol", value: c.protocol },
        { label: "Observed calls", value: c.callCount === null ? "not counted" : String(c.callCount) },
        ...envelopeFacts(c.envelope),
      ],
      notices,
      evidence: evidenceRef(c.envelope.evidence_ref),
      conflicts: m.conflicts
        .filter((k) => k.winning_fact.type === "edge" && k.winning_fact.id === c.id)
        .map((k) => ({
          id: k.id,
          reason: k.reason,
          losing: k.losing_fact.type === "node" ? evidenceRef(k.losing_fact.id) : null,
        })),
    };
  }
  const ev = evidenceNode(selection.id);
  if (!ev || ev.kind !== "evidence") return null;
  return {
    kind: "evidence",
    title: ev.name,
    facts: [...locatorFacts(ev.body.locator), ...envelopeFacts(ev.body.envelope).filter((f) => f.label !== "Evidence")],
    notices: [],
    evidence: null,
    conflicts: [],
  };
}
