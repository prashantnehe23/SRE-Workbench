import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { errorExample, example, gatesFor, mockApi } from "../test-support/contract";
import { nodeSize, toElements } from "./model";
import type { ServiceViewData } from "../api/types";

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

const drawn: { elements: any[][]; fail: string | null } = { elements: [], fail: null }; // eslint-disable-line @typescript-eslint/no-explicit-any
vi.mock("../topology/graph", () => ({
  drawGraph: (_el: HTMLElement, elements: unknown[]) => {
    if (drawn.fail) throw new Error(drawn.fail);
    drawn.elements.push(elements);
    return { destroy: () => undefined, select: () => undefined, cy: {} };
  },
}));

/** The contract's service view with a second, low-scoring service the person can override. */
function view(): Json {
  const v = example("getServiceView") as Json;
  const payment = v.services[0] as Json;
  const ads: Json = structuredClone(payment);
  ads.service.id = "service:ads";
  ads.service.name = "ads";
  ads.service.body.id = "service:ads";
  ads.service.body.name = "ads";
  ads.score = 0.35;
  ads.label = "not_critical";
  ads.computed_label = "not_critical";
  ads.traces = 150;
  ads.inputs.share.basis = "150 of 433 journey traces pass through it";
  v.services = [payment, ads];
  v.steps = [
    { ...(v.steps[0] as Json), id: "step:1", position: 1, name: "Review cart" },
    { ...(v.steps[0] as Json), id: "step:2", position: 2, name: "Pay" },
  ];
  return v;
}

function api(opts: { status?: string; get?: { status: number; body: unknown } } = {}) {
  let current = view();
  let status = opts.status ?? "awaiting_approval";
  return mockApi((url, method) => {
    const p = url.pathname;
    if (p === "/api/projects")
      return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false }] } };
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages) s.status = s.stage === "service_view" ? status : "approved";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/service-view" && method === "GET") return opts.get ?? { status: 200, body: current };
    if (p === "/api/projects/p1/service-view/ads/override" && method === "PUT") {
      current = structuredClone(current);
      const ads = (current.services as Json[])[1] as Json;
      ads.label = "critical";
      ads.overridden = true;
      ads.label_override = {
        id: "override:service:ads",
        service_id: "service:ads",
        label: "critical",
        reason: "Ads pay for the site",
        actor: "Alex",
        envelope: { ...ads.service.body.envelope, source: "human", status: "proposed", confidence: 1 },
      };
      return { status: 200, body: ads };
    }
    if (p === "/api/projects/p1/stages/service_view/start" && method === "POST") {
      status = "awaiting_approval";
      return { status: 202, body: { stage: "service_view", run_id: "r", status, failure_reason: null, updated_at: 1 } };
    }
    if (p === "/api/projects/p1/steps" && method === "GET") return { status: 200, body: gatesFor("topology", status === "approved") };
    if (p === "/api/projects/p1/steps/topology/approve" && method === "POST") {
      status = "approved";
      return { status: 200, body: (gatesFor("topology", true).steps as Record<string, unknown>[]).find((g) => g.step === "topology") };
    }
    return undefined;
  });
}

beforeEach(() => {
  drawn.elements = [];
  drawn.fail = null;
  window.history.replaceState({}, "", "/projects/p1/stages/service_view");
});
afterEach(cleanup);

describe("service view model", () => {
  it("makes a higher score a bigger node and says critical in the label, not by colour alone", () => {
    const els = toElements(view() as ServiceViewData);
    const nodes = els.filter((e) => e.group === "nodes");
    const [a, b] = nodes as { data: { label: string }; style: { width: number } }[];
    expect(a!.style.width).toBeGreaterThan(b!.style.width);
    expect(a!.data.label).toContain("(critical)");
    expect(b!.data.label).not.toContain("critical");
    expect(nodeSize(0)).toBe(22);
    expect(nodeSize(1)).toBe(56);
  });
});

