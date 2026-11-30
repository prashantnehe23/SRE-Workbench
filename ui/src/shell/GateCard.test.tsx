// S13.2: the step strip across the top of a step, and the gate card at its foot. Blockers come from
// the API; Approve is disabled while any remains, with the reason shown; approving asks for a name
// and an optional comment once; the server's refusal is shown as it says it.
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { example, mockApi } from "../test-support/contract";

vi.mock("../topology/graph", () => ({
  drawGraph: () => ({ destroy: () => undefined, select: () => undefined, cy: {} }),
}));

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

function visit(path: string) {
  window.history.replaceState({}, "", path);
}
beforeEach(() => visit("/"));
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** The contract's gates, with the FMEA step's blockers replaced by `fmea`. */
function steps(fmea: Partial<Json> = {}): Json {
  const list = example("listSteps") as Json;
  const g = (list.steps as Json[]).find((s) => s.step === "fmea") as Json;
  Object.assign(g, fmea);
  return list;
}

function api(opts: { steps?: Json; approve?: { status: number; body: unknown } } = {}) {
  let current = opts.steps ?? steps();
  return mockApi((url, method) => {
    const p = url.pathname;
    if (p === "/api/projects")
      return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false }] } };
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages) s.status = ["journey", "topology", "code", "service_view"].includes(s.stage) ? "approved" : s.stage === "fmea" ? "awaiting_approval" : "pending";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/steps" && method === "GET") return { status: 200, body: current };
    if (p === "/api/projects/p1/steps/fmea/approve" && method === "POST") {
      if (opts.approve) return opts.approve;
      current = steps({ awaiting: [], passed: true, approvable: false, blockers: [] });
      const g = (current.steps as Json[]).find((s) => s.step === "fmea");
      return { status: 200, body: g };
    }
    if (p === "/api/projects/p1/journey") return { status: 200, body: example("getJourney") };
    if (p === "/api/projects/p1/fmea") return { status: 200, body: example("getFmea") };
    return undefined;
  });
}

// The whole App renders first, so allow longer than the default second under load.
const card = async () => within(await screen.findByRole("region", { name: /Gate 2/ }, { timeout: 4000 }));

describe("step strip", () => {
  it("shows the six steps with their state and gate number, and opens a step on click", async () => {
    api();
    visit("/projects/p1/stages/fmea");
    render(<App />);
    const strip = within(await screen.findByRole("navigation", { name: "Design steps" }));
    const links = strip.getAllByRole("link");
    expect(links.map((a) => a.querySelector(".strip-name")?.textContent)).toEqual([
      "Journey",
      "Ingest",
      "Topology",
      "Failure modes",
      "SLIs",
      "SLOs",
    ]);
    await waitFor(() => expect(links[3]?.querySelector("[data-state]")?.textContent).toBe("Needs approval"));
    expect(links[2]?.querySelector("[data-state]")?.textContent).toBe("Approved");
    expect(links[3]?.textContent).toContain("G2");
    expect(links[3]?.getAttribute("aria-current")).toBe("step");
    fireEvent.click(links[4] as HTMLElement);
    await waitFor(() => expect(window.location.pathname).toBe("/projects/p1/stages/sli"));
  });

  it("shows SLIs approved once gate 3 passes from records, though the baseline stage never runs", async () => {
    const list = example("listSteps") as Json;
    for (const g of list.steps as Json[]) Object.assign(g, { awaiting: [], remaining: [], passed: g.step !== "slo", approvable: false, blockers: [], warnings: [] });
    const slo = (list.steps as Json[]).find((g) => g.step === "slo") as Json;
    slo.blockers = [{ code: "no_slo", message: "1 approved SLI has no agreed SLO.", count: 1, stage: "slo" }];
    mockApi((url) => {
      const p = url.pathname;
      if (p === "/api/projects")
        return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: true }] } };
      if (p === "/api/projects/p1/stages") {
        const stages = example("listStages") as { stages: Json[] };
        // Everything up to the SLI stage approved; baseline and SLO never move (they are records).
        for (const s of stages.stages) s.status = ["baseline", "slo", "dashboard"].includes(s.stage) ? "pending" : "approved";
        return { status: 200, body: stages };
      }
      if (p === "/api/projects/p1/steps") return { status: 200, body: list };
      if (p === "/api/projects/p1/journey") return { status: 200, body: example("getJourney") };
      return undefined;
    });
    visit("/projects/p1/stages/baseline");
    render(<App />);
    const strip = within(await screen.findByRole("navigation", { name: "Design steps" }));
    const state = (name: string) =>
      strip.getAllByRole("link").find((a) => a.querySelector(".strip-name")?.textContent === name)?.querySelector("[data-state]");
    await waitFor(() => expect(state("SLIs")?.textContent).toBe("Approved"));
    expect(state("SLOs")?.textContent).toBe("Draft");
    // The menu says the same.
    const menu = within(screen.getByRole("navigation", { name: "Workbench" }));
    const item = menu.getAllByRole("link").find((a) => a.querySelector(".nav-name")?.textContent === "SLIs");
    expect(item?.querySelector("[data-state]")?.textContent).toBe("Approved");
  });

  it("keeps SLIs a draft while a baseline is missing, and SLOs not started behind gate 3", async () => {
    const list = example("listSteps") as Json;
    for (const g of list.steps as Json[]) Object.assign(g, { awaiting: [], remaining: [], passed: !["sli", "slo"].includes(g.step), approvable: false, blockers: [], warnings: [] });
    const g3 = (list.steps as Json[]).find((g) => g.step === "sli") as Json;
    g3.blockers = [{ code: "no_baseline", message: "1 approved SLI has no finished baseline.", count: 1, stage: "baseline" }];
    const g4 = (list.steps as Json[]).find((g) => g.step === "slo") as Json;
    g4.blockers = [{ code: "previous_gate", message: "Gate 3 (SLIs) must be passed first.", count: null, stage: null }];
    mockApi((url) => {
      const p = url.pathname;
      if (p === "/api/projects")
        return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: true }] } };
      if (p === "/api/projects/p1/stages") {
        const stages = example("listStages") as { stages: Json[] };
        // The SLI stage is approved: by its stages alone SLIs would read "Approved".
        for (const s of stages.stages) s.status = ["baseline", "slo", "dashboard"].includes(s.stage) ? "pending" : "approved";
        return { status: 200, body: stages };
      }
      if (p === "/api/projects/p1/steps") return { status: 200, body: list };
      if (p === "/api/projects/p1/journey") return { status: 200, body: example("getJourney") };
      return undefined;
    });
    visit("/projects/p1/stages/baseline");
    render(<App />);
    const strip = within(await screen.findByRole("navigation", { name: "Design steps" }, { timeout: 4000 }));
    const state = (name: string) =>
      strip.getAllByRole("link").find((a) => a.querySelector(".strip-name")?.textContent === name)?.querySelector("[data-state]");
    await waitFor(() => expect(state("SLIs")?.textContent).toBe("Draft"));
    expect(state("SLOs")?.textContent).toBe("Not started");
    const menu = within(screen.getByRole("navigation", { name: "Workbench" }));
    const item = (name: string) =>
      menu.getAllByRole("link").find((a) => a.querySelector(".nav-name")?.textContent === name)?.querySelector("[data-state]");
    expect(item("SLIs")?.textContent).toBe("Draft");
    expect(item("SLOs")?.textContent).toBe("Not started");
  });

  it("is not shown outside the design steps", async () => {
    api();
    visit("/projects/p1/stages/dashboard");
    render(<App />);
    await screen.findByRole("navigation", { name: "Workbench" });
    expect(screen.queryByRole("navigation", { name: "Design steps" })).toBeNull();
  });
});

