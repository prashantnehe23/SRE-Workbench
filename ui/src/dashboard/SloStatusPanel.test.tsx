import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import fixtureText from "../../../fixtures/slo-status.json?raw";
import type { Marker, SloStatus } from "../api/types";
import { SloStatusPanel } from "./DashboardScreen";
import { budgetLeftText } from "./model";

// `fixtures/slo-status.json` is what `core` works out for fixed counts; a Rust test keeps it in step.
// The panel is rendered from it, so what it shows is what `core` said, formatted and nothing more.
const cases = JSON.parse(fixtureText) as { case: string; status: SloStatus }[];

afterEach(cleanup);

function marker(status: SloStatus): Marker {
  return {
    component_id: "component:x",
    component_name: `part ${status.slo_id}`,
    service_id: "service:x",
    service_name: "shop",
    sli_id: "sli:x",
    slo_id: status.slo_id,
    state: status.state,
  };
}

function rows() {
  const statuses = cases.map((c) => c.status);
  render(<SloStatusPanel statuses={statuses} markers={statuses.map(marker)} />);
  const table = within(screen.getByRole("table"));
  return Object.fromEntries(
    cases.map((c) => {
      const row = table.getByRole("row", { name: new RegExp(c.status.slo_id) });
      return [
        c.case,
        within(row)
          .getAllByRole("cell")
          .map((x) => x.textContent),
      ];
    }),
  );
}

describe("SLO status panel, from core's figures", () => {
  it("shows target, compliance, budget left, burn rate and the date the budget runs out", () => {
    const r = rows();
    // [state, target, compliance, budget left, burn rate, runs out]
    expect(r.burning).toEqual([
      "▲ Burning",
      "99%",
      "99.802%",
      "80.198% (81 events)",
      "10x",
      "2027-01-17",
    ]);
    expect(r.healthy).toEqual([
      "✓ Healthy",
      "99%",
      "99.9%",
      "90% (90 events)",
      "0x",
      "not at this rate",
    ]);
  });

  it("says a spent budget is spent, not a large negative percentage", () => {
    const r = rows();
    expect(r.exhausted).toEqual([
      "✕ Exhausted",
      "99%",
      "95%",
      "none left (overspent by 40 events)",
      "0x",
      "not at this rate",
    ]);
    expect(r.exhausted?.join(" ")).not.toMatch(/-\d/);
  });

  it("shows no data, never 100% or 0%, when there are no valid events", () => {
    const r = rows();
    expect(r["no-data"]).toEqual([
      "– No data",
      "99%",
      "no data",
      "no data",
      "no data",
      "not at this rate",
    ]);
    expect(r["no-data"]?.join(" ")).not.toMatch(/100|\b0%/);
  });

  it("labels figures that come from simulation", () => {
    rows();
    const synthetic = cases.filter(
      (c) => c.status.origin === "synthetic",
    ).length;
    expect(screen.getAllByText("synthetic")).toHaveLength(synthetic);
    expect(cases.some((c) => c.status.origin === "observed")).toBe(true);
  });

  it("falls back to the SLO id when no marker names it, and says when there is no SLO", () => {
    const s = cases[0]!.status;
    render(<SloStatusPanel statuses={[s]} markers={[]} />);
    expect(screen.getByRole("rowheader").textContent).toContain(s.slo_id);
    cleanup();
    render(<SloStatusPanel statuses={[]} markers={[]} />);
    expect(screen.getByText(/No SLO is agreed yet/)).toBeTruthy();
  });

  it("words the budget without recalculating it", () => {
    expect(budgetLeftText(null, null)).toBe("no data");
    expect(budgetLeftText(0, 0)).toBe("none left");
    expect(budgetLeftText(-1, -3)).toBe("none left (overspent by 3 events)");
    expect(budgetLeftText(0.5, 5)).toBe("50% (5 events)");
  });
});
