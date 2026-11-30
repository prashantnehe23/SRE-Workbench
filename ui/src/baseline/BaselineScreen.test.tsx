import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../App";
import { errorExample, example, mockApi } from "../test-support/contract";

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

function slis(): Json[] {
  const base = (example("listSlis") as Json).slis[0] as Json;
  const make = (id: string, name: string, status: string): Json => {
    const c: Json = structuredClone(base);
    c.sli.id = id;
    c.sli.name = name;
    c.sli.envelope.status = status;
    return c;
  };
  return [
    make("sli:a.latency", "Checkout latency", "approved"),
    make("sli:b.drafted", "A drafted SLI", "proposed"),
  ];
}

function finished(over: Json = {}): Json {
  const sim = example("getSimulation") as Json;
  sim.id = "sim1";
  sim.sli_id = "sli:a.latency";
  sim.basis =
    "stub shaped from 240 spans of checkout Charge in the store: median 80 ms, spread 0.45, 0.6% errors";
  sim.baseline = {
    p50_ms: 80,
    p95_ms: 240,
    p99_ms: 410,
    good: 9940,
    valid: 10000,
    ratio: 0.994,
    threshold: { value: 300, unit: "ms" },
    threshold_explorer: [
      { threshold: 150, ratio: 0.9 },
      { threshold: 300, ratio: 0.994 },
      { threshold: 600, ratio: 0.999 },
    ],
    observed: { ratio: 0.99, valid: 5000 },
  };
  return { ...sim, ...over };
}

/** `polls` answers of "running" before the report is ready. */
function api(
  opts: {
    polls?: number;
    start?: { status: number; body: unknown };
    sim?: Json;
  } = {},
) {
  let remaining = opts.polls ?? 0;
  let started = false;
  const done = opts.sim ?? finished();
  const mock = mockApi((url, method) => {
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
              contains_synthetic_data: started,
            },
          ],
        },
      };
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages) s.status = "approved";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/slis" && method === "GET")
      return { status: 200, body: { slis: slis() } };
    if (p === "/api/projects/p1/simulations" && method === "POST") {
      if (opts.start && opts.start.status !== 202) return opts.start;
      started = true;
      return {
        status: 202,
        body: { ...done, status: "running", baseline: null },
      };
    }
    if (p === "/api/projects/p1/simulations/sim1" && method === "GET") {
      if (remaining > 0) {
        remaining -= 1;
        return {
          status: 200,
          body: { ...done, status: "running", baseline: null },
        };
      }
      return { status: 200, body: done };
    }
    return undefined;
  });
  return mock;
}

beforeEach(() =>
  window.history.replaceState({}, "", "/projects/p1/stages/baseline"),
);
afterEach(cleanup);