describe("gate card", () => {
  it("lists the blockers from the API and disables Approve with the reason shown", async () => {
    const reason = "1 rule is still proposed: edit or reject it first.";
    api({
      steps: steps({
        approvable: false,
        warnings: [],
        blockers: [{ code: "proposed_facts", message: reason, count: 1, stage: "fmea" }],
      }),
    });
    visit("/projects/p1/stages/fmea");
    render(<App />);
    const c = await card();
    expect(await c.findByText(reason)).toBeTruthy();
    // A name is entered, so only the blocker can be holding the button.
    fireEvent.change(c.getByLabelText("Your name"), { target: { value: "Alex Rivera" } });
    const button = c.getByRole("button", { name: "Approve failure modes" }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    const why = document.getElementById(button.getAttribute("aria-describedby") ?? "");
    expect(why?.textContent).toContain(reason);
  });

  it("asks for the name and an optional comment once, then approves the step", async () => {
    const mock = api({ steps: steps({ blockers: [], approvable: true }) });
    visit("/projects/p1/stages/fmea");
    render(<App />);
    const c = await card();
    fireEvent.change(c.getByLabelText("Your name"), { target: { value: "Alex Rivera" } });
    fireEvent.change(c.getByLabelText("Comment (optional)"), { target: { value: "Scores agreed." } });
    expect(c.getByText("2 failure modes are proposed and not checked; approving accepts them as they stand.")).toBeTruthy();
    const button = c.getByRole("button", { name: "Approve failure modes" }) as HTMLButtonElement;
    await waitFor(() => expect(button.disabled).toBe(false));
    fireEvent.click(button);
    await waitFor(() => expect(mock.calls).toContain("POST /api/projects/p1/steps/fmea/approve"));
    expect(mock.bodies.filter((b) => b.call.endsWith("/approve"))).toEqual([
      { call: "POST /api/projects/p1/steps/fmea/approve", body: { approver_name: "Alex Rivera", approver_role: "sre", comment: "Scores agreed." } },
    ]);
    expect(await c.findByText(/Gate 2 is passed/)).toBeTruthy();
  });

  it("shows the server's message when it refuses the approval", async () => {
    const message = "Gate 1 (Topology) must be passed first.";
    api({
      steps: steps({ blockers: [], approvable: true }),
      approve: { status: 409, body: { code: "stage_blocked", message, detail: null } },
    });
    visit("/projects/p1/stages/fmea");
    render(<App />);
    const c = await card();
    fireEvent.change(c.getByLabelText("Your name"), { target: { value: "Alex" } });
    fireEvent.click(c.getByRole("button", { name: "Approve failure modes" }));
    expect((await c.findByRole("alert")).textContent).toContain(message);
  });

  it("says what comes next when nothing waits, and that gate 4 is agreed on the SLO screen", async () => {
    api();
    visit("/projects/p1/stages/slo");
    render(<App />);
    const c = within(await screen.findByRole("region", { name: /Gate 4/ }, { timeout: 4000 }));
    expect(await c.findByText("Gate 3 (SLIs) must be passed first.")).toBeTruthy();
    expect(c.queryByRole("button", { name: /^Approve/ })).toBeNull();
    expect(c.getByText(/agreed on this screen/)).toBeTruthy();
  });
});
