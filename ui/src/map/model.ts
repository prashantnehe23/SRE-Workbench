// S13.4: the shared service map's model. The API serves every figure (getServiceMap); this file only
// turns them into Cytoscape elements, labels and classes, and names each encoding for the legend.
// No arithmetic beyond formatting (R3, R13).
import type { ElementDefinition } from "cytoscape";
import type { components } from "../api/schema";

export type ServiceMapData = components["schemas"]["ServiceMap"];
export type MapNode = components["schemas"]["MapNode"];
export type Lens = ServiceMapData["lens"];
export type Overlay = "criticality" | "latency" | "errors" | "failure_modes" | "sli";

export const OVERLAYS: { id: Overlay; label: string }[] = [
  { id: "criticality", label: "Criticality" },
  { id: "latency", label: "p95 latency" },
  { id: "errors", label: "Error rate" },
  { id: "failure_modes", label: "Failure modes" },
  { id: "sli", label: "SLI measurement points" },
];

export const LENSES: { id: Lens; label: string }[] = [
  { id: "journey", label: "This journey" },
  { id: "all", label: "Everything seen" },
];

const ms = new Intl.NumberFormat("en-GB", { maximumFractionDigits: 0 });
const pct = new Intl.NumberFormat("en-GB", { style: "percent", maximumFractionDigits: 1 });

/** What a node says under the overlay: its label text and the class that colours it. */
export function nodeFace(n: MapNode, overlay: Overlay): { label: string; cls: string } {
  switch (overlay) {
    case "criticality": {
      const c = n.criticality;
      if (!c) return { label: n.name, cls: "crit-unknown" };
      return {
        label: `${n.name} ${c.score.toFixed(2)}${c.label === "critical" ? " (critical)" : ""}`,
        cls: c.label === "critical" ? "crit-critical" : "crit-not_critical",
      };
    }
    case "latency":
      return n.p95_ms === null
        ? { label: `${n.name} · no spans`, cls: "no-data" }
        : { label: `${n.name} · p95 ${ms.format(n.p95_ms)} ms`, cls: "has-data" };
    case "errors":
      return n.error_rate === null
        ? { label: `${n.name} · no spans`, cls: "no-data" }
        : { label: `${n.name} · ${pct.format(n.error_rate)} errors`, cls: n.error_rate > 0 ? "has-errors" : "has-data" };
    case "failure_modes": {
      const { critical, high } = n.failure_modes;
      const parts = [critical > 0 ? `${critical} critical` : "", high > 0 ? `${high} high` : ""].filter(Boolean);
      return {
        label: parts.length ? `${n.name} · ${parts.join(", ")}` : n.name,
        cls: critical > 0 ? "fm-critical" : high > 0 ? "fm-high" : "fm-none",
      };
    }
    case "sli":
      return n.sli_points > 0
        ? { label: `${n.name} · ${n.sli_points} SLI${n.sli_points === 1 ? "" : "s"}`, cls: "sli-measured" }
        : { label: n.name, cls: "sli-none" };
  }
}

export function mapElements(map: ServiceMapData, overlay: Overlay): ElementDefinition[] {
  const nodes: ElementDefinition[] = map.nodes.map((n) => {
    const face = nodeFace(n, overlay);
    return {
      group: "nodes",
      data: { id: n.id, label: face.label },
      classes: [face.cls, n.on_journey ? "on-journey" : "off-journey", n.status === "proposed" ? "proposed" : ""]
        .filter(Boolean)
        .join(" "),
    };
  });
  const edges: ElementDefinition[] = map.edges.map((e) => ({
    group: "edges",
    data: { id: e.id, source: e.from, target: e.to, label: e.mode === "async" ? "async" : "" },
    classes: [e.mode, e.conflicted ? "conflicted" : "", e.status === "proposed" ? "proposed" : ""].filter(Boolean).join(" "),
  }));
  return [...nodes, ...edges];
}

/** Every encoding in use on the map, in words, for the legend: the overlay's, the edges', the lens's. */
export function legend(map: ServiceMapData, overlay: Overlay): { cls: string; text: string }[] {
  const used = new Set(mapElements(map, overlay).flatMap((e) => String(e.classes ?? "").split(" ")));
  const all: { cls: string; text: string }[] = [
    { cls: "crit-critical", text: "Critical to the journey (criticality score shown)" },
    { cls: "crit-not_critical", text: "Not critical (criticality score shown)" },
    { cls: "crit-unknown", text: "No criticality score (not on the service view)" },
    { cls: "has-data", text: "Measured from stored spans" },
    { cls: "has-errors", text: "Some requests ended in an error" },
    { cls: "no-data", text: "No server spans stored" },
    { cls: "fm-critical", text: "Has failure modes in the Critical band" },
    { cls: "fm-high", text: "Has failure modes in the High band" },
    { cls: "fm-none", text: "No Critical or High failure modes" },
    { cls: "sli-measured", text: "An SLI is measured here" },
    { cls: "sli-none", text: "No SLI measured here" },
    { cls: "off-journey", text: "Seen, but not on this journey (faded)" },
    { cls: "proposed", text: "Proposed, not yet checked (dotted outline)" },
    { cls: "sync", text: "Synchronous call (solid line)" },
    { cls: "async", text: "Asynchronous call (dashed line)" },
    { cls: "conflicted", text: "Sources disagree about this call (warning colour, R5)" },
  ];
  return all.filter((l) => used.has(l.cls));
}
