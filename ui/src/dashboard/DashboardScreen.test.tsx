import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { errorExample, example, mockApi } from "../test-support/contract";
import { burnText, dateText, groupMarkers, percent } from "./model";

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

beforeEach(() =>
  window.history.replaceState({}, "", "/projects/p1/stages/dashboard"),
);
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** The contract's dashboard with one more marker, in another service, with no SLO. */
function dashboard(): Json {
  const d = example("getDashboard") as Json;
  d.markers = [
    d.markers[0],
    {
      component_id: "component:ads.serve",
      component_name: "serve ads",
      service_id: "service:ads",
      service_name: "ads",
      sli_id: "sli:ads-availability",
      slo_id: null,
      state: "no_data",
    },
  ];
  return d;
}

function api(
  over: { dashboard?: { status: number; body: unknown }; trail?: Json } = {},
) {
  return mockApi((url, method) => {
    const p = url.pathname;
    if (p === "/api/projects")
      return {
        status: 200,
        body: {
          projects: [
            {
              id: "p1",
              name: "Demo",
              created_at: 1,
              contains_synthetic_data: true,
            },
          ],
        },
      };
    if (p === "/api/projects/p1/stages")
      return { status: 200, body: example("listStages") };
    if (p === "/api/projects/p1/dashboard" && method === "GET")
      return over.dashboard ?? { status: 200, body: dashboard() };
    if (/\/slis\/.+\/evidence-trail$/.test(p))
      return { status: 200, body: over.trail ?? example("getEvidenceTrail") };
    return undefined;
  });
}

describe("Dashboard", () => {
  it("shows the journey steps and a marker for each place an SLI is measured, grouped by service", async () => {
    api();
    render(<App />);
    const board = await screen.findByRole("region", { name: "Dashboard" });
    const journey = within(
      within(board).getByRole("region", { name: "Journey" }),
    );
    const steps = journey.getAllByRole("listitem").map((li) => li.querySelector(".step-name")?.textContent);
    expect(steps).toEqual(
      ((example("getDashboard") as Json).journey.steps as Json[]).map(
        (s) => s.name,
      ),
    );
    const payment = within(
      within(board).getByRole("article", { name: "payment" }),
    );
    expect(
      payment.getByRole("button", { name: /charge call/ }).textContent,
    ).toContain("Healthy");
    const ads = within(within(board).getByRole("article", { name: "ads" }));
    // No SLO and no data: said in words, never shown as healthy.
    expect(
      ads.getByRole("button", { name: /serve ads/ }).textContent,
    ).toContain("No data");
    expect(
      ads.getByRole("button", { name: /serve ads/ }).textContent,
    ).not.toContain("Healthy");
  });

  it("shows the status panel with the server's SLO figures on the dashboard", async () => {
    api();
    render(<App />);
    const panel = within(
      await screen.findByRole("region", { name: "SLO status" }),
    );
    const s = (example("getDashboard") as Json).slo_status[0] as Json;
    const row = panel.getByRole("row", { name: /charge call/ });
    expect(row.textContent).toContain(percent(s.compliance));
    expect(row.textContent).toContain(`${s.budget_remaining_events} events`);
  });

  it("says in words that simulated figures are simulated", async () => {
    api();
    render(<App />);
    expect((await screen.findByRole("note")).textContent).toMatch(
      /simulated data/,
    );
  });

  it("opens the SLI, its SLO and the evidence under it when a marker is chosen", async () => {
    const mock = api();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /charge call/ }));
    const trail = within(
      await screen.findByRole("complementary", { name: "Evidence trail" }),
    );
    expect(mock.calls).toContain(
      "GET /api/projects/p1/slis/sli%3Apayment-availability/evidence-trail",
    );
    const expected = example("getEvidenceTrail") as Json;
    await waitFor(() =>
      expect(trail.getByRole("region", { name: "SLI" }).textContent).toContain(
        expected.sli.name,
      ),
    );
    expect(
      trail.getByRole("region", { name: "Failure modes" }).textContent,
    ).toContain(expected.failure_modes[0].name);
    expect(
      trail.getByRole("region", { name: "Evidence" }).textContent,
    ).toContain(expected.evidence[0].name);
    // This contract example has no SLO yet: it says so rather than inventing a target.
    expect(trail.getByRole("region", { name: "SLO" }).textContent).toMatch(
      /No target is agreed/,
    );
  });

  it("shows the server's figures for the SLO, formatted and not recalculated", async () => {
    const t = example("getEvidenceTrail") as Json;
    t.slo = {
      kind: "slo",
      id: "slo:payment-availability",
      name: "Payment availability",
      body: {
        id: "slo:payment-availability",
        name: "Payment availability",
        target: 0.999,
        envelope: t.sli.body.envelope,
      },
    };
    api({ trail: t });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /charge call/ }));
    const slo = within(await screen.findByRole("region", { name: "SLO" }));
    const s = (example("getDashboard") as Json).slo_status[0] as Json;
    expect(slo.getByText("99.9%")).toBeTruthy();
    expect(slo.getByText(percent(s.compliance))).toBeTruthy();
    expect(
      slo.getByText(new RegExp(`${s.budget_remaining_events} events`)),
    ).toBeTruthy();
    expect(slo.getByText(burnText(s.burn_rate))).toBeTruthy();
    // The contract example is synthetic, so the page says so next to the figures.
    expect(slo.getByText(/simulated data/)).toBeTruthy();
  });

  it("shows an error from the server and an empty state with no markers", async () => {
    api({ dashboard: { status: 404, body: errorExample() } });
    render(<App />);
    expect((await screen.findByRole("alert")).textContent).toContain(
      "not_found",
    );
    cleanup();
    const empty = dashboard();
    empty.markers = [];
    api({ dashboard: { status: 200, body: empty } });
    render(<App />);
    expect(
      await screen.findByText(/No SLI is placed on a component yet/),
    ).toBeTruthy();
  });
});

describe("dashboard words", () => {
  it("formats without recalculating", () => {
    expect(percent(0.9995)).toBe("99.95%");
    expect(percent(null)).toBe("no data");
    expect(burnText(10)).toBe("10x");
    expect(burnText(null)).toBe("no data");
    expect(dateText(null)).toBe("not at this rate");
    expect(dateText(Date.UTC(2025, 10, 28))).toBe("2025-11-28");
  });

  it("orders services as the service view ranks them", () => {
    const m = (service: string): Json => ({
      service_id: `service:${service}`,
      service_name: service,
      sli_id: `sli:${service}`,
    });
    const g = groupMarkers([m("a"), m("b"), m("c"), m("b")] as never, [
      "service:c",
      "service:b",
    ]);
    expect(g.map((x) => x.name)).toEqual(["c", "b", "a"]);
    expect(g[1]?.markers).toHaveLength(2);
  });
});
