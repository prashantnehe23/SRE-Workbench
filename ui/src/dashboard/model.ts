// How the dashboard words what the server sent. It only formats: states, compliance, budget left
// and the burn rate are all computed there (R13).
import type { BudgetState, Marker, SloStatus } from "../api/types";

/** The words for a marker state: colour is never the only signal. */
export const STATE_TEXT: Record<BudgetState, string> = {
  healthy: "Healthy",
  burning: "Burning",
  exhausted: "Exhausted",
  no_data: "No data",
};

export const STATE_HELP: Record<BudgetState, string> = {
  healthy: "Within budget and not being spent faster than allowed.",
  burning: "Budget is left, but the last hour spends it faster than allowed.",
  exhausted: "The 30-day error budget is used up.",
  no_data: "No SLO is agreed, or there are no valid events yet.",
};

/** `99.9%`: a ratio as a percentage without trailing zeros. */
export function percent(ratio: number | null): string {
  return ratio === null ? "no data" : `${Number((ratio * 100).toFixed(3))}%`;
}

/** `10x`: a burn rate. */
export function burnText(rate: number | null): string {
  return rate === null ? "no data" : `${Number(rate.toFixed(2))}x`;
}

/** `2025-11-28`: a unix-millisecond time as a UTC date. */
export function dateText(ms: number | null): string {
  return ms === null
    ? "not at this rate"
    : new Date(ms).toISOString().slice(0, 10);
}

export interface ServiceGroup {
  id: string;
  name: string;
  markers: Marker[];
}

/** The markers grouped by service, in the order the service view ranks the services, then by name. */
export function groupMarkers(
  markers: Marker[],
  ranked: string[],
): ServiceGroup[] {
  const byId = new Map<string, ServiceGroup>();
  for (const m of markers) {
    const g = byId.get(m.service_id) ?? {
      id: m.service_id,
      name: m.service_name,
      markers: [],
    };
    g.markers.push(m);
    byId.set(m.service_id, g);
  }
  const rank = (id: string) => {
    const i = ranked.indexOf(id);
    return i === -1 ? Number.MAX_SAFE_INTEGER : i;
  };
  return [...byId.values()].sort(
    (a, b) => rank(a.id) - rank(b.id) || a.name.localeCompare(b.name),
  );
}

export function statusOf(
  list: SloStatus[],
  sloId: string | null,
): SloStatus | undefined {
  return sloId === null ? undefined : list.find((s) => s.slo_id === sloId);
}

/** What is left of the budget, in words: `90% (90 events)`, `none left (overspent by 40 events)`. */
export function budgetLeftText(
  ratio: number | null,
  events: number | null,
): string {
  if (ratio === null) return "no data";
  if (ratio <= 0) {
    // The server's sign is the only thing used: a negative count is how far over the budget went.
    return events !== null && events < 0
      ? `none left (overspent by ${Math.abs(events)} events)`
      : "none left";
  }
  return events === null
    ? percent(ratio)
    : `${percent(ratio)} (${events} events)`;
}
