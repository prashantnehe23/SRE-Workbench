// What the FMEA table shows and how it sorts. The scores and the RPN come from the server (R13):
// nothing here computes them, it orders and formats what it was given.
import type { FmeaRow } from "../api/types";

export type SortKey = "component" | "name" | "severity" | "occurrence" | "detection" | "rpn" | "priority" | "tenet";
export type Direction = "asc" | "desc";

export const SOURCE_TEXT = { rule: "rule", model: "model", human: "you" } as const;

/** `component:checkout.call.payment.Charge` reads as `checkout.call.payment.Charge`. */
export function componentName(id: string): string {
  return id.replace(/^component:/, "");
}

/** The bands in order, for sorting: Critical above High above Medium. */
const BAND_ORDER = { medium: 0, high: 1, critical: 2 } as const;

export const BAND_TEXT = { medium: "Medium", high: "High", critical: "Critical" } as const;

const value = (r: FmeaRow, key: SortKey): string | number => {
  switch (key) {
    case "priority":
      return BAND_ORDER[r.priority.band];
    case "component":
      return componentName(r.component_id);
    case "name":
      return r.failure_mode.name;
    case "tenet":
      return r.tenet;
    default:
      return r[key];
  }
};

/** A sorted copy. Equal values keep the server's order (highest RPN first), so a sort is stable. */
export function sortRows(rows: FmeaRow[], key: SortKey, direction: Direction): FmeaRow[] {
  const sign = direction === "asc" ? 1 : -1;
  return rows
    .map((r, i) => ({ r, i }))
    .sort((a, b) => {
      const x = value(a.r, key);
      const y = value(b.r, key);
      const c = typeof x === "number" && typeof y === "number" ? x - y : String(x).localeCompare(String(y));
      return c !== 0 ? sign * c : a.i - b.i;
    })
    .map(({ r }) => r);
}

/** Numbers sort high to low first (the worst on top); words sort A to Z first. */
export function firstDirection(key: SortKey): Direction {
  return key === "component" || key === "name" || key === "tenet" ? "asc" : "desc";
}