async function run() {
  fireEvent.change(await screen.findByLabelText("Requests per second"), {
    target: { value: "20" },
  });
  fireEvent.change(screen.getByLabelText("Duration in seconds"), {
    target: { value: "10" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Run baseline" }));
}

describe("Baseline screen", () => {
  it("offers only approved SLIs and says everything on it is synthetic", async () => {
    api();
    render(<App />);
    const choice = (await screen.findByLabelText("SLI")) as HTMLSelectElement;
    expect([...choice.options].map((o) => o.text)).toEqual([
      "Checkout latency",
    ]);
    expect(
      screen.getByText(/numbers on this screen come from a simulation/i),
    ).toBeTruthy();
  });

  it("runs the baseline with what the person chose and shows the report once it is done", async () => {
    const mock = api({ polls: 1 });
    render(<App />);
    await run();
    await waitFor(() =>
      expect(mock.calls).toContain("POST /api/projects/p1/simulations"),
    );
    expect(
      mock.bodies.find((b) => b.call === "POST /api/projects/p1/simulations")
        ?.body,
    ).toEqual({
      sli_id: "sli:a.latency",
      arrival_rate_per_second: 20,
      duration_seconds: 10,
    });
    expect(await screen.findByText(/Running/)).toBeTruthy();
    const report = await screen.findByRole(
      "region",
      { name: "Baseline report" },
      { timeout: 5000 },
    );
    // The ratio at the threshold, in words and numbers the server sent.
    expect(
      within(report).getByText(
        "9940 of 10000 valid events were good (99.4%) within 300 ms.",
      ),
    ).toBeTruthy();
    // Percentiles, labelled as display only.
    expect(within(report).getByText(/p50/)).toBeTruthy();
    expect(within(report).getByText(/display only/i)).toBeTruthy();
    // The threshold explorer lists every threshold the server gave.
    const rows = within(
      within(report).getByRole("table", { name: "Threshold explorer" }),
    ).getAllByRole("row");
    expect(rows).toHaveLength(1 + 3);
    // How the stub was shaped.
    expect(
      within(report).getByText(/240 spans of checkout Charge/),
    ).toBeTruthy();
    // Every figure group is labelled synthetic; the observed ratio is labelled observed.
    expect(
      within(report).getAllByText("synthetic").length,
    ).toBeGreaterThanOrEqual(3);
    const observed = within(report).getByRole("group", { name: "Observed" });
    expect(within(observed).getByText("observed")).toBeTruthy();
    expect(within(observed).getByText(/5000/)).toBeTruthy();
    // The header's synthetic indicator follows the project.
    await waitFor(() =>
      expect(
        screen.getByTestId("synthetic-indicator").getAttribute("data-active"),
      ).toBe("true"),
    );
  });

  it("keeps the simulation in the address so a reload shows the same report", async () => {
    const mock = api();
    render(<App />);
    await run();
    await screen.findByRole(
      "region",
      { name: "Baseline report" },
      { timeout: 5000 },
    );
    expect(window.location.pathname).toBe(
      "/projects/p1/stages/baseline/simulations/sim1",
    );
    cleanup();
    const again = api();
    render(<App />);
    await screen.findByRole(
      "region",
      { name: "Baseline report" },
      { timeout: 5000 },
    );
    expect(again.calls.filter((c) => c.startsWith("POST"))).toHaveLength(0);
    expect(mock.calls.length).toBeGreaterThan(0);
  });

  it("shows the server's reason when the baseline is refused", async () => {
    const e = errorExample();
    api({
      start: {
        status: 409,
        body: {
          ...e,
          code: "sli_not_approved",
          message: "The SLI is not approved yet.",
        },
      },
    });
    render(<App />);
    await run();
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("sli_not_approved");
    expect(alert.textContent).toContain("The SLI is not approved yet.");
  });

  it("shows why a run stopped and no figures when it was aborted", async () => {
    api({
      sim: finished({
        status: "aborted",
        baseline: null,
        failure_reason: "stopped after 20 connection failures in a row",
      }),
    });
    render(<App />);
    await run();
    expect(
      await screen.findByText(
        /stopped after 20 connection failures/,
        {},
        { timeout: 5000 },
      ),
    ).toBeTruthy();
    expect(
      screen.queryByRole("region", { name: "Baseline report" }),
    ).toBeNull();
  });

  it("says so when there are no approved SLIs", async () => {
    mockApi((url) => {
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
                contains_synthetic_data: false,
              },
            ],
          },
        };
      if (p === "/api/projects/p1/stages")
        return { status: 200, body: example("listStages") };
      if (p === "/api/projects/p1/slis")
        return { status: 200, body: { slis: slis().slice(1) } };
      return undefined;
    });
    render(<App />);
    expect(await screen.findByText(/No approved SLIs yet/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Run baseline" })).toBeNull();
  });

  it("follows the SLI of the simulation it shows and names it in the report", async () => {
    window.history.replaceState(
      {},
      "",
      "/projects/p1/stages/baseline/simulations/sim1",
    );
    // The second approved SLI is the one that run belongs to.
    mockApi((url, method) => {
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
      if (p === "/api/projects/p1/slis" && method === "GET") {
        const two = slis()
          .slice(0, 1)
          .concat(
            slis()
              .slice(0, 1)
              .map((c) => ({
                ...c,
                sli: { ...c.sli, id: "sli:z.second", name: "Second SLI" },
              })),
          );
        return { status: 200, body: { slis: two } };
      }
      if (p === "/api/projects/p1/simulations/sim1")
        return { status: 200, body: finished({ sli_id: "sli:z.second" }) };
      return undefined;
    });
    render(<App />);
    const report = await screen.findByRole(
      "region",
      { name: "Baseline report" },
      { timeout: 5000 },
    );
    expect(
      within(report).getByRole("heading", { name: /Second SLI/ }),
    ).toBeTruthy();
    expect((screen.getByLabelText("SLI") as HTMLSelectElement).value).toBe(
      "sli:z.second",
    );
  });

  it("shows percentiles as whole milliseconds, or one decimal under ten", async () => {
    const sim = finished();
    sim.baseline.p50_ms = 48.063;
    sim.baseline.p95_ms = 93.503;
    sim.baseline.p99_ms = 9.46;
    api({ sim });
    render(<App />);
    await run();
    const table = await screen.findByRole(
      "table",
      { name: "Latency percentiles" },
      { timeout: 5000 },
    );
    expect(within(table).getByText("48 ms")).toBeTruthy();
    expect(within(table).getByText("94 ms")).toBeTruthy();
    expect(within(table).getByText("9.5 ms")).toBeTruthy();
  });
});
