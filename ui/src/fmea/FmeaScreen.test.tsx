import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import type { FmeaRow } from "../api/types";
import { errorExample, example, gatesFor, mockApi } from "../test-support/contract";
import { sortRows } from "./model";

// The shared service map (S13.4) draws with Cytoscape, which jsdom cannot paint.
vi.mock("../topology/graph", () => ({
  drawGraph: () => ({ destroy: () => undefined, select: () => undefined, cy: {} }),
}));

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

/** The contract's row, three times with different scores and components. */
function rows(): Json[] {
  const base = (example("getFmea") as Json).rows[0] as Json;
  const make = (id: string, component: string, name: string, s: number, o: number, d: number, tenet: string, sources: Json): Json => {
    const r: Json = structuredClone(base);
    r.failure_mode.id = id;
    r.failure_mode.name = name;
    r.failure_mode.body.id = id;
    r.failure_mode.body.name = name;
    r.failure_mode.body.envelope.status = "verified";
    r.component_id = component;
    r.severity = s;
    r.occurrence = o;
    r.detection = d;
    r.rpn = s * o * d;
    r.priority = { band: s * o * d > 400 ? "critical" : s * o * d > 200 || s >= 9 ? "high" : "medium", reason: s >= 9 && s * o * d <= 200 ? `High: severity ${s} floor, RPN ${s * o * d} alone would be Medium` : `RPN ${s * o * d}` };
    r.watchlist = s >= 9;
    r.tenet = tenet;
    r.score_sources = sources;
    r.rationale = `Because of ${name}.`;
    r.evidence = [`src/${name}.go:1-3`];
    return r;
  };
  return [
    make("failure_mode:a", "component:web.call.api", "Alpha", 9, 6, 8, "latency", { severity: "rule", occurrence: "rule", detection: "model" }),
    make("failure_mode:b", "component:db.handler", "Bravo", 8, 5, 3, "availability", { severity: "rule", occurrence: "model", detection: "model" }),
    make("failure_mode:c", "component:cart.call.x", "Charlie", 10, 2, 2, "correctness", { severity: "human", occurrence: "model", detection: "model" }),
  ];
}

function api(opts: { status?: string; start?: { status: number; body: unknown } } = {}) {
  let current = rows().sort((a, b) => b.rpn - a.rpn);
  let status = opts.status ?? "awaiting_approval";
  return mockApi((url, method) => {
    const p = url.pathname;
    if (p === "/api/projects")
      return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false }] } };
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages) s.status = s.stage === "fmea" ? status : "approved";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/fmea" && method === "GET") return { status: 200, body: { rows: current } };
    if (p === "/api/projects/p1/fmea/failure_mode%3Ac" && method === "PATCH") {
      current = structuredClone(current);
      const r = current.find((x) => x.failure_mode.id === "failure_mode:c") as Json;
      r.severity = 10;
      r.occurrence = 10;
      r.detection = 10;
      r.rpn = 1000;
      r.score_sources = { severity: "human", occurrence: "human", detection: "human" };
      current.sort((a, b) => b.rpn - a.rpn);
      return { status: 200, body: r };
    }
    if (p === "/api/projects/p1/stages/fmea/start" && method === "POST") {
      if (opts.start && opts.start.status !== 202) return opts.start;
      status = "awaiting_approval";
      return { status: 202, body: { stage: "fmea", run_id: "r", status, failure_reason: null, updated_at: 1 } };
    }
    if (p === "/api/projects/p1/steps" && method === "GET") return { status: 200, body: gatesFor("fmea", status === "approved") };
    if (p === "/api/projects/p1/steps/fmea/approve" && method === "POST") {
      status = "approved";
      return { status: 200, body: (gatesFor("fmea", true).steps as Record<string, unknown>[]).find((g) => g.step === "fmea") };
    }
    return undefined;
  });
}

const names = () =>
  within(screen.getByRole("table", { name: "Failure modes" }))
    .getAllByRole("row")
    .slice(1)
    .map((r) => within(r).getAllByRole("cell")[1]?.firstChild?.textContent?.trim());