describe("service view screen", () => {
  it("shows the steps across the top and the services ranked with their inputs", async () => {
    api();
    render(<App />);
    const steps = await screen.findByRole("list", { name: "Journey steps" });
    expect(within(steps).getAllByRole("listitem").map((l) => l.querySelector(".step-name")?.textContent)).toEqual(["Review cart", "Pay"]);
    const table = screen.getByRole("table", { name: "Criticality ranking" });
    const rows = within(table).getAllByRole("row").slice(1);
    expect(rows.map((r) => within(r).getAllByRole("cell")[0]?.firstChild?.textContent)).toEqual(["payment", "ads"]);
    expect(within(rows[0]!).getByText("1.00")).toBeTruthy();
    expect(within(rows[1]!).getByText("0.35")).toBeTruthy();
    expect(screen.getByText(/Left out by configuration: flagd/)).toBeTruthy();
    await waitFor(() => expect(drawn.elements).toHaveLength(1));
    expect(within(table).getAllByText(/Why/)).toHaveLength(2);
    expect(screen.getAllByText(/150 of 433 journey traces/).length).toBeGreaterThan(0);
  });

  it("lets a person override a label with a reason, and shows it as theirs", async () => {
    const mock = api();
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Override ads" }));
    const form = screen.getByRole("form", { name: "Override ads" });
    const save = within(form).getByRole("button", { name: "Save override" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Reason"), { target: { value: "Ads pay for the site" } });
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Alex" } });
    fireEvent.click(save);
    await waitFor(() => expect(mock.calls).toContain("PUT /api/projects/p1/service-view/ads/override"));
    expect(mock.bodies.find((b) => b.call.startsWith("PUT"))?.body).toEqual({
      label: "critical",
      reason: "Ads pay for the site",
      actor: "Alex",
    });
    expect(await screen.findByText(/you overrode "not critical": Ads pay for the site, Alex/)).toBeTruthy();
    // The score stayed as computed.
    expect(screen.getByText("0.35")).toBeTruthy();
  });

  it("offers no override or approval buttons for an approved stage", async () => {
    api({ status: "approved" });
    render(<App />);
    await screen.findByRole("table", { name: "Criticality ranking" });
    expect(screen.queryByRole("button", { name: /Override/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Approve service view/ })).toBeNull();
    expect(screen.getByText(/Approved\. The labels are fixed/)).toBeTruthy();
  });

  it("runs the stage when it has not run, then offers overrides", async () => {
    const mock = api({ status: "pending" });
    render(<App />);
    expect(screen.queryByRole("button", { name: /Override/ })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Run the service view" }));
    await waitFor(() => expect(mock.calls).toContain("POST /api/projects/p1/stages/service_view/start"));
    expect(await screen.findByRole("button", { name: "Override ads" })).toBeTruthy();
  });

  it("approves with a named person, their role and an optional comment", async () => {
    const mock = api();
    render(<App />);
    const form = await screen.findByRole("form", { name: "Approve Topology" });
    const button = within(form).getByRole("button", { name: /^Approve/ }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Sam" } });
    fireEvent.change(within(form).getByLabelText("Role"), { target: { value: "business" } });
    fireEvent.click(button);
    await waitFor(() => expect(mock.calls).toContain("POST /api/projects/p1/steps/topology/approve"));
    expect(mock.bodies.find((b) => b.call.includes("/approve"))?.body).toEqual({
      approver_name: "Sam",
      approver_role: "business",
      comment: null,
    });
    expect(await screen.findByText(/Approved\. The labels are fixed/)).toBeTruthy();
  });

  it("says to describe the journey first when there is none", async () => {
    api({ get: { status: 404, body: { ...errorExample(), code: "not_found", message: "no journey" } } });
    render(<App />);
    expect(await screen.findByText(/Describe the journey first/)).toBeTruthy();
  });

  it("still shows the table when the graph cannot be drawn", async () => {
    drawn.fail = "no canvas";
    api();
    render(<App />);
    expect(await screen.findByText(/The graph could not be drawn here \(no canvas\)/)).toBeTruthy();
    expect(screen.getByRole("table", { name: "Criticality ranking" })).toBeTruthy();
  });
});
