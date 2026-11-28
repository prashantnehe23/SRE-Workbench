// A small topology for UI tests: two services seen in traces, a manifest-only one, an async declared
// edge, and one conflict. Built from the generated API types, so it cannot drift from the contract.
import type { components } from "../api/schema";
import type { Topology } from "../topology/model";

type Env = components["schemas"]["FactEnvelope"];
export const env = (over: Partial<Env> = {}): Env => ({
  source: "trace",
  confidence: 0.95,
  evidence_ref: "evidence:trace:1",
  stage: "topology",
  status: "proposed",
  created_at: 1,
  ...over,
});

export const svc = (name: string, over: Partial<Env> = {}) => ({
  kind: "service" as const,
  id: `service:${name}`,
  name,
  body: { id: `service:${name}`, name, envelope: env(over) },
});

export const call = (from: string, to: string, over: { mode?: "sync" | "async"; count?: number | null; env?: Partial<Env>; protocol?: string } = {}) => ({
  kind: "CALLS" as const,
  id: `CALLS|service:${from}|service:${to}`,
  from: `service:${from}`,
  to: `service:${to}`,
  body: {
    from: `service:${from}`,
    to: `service:${to}`,
    protocol: over.protocol ?? "grpc",
    mode: over.mode ?? "sync",
    call_count: over.count === undefined ? 10 : over.count,
    envelope: env(over.env),
  },
});

export const evidence = (id: string, name: string, locator: components["schemas"]["EvidenceLocator"]) => ({
  kind: "evidence" as const,
  id,
  name,
  body: { id, locator, envelope: env({ evidence_ref: id }) },
});

export const topology = (): Topology => ({
  nodes: [
    svc("checkout"),
    svc("payment"),
    svc("kafka", { source: "manifest", confidence: 0.7 }),
    evidence("evidence:trace:1", "trace aaaa span bbbb", { type: "trace", trace_id: "aaaa", span_id: "bbbb" }),
    evidence("evidence:manifest:x", "compose.yaml: services.checkout.environment.EMAIL_ADDR", {
      type: "manifest",
      file: "compose.yaml",
      key: "services.checkout.environment.EMAIL_ADDR",
    }),
  ],
  edges: [
    call("checkout", "payment"),
    call("checkout", "kafka", { mode: "async", count: 0, protocol: "kafka", env: { source: "manifest", confidence: 0.7 } }),
  ],
  conflicts: [
    {
      id: "conflict:1",
      winning_fact: { type: "edge", id: "CALLS|service:checkout|service:payment" },
      losing_fact: { type: "node", id: "evidence:manifest:x" },
      reason: "the manifest declares http; the traces show grpc",
    },
  ],
});

/** A larger topology: `n` services in a ring with chords, for drawing-time checks. */
export function bigTopology(n: number): Topology {
  const nodes: Topology["nodes"] = [];
  const edges: Topology["edges"] = [];
  for (let i = 0; i < n; i++) nodes.push(svc(`s${i}`));
  for (let i = 0; i < n; i++) {
    edges.push(call(`s${i}`, `s${(i + 1) % n}`));
    edges.push(call(`s${i}`, `s${(i * 7 + 3) % n}`, { mode: i % 5 === 0 ? "async" : "sync" }));
  }
  const seen = new Set<string>();
  const unique = edges.filter((e) => e.from !== e.to && !seen.has(e.id) && seen.add(e.id));
  return { nodes, edges: unique, conflicts: [] };
}