beforeEach(() => window.history.replaceState({}, "", "/projects/p1/stages/fmea"));
afterEach(cleanup);

describe("sorting", () => {
  it("orders by a column, numbers high to low first and words A to Z, keeping the server's order for ties", () => {
    const r = rows() as unknown as FmeaRow[];
    expect(sortRows(r, "rpn", "desc").map((x) => x.rpn)).toEqual([432, 120, 40]);
    expect(sortRows(r, "severity", "desc").map((x) => x.severity)).toEqual([10, 9, 8]);
    expect(sortRows(r, "component", "asc").map((x) => x.component_id)).toEqual(["component:cart.call.x", "component:db.handler", "component:web.call.api"]);
    const tie = [r[0]!, { ...r[1]!, severity: r[0]!.severity }] as FmeaRow[];
    expect(sortRows(tie, "severity", "desc").map((x) => x.failure_mode.id)).toEqual(["failure_mode:a", "failure_mode:b"]);
  });
});

describe("FMEA screen", () => {
  it("shows the table with every column, the RPN from the server and who set each score", async () => {
    api();
    render(<App />);
    const table = await screen.findByRole("table", { name: "Failure modes" });
    const heads = within(table).getAllByRole("columnheader").map((h) => h.textContent);
    expect(heads.slice(0, 10)).toEqual(["Component", "Failure mode", "Effect", "S", "O", "D", "RPN", "Priority", "Tenet", "Evidence"]);
    const first = within(table).getAllByRole("row")[1] as HTMLElement;
    expect(within(first).getByText("432")).toBeTruthy();
    expect(within(first).getByText("web.call.api")).toBeTruthy();
    expect(within(first).getByText("src/Alpha.go:1-3")).toBeTruthy();
    expect(within(first).getAllByText("(rule)")).toHaveLength(2);
    expect(within(first).getByText("(model)")).toBeTruthy();
    expect(names()).toEqual(["Alpha", "Bravo", "Charlie"]);
  });

  it("sorts when a header is pressed and says which way", async () => {
    api();
    render(<App />);
    await screen.findByRole("table", { name: "Failure modes" });
    const rpn = screen.getByRole("columnheader", { name: "RPN" });
    expect(rpn.getAttribute("aria-sort")).toBe("descending");
    fireEvent.click(within(rpn).getByRole("button", { name: "RPN" }));
    expect(rpn.getAttribute("aria-sort")).toBe("ascending");
    expect(names()).toEqual(["Charlie", "Bravo", "Alpha"]);
    fireEvent.click(screen.getByRole("button", { name: "Component" }));
    expect(screen.getByRole("columnheader", { name: "Component" }).getAttribute("aria-sort")).toBe("ascending");
    expect(names()).toEqual(["Charlie", "Bravo", "Alpha"]); // cart, db, web
    fireEvent.click(screen.getByRole("button", { name: "S" }));
    expect(names()).toEqual(["Charlie", "Alpha", "Bravo"]); // 10, 9, 8
  });

  it("lets a person edit the scores with their name, and the row moves", async () => {
    const mock = api();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Edit scores of Charlie (cart.call.x)" }));
    const form = screen.getByRole("form", { name: "Edit scores of Charlie (cart.call.x)" });
    const save = within(form).getByRole("button", { name: "Save scores" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    for (const l of ["Severity", "Occurrence", "Detection"]) fireEvent.change(within(form).getByLabelText(l), { target: { value: "10" } });
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Alex" } });
    fireEvent.click(save);
    await waitFor(() => expect(mock.calls).toContain("PATCH /api/projects/p1/fmea/failure_mode%3Ac"));
    expect(mock.bodies.find((b) => b.call.startsWith("PATCH"))?.body).toEqual({ actor: "Alex", severity: 10, occurrence: 10, detection: 10 });
    await waitFor(() => expect(names()[0]).toBe("Charlie"));
    expect(screen.getByText("1000")).toBeTruthy();
  });

  it("offers no editing once approved", async () => {
    api({ status: "approved" });
    render(<App />);
    await screen.findByRole("table", { name: "Failure modes" });
    expect(screen.queryByRole("button", { name: /Edit scores/ })).toBeNull();
    expect(screen.getByText(/Approved\. The scores are fixed/)).toBeTruthy();
  });

  it("approves with a named person, a role and an optional comment", async () => {
    const mock = api();
    render(<App />);
    const form = await screen.findByRole("form", { name: "Approve Failure modes" });
    const button = within(form).getByRole("button", { name: /^Approve/ }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Sam" } });
    fireEvent.change(within(form).getByLabelText("Role"), { target: { value: "development" } });
    fireEvent.change(within(form).getByLabelText("Comment (optional)"), { target: { value: "Looks right" } });
    fireEvent.click(button);
    await waitFor(() => expect(mock.calls).toContain("POST /api/projects/p1/steps/fmea/approve"));
    expect(mock.bodies.find((b) => b.call.includes("/approve"))?.body).toEqual({
      approver_name: "Sam",
      approver_role: "development",
      comment: "Looks right",
    });
    expect(await screen.findByText(/Approved\. The scores are fixed/)).toBeTruthy();
  });

  it("runs the stage when it has not run, and says what is missing when it cannot", async () => {
    const mock = api({
      status: "pending",
      start: { status: 503, body: { ...errorExample(), code: "model_not_configured", message: "set OPENAI_API_KEY" } },
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Run the FMEA" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("model_not_configured");
    expect(alert.textContent).toContain("OPENAI_API_KEY");
    expect(mock.calls).toContain("POST /api/projects/p1/stages/fmea/start");
  });

  it("starts the stage and then offers editing and approval", async () => {
    api({ status: "pending" });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Run the FMEA" }));
    expect(await screen.findByRole("form", { name: "Approve Failure modes" })).toBeTruthy();
  });
});

describe("priority and the catastrophic watchlist", () => {
  it("shows each band with its reason and lists severity 9 and 10 on the watchlist whatever the RPN", async () => {
    api();
    render(<App />);
    const list = await screen.findByRole("region", { name: "Catastrophic watchlist" });
    const items = within(list).getAllByRole("listitem").map((l) => l.textContent);
    expect(items.some((t) => t?.includes("Alpha") && t.includes("severity 9"))).toBe(true);
    expect(items.some((t) => t?.includes("Charlie") && t.includes("severity 10") && t.includes("High"))).toBe(true);
    expect(items.some((t) => t?.includes("Bravo"))).toBe(false);
    const table = screen.getByRole("table", { name: "Failure modes" });
    // Charlie is RPN 40, which is Medium on its own, and is High because of its severity.
    expect(within(table).getByText(/High: severity 10 floor, RPN 40 alone would be Medium/)).toBeTruthy();
  });

  it("sorts by priority", async () => {
    api();
    render(<App />);
    await screen.findByRole("table", { name: "Failure modes" });
    fireEvent.click(screen.getByRole("button", { name: "Priority" }));
    expect(screen.getByRole("columnheader", { name: "Priority" }).getAttribute("aria-sort")).toBe("descending");
    expect(names()[0]).toBe("Alpha"); // critical (432), then the two High
  });

  it("asks for a reason when a watchlist severity is lowered, and sends it", async () => {
    const mock = api();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Edit scores of Charlie (cart.call.x)" }));
    const form = screen.getByRole("form", { name: "Edit scores of Charlie (cart.call.x)" });
    expect(within(form).queryByLabelText(/Why is the severity lower/)).toBeNull();
    fireEvent.change(within(form).getByLabelText("Severity"), { target: { value: "6" } });
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Alex" } });
    const save = within(form).getByRole("button", { name: "Save scores" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText(/Why is the severity lower/), { target: { value: "A retry absorbs it" } });
    expect(save.disabled).toBe(false);
    fireEvent.click(save);
    await waitFor(() => expect(mock.calls).toContain("PATCH /api/projects/p1/fmea/failure_mode%3Ac"));
    expect(mock.bodies.find((b) => b.call.startsWith("PATCH"))?.body).toMatchObject({ severity: 6, justification: "A retry absorbs it" });
  });
});
