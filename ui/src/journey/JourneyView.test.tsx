import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../App";
import { errorExample, example, mockApi } from "../test-support/contract";

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

function view(): Json {
  const v = example("getJourney") as Json;
  v.steps = [1, 2].map((n) => ({
    ...(example("getJourney") as Json).steps[0],
    id: `step:journey:p1:${n}`,
    position: n,
    name: n === 1 ? "Review cart" : "Pay",
    envelope: { ...((example("getJourney") as Json).steps[0] as Json).envelope, source: "llm", status: "proposed" },
  }));
  return v;
}

function api(opts: { journey?: boolean; stageStatus?: string; put?: { status: number; body: unknown } } = {}) {
  let described = opts.journey ?? true;
  let current = view();
  return mockApi((url, method) => {
    const p = url.pathname;
    if (p === "/api/projects")
      return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false }] } };
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages) s.status = s.stage === "journey" ? (opts.stageStatus ?? "awaiting_approval") : "pending";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/journey" && method === "GET")
      return described ? { status: 200, body: current } : { status: 404, body: { ...errorExample(), code: "not_found" } };
    if (p === "/api/projects/p1/journey" && method === "PUT") {
      const out = opts.put ?? { status: 200, body: current };
      if (out.status === 200) described = true;
      return out;
    }
    if (p === "/api/projects/p1/journey/steps/2" && method === "PATCH") {
      current = structuredClone(current);
      const step = (current.steps as Json[])[1] as Json;
      step.name = "Pay by card";
      step.envelope.source = "human";
      return { status: 200, body: step };
    }
    return undefined;
  });
}

beforeEach(() => window.history.replaceState({}, "", "/projects/p1/stages/journey"));
afterEach(cleanup);

describe("journey screen", () => {
  it("shows the proposed steps with who wrote them", async () => {
    api();
    render(<App />);
    const steps = await screen.findByRole("list", { name: "Steps" });
    expect(within(steps).getAllByRole("listitem")).toHaveLength(2);
    expect(steps.querySelectorAll('.ev[data-source="llm"]')).toHaveLength(2);
    expect(within(steps).getByText("1. Review cart")).toBeTruthy();
  });

  it("takes the five parts of the form and sends them", async () => {
    const mock = api({ journey: false });
    render(<App />);
    expect(await screen.findByText(/No journey yet/)).toBeTruthy();
    const submit = screen.getByRole("button", { name: "Propose steps" }) as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Checkout" } });
    fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "data_pipeline" } });
    fireEvent.change(screen.getByLabelText("Description"), { target: { value: "Shopper pays" } });
    fireEvent.change(screen.getByLabelText("Business impact"), { target: { value: "Lost orders" } });
    fireEvent.change(screen.getByLabelText("Entry point"), { target: { value: "frontend POST /x" } });
    fireEvent.click(submit);
    await waitFor(() => expect(mock.calls).toContain("PUT /api/projects/p1/journey"));
    expect(mock.bodies.find((b) => b.call === "PUT /api/projects/p1/journey")?.body).toEqual({
      name: "Checkout",
      kind: "data_pipeline",
      description: "Shopper pays",
      business_impact: "Lost orders",
      entry_point: "frontend POST /x",
    });
    expect(await screen.findByRole("list", { name: "Steps" })).toBeTruthy();
  });

  it("says what is wrong when the server has no model", async () => {
    api({
      journey: false,
      put: { status: 503, body: { ...errorExample(), code: "model_not_configured", message: "set OPENAI_API_KEY" } },
    });
    render(<App />);
    await screen.findByText(/No journey yet/);
    for (const [label, value] of [["Name", "a"], ["Description", "b"], ["Entry point", "c"]] as const)
      fireEvent.change(screen.getByLabelText(label), { target: { value } });
    fireEvent.click(screen.getByRole("button", { name: "Propose steps" }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("model_not_configured");
    expect(alert.textContent).toContain("OPENAI_API_KEY");
  });

  it("lets a person edit a step while the stage awaits approval, and it becomes theirs", async () => {
    const mock = api();
    render(<App />);
    await screen.findByRole("list", { name: "Steps" });
    fireEvent.click(await screen.findByRole("button", { name: "Edit step 2" }));
    fireEvent.change(screen.getByLabelText("Step name"), { target: { value: "Pay by card" } });
    fireEvent.change(screen.getByLabelText("Your name"), { target: { value: "Alex" } });
    fireEvent.click(screen.getByRole("button", { name: "Save step" }));
    await waitFor(() => expect(mock.calls).toContain("PATCH /api/projects/p1/journey/steps/2"));
    expect(mock.bodies.find((b) => b.call.startsWith("PATCH"))?.body).toMatchObject({ name: "Pay by card", actor: "Alex" });
    expect(await screen.findByText("2. Pay by card")).toBeTruthy();
    const edited = (await screen.findByText("2. Pay by card")).closest("li") as HTMLElement;
    expect(edited.querySelector('.ev[data-source="human"]')).not.toBeNull();
  });

  it("offers no editing once the stage is approved", async () => {
    api({ stageStatus: "approved" });
    render(<App />);
    await screen.findByRole("list", { name: "Steps" });
    expect(screen.queryByRole("button", { name: /Edit step/ })).toBeNull();
  });
});

describe("new project", () => {
  it("creates a project and opens its journey", async () => {
    window.history.replaceState({}, "", "/");
    const mock = mockApi((url, method) => {
      if (url.pathname === "/api/projects" && method === "GET") return { status: 200, body: { projects: [] } };
      if (url.pathname === "/api/projects" && method === "POST")
        return { status: 201, body: { id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false } };
      if (url.pathname.endsWith("/stages")) return { status: 200, body: example("listStages") };
      if (url.pathname.endsWith("/journey")) return { status: 404, body: { ...errorExample(), code: "not_found" } };
      return undefined;
    });
    render(<App />);
    fireEvent.change(await screen.findByLabelText("New project name"), { target: { value: "Demo" } });
    fireEvent.click(screen.getByRole("button", { name: "Create project" }));
    await waitFor(() => expect(mock.calls).toContain("POST /api/projects"));
    expect(mock.bodies.find((b) => b.call === "POST /api/projects")?.body).toEqual({ name: "Demo" });
    await waitFor(() => expect(window.location.pathname).toBe("/projects/p1/stages/journey"));
  });
});
