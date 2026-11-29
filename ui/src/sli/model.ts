// What an SLI card says, in plain words. It only formats what the server sent (R13).
import type { SliView } from "../api/types";

export const SCOPE_TEXT = { boundary: "boundary: where the user meets the system", component: "component" } as const;

/** "The share of <valid events> that <good events>, within 300 ms." */
export function definition(v: SliView): string {
  const { valid, good, threshold } = v.sli;
  const within = threshold ? `, within ${threshold.value} ${threshold.unit}` : "";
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
  return calls.length > 0 ? `${at}, which calls ${calls.join(", ")}.` : `${at}.`;
}

/** `failure_mode:checkout.call.payment.Charge.sync_call.timeout` reads as the part after the prefix. */
export function shortId(id: string): string {
  return id.replace(/^(failure_mode|component|sli):/, "");
}
