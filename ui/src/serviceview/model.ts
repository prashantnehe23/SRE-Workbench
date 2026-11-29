// What the service view screen shows, as plain functions over the generated API types. The score
// and its label come from the server (R13): nothing here computes them, it only formats and draws.
import type { ElementDefinition } from "cytoscape";
import type { CriticalityLabel, ServiceCriticality, ServiceViewData } from "../api/types";

export const LABEL_TEXT: Record<CriticalityLabel, string> = {
  critical: "critical",
  not_critical: "not critical",
};

export const INPUT_TEXT = {
  share: "Share of journey traces",
  synchronous: "Waited on (synchronous)",
  failure_propagates: "Failure propagates",
  no_alternative_path: "No alternative path",
} as const;

export const score = (value: number): string => value.toFixed(2);

/** Node size grows with the score; colour and the word "critical" in the label say the rest, so the
 *  drawing does not rely on size or colour alone. */
export function nodeSize(s: number): number {
  return Math.round(22 + 34 * Math.min(1, Math.max(0, s)));
}

export function toElements(view: ServiceViewData): ElementDefinition[] {
  const names = new Set(view.services.map((s) => s.service.id));
  const nodes: ElementDefinition[] = view.services.map((s) => {
    const size = nodeSize(s.score);
    const critical = s.label === "critical";
    return {
      group: "nodes",
      data: { id: s.service.id, label: `${s.service.name} ${score(s.score)}${critical ? " (critical)" : ""}` },
      classes: `${critical ? "critical" : "not-critical"}${s.overridden ? " overridden" : ""}`,
      style: {
        width: size,
        height: size,
        "background-color": critical ? "#c2410c" : "#3b82c4",
        "border-style": s.overridden ? "double" : "solid",
        "border-width": s.overridden ? 5 : 2,
      },
    };
  });
  const edges: ElementDefinition[] = view.edges
    .filter((e) => names.has(e.from) && names.has(e.to))
    .map((e) => {
      const mode = (e.body as { mode?: string }).mode === "async" ? "async" : "sync";
      return {
        group: "edges" as const,
        data: { id: e.id, source: e.from, target: e.to, label: mode === "async" ? "async" : "" },
        classes: mode,
      };
    });
  return [...nodes, ...edges];
}

/** One line for the list: what the person decided, or what the score says. */
export function labelLine(s: ServiceCriticality): string {
  if (!s.overridden || !s.label_override) return LABEL_TEXT[s.label];
  return `${LABEL_TEXT[s.label]} (you overrode "${LABEL_TEXT[s.computed_label]}": ${s.label_override.reason}, ${s.label_override.actor})`;
}
