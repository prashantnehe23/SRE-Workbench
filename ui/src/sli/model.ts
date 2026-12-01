// What an SLI card says, in plain words. It only formats what the server sent (R13).
import type { ElementDefinition } from "cytoscape";
import type { SliView } from "../api/types";
import { isRate } from "../slo/model";

export const SCOPE_TEXT = {
  boundary: "boundary: where the user meets the system",
  component: "component",
} as const;

/** "The share of <valid events> that <good events>, within 300 ms." */
export function definition(v: SliView): string {
  const { valid, good, threshold } = v.sli;
  if (v.sli.tenet === "throughput" && threshold && isRate(threshold.unit)) {
    // Counted per second: a second with traffic is valid, and good when it served enough.
    return `The share of seconds with traffic that serve at least ${threshold.value} ${threshold.unit} (${good.description}), among ${valid.description}.`;
  }
  const within = threshold
    ? `, within ${threshold.value} ${threshold.unit}`
    : "";
  return `The share of ${valid.description} that ${good.description}${within}.`;
}

/** The events counted, as the spans or metric they come from. */
export function events(v: SliView): string {
  const { valid } = v.sli;
  return `${valid.source === "span" ? "spans" : "the metric"} named “${valid.name}” of ${valid.service}`;
}

/** Where it sits on the topology, in a sentence. */
export function position(v: SliView): string {
  const { service, component, calls } = v.position;
  const at = `Measured at ${component || v.measured_at} in the ${service || "unknown"} service`;
  return calls.length > 0
    ? `${at}, which calls ${calls.join(", ")}.`
    : `${at}.`;
}

/** `failure_mode:checkout.call.payment.Charge.sync_call.timeout` reads as the part after the prefix. */
export function shortId(id: string): string {
  return id.replace(/^(failure_mode|component|sli):/, "");
}

/** The service and component a card is about, with who calls it and whom it calls, as graph
 *  elements. The measured component is marked so it can be highlighted. */
export function positionElements(v: SliView): ElementDefinition[] {
  const { service, component, calls, called_by } = v.position;
  if (!service) return [];
  const here = "here";
  const nodes: ElementDefinition[] = [
    {
      data: { id: here, label: `${component || v.measured_at} (${service})` },
      classes: "measured",
    },
  ];
  const edges: ElementDefinition[] = [];
  called_by.forEach((s, i) => {
    nodes.push({ data: { id: `up${i}`, label: s } });
    edges.push({ data: { id: `ue${i}`, source: `up${i}`, target: here } });
  });
  calls.forEach((s, i) => {
    nodes.push({ data: { id: `down${i}`, label: s } });
    edges.push({ data: { id: `de${i}`, source: here, target: `down${i}` } });
  });
  return [...nodes, ...edges];
}
