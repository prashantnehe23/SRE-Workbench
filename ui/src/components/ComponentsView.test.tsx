import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { parseRoute, routePath } from "../router";
import { errorExample, example, mockApi } from "../test-support/contract";

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

const COMPONENT = "component:checkout.call.payment.Charge";
const detailExample = () => example("getComponent") as Json;

/** The contract's component, plus a rule only a model proposed and nothing has verified. */
function detail(): Json {
  const d = detailExample();
  const rule = d.rules[0] as Json;
  const unverified: Json = structuredClone(rule);
  unverified.id = "rule:llm:checkout.call.payment.Charge.ffff0000";
  unverified.name = "Payment falls back to cash.";
  unverified.body.id = unverified.id;
  unverified.body.kind = "fallback";
  unverified.body.statement = "Payment falls back to cash.";
  unverified.body.envelope.status = "proposed";
  unverified.body.envelope.confidence = 0.6;
  unverified.body.envelope.evidence_ref = "evidence:ghost";
  d.rules.push(unverified);
  return d;
}

function api(opts: { evidenceExcerpt?: string | null; codeStatus?: string; put?: { status: number; body: unknown }; reject?: { status: number; body: unknown } } = {}) {
  let current = detail();
  return mockApi((url, method) => {
    const p = url.pathname;
    if (p === "/api/projects")
      return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false }] } };
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages) s.status = s.stage === "code" ? (opts.codeStatus ?? "awaiting_approval") : "pending";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/components") return { status: 200, body: example("listComponents") };
    if (p === `/api/projects/p1/components/${encodeURIComponent(COMPONENT)}`) return { status: 200, body: current };
    if (p.startsWith("/api/projects/p1/evidence/")) {
      const out = example("getEvidence") as Json;
      if (opts.evidenceExcerpt !== undefined) out.excerpt = opts.evidenceExcerpt;
      return { status: 200, body: out };
    }
    if (method === "PUT" && p.startsWith("/api/projects/p1/rules/")) {
      const out = opts.put ?? { status: 200, body: example("updateRule") };
      if (out.status === 200) {
        // The server now holds the edited rule.
        const edited = (out.body as Json).rule as Json;
        current = { ...current, rules: current.rules.map((r: Json) => (r.id === edited.id ? edited : r)) };
      }
      return out;
    }
    if (method === "POST" && p.endsWith("/reject")) {
      const out = opts.reject ?? { status: 200, body: example("rejectRule") };
      if (out.status === 200) {
        const id = decodeURIComponent(p.split("/rules/")[1]?.replace("/reject", "") ?? "");
        current = { ...current, rules: current.rules.filter((r: Json) => r.id !== id) };
      }
      return out;
    }
    return undefined;
  });
}

beforeEach(() => window.history.replaceState({}, "", "/projects/p1/stages/code"));
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

async function openComponent() {
  render(<App />);
  await screen.findByRole("region", { name: "Components" });
  fireEvent.click(await screen.findByRole("button", { name: "Charge" }));
  return screen.findByRole("region", { name: "Component Charge" });
}

describe("the component detail view", () => {
  it("lists the components from the API and shows the chosen one's rules, timeout and retries", async () => {
    const mock = api();
    const panel = await openComponent();
    expect(mock.calls).toContain("GET /api/projects/p1/components");
    const calls = within(panel).getByRole("list", { name: "Calls" });
    expect(calls.textContent).toMatch(/→ service:payment \(grpc, sync\): timeout 1 s, no retries/);
    const rules = within(panel).getByRole("list", { name: "Rules" });
    expect(rules.textContent).toContain("On timeout the request is aborted and an error is returned to the user.");
    // S13.10: the source as an evidence chip, the trust state as the shared label.
    expect(rules.querySelectorAll('.ev[data-source="llm"]').length).toBe(2);
    expect(within(rules).getByText("confidence 80%")).toBeTruthy();
    const verified = rules.querySelector('.trust[data-trust="verified"]');
    expect(verified?.querySelector(".trust-step.on")?.textContent).toBe("Verified");
  });

  it("opens the cited file and lines from the evidence link, reading them from the API", async () => {
    const mock = api();
    const panel = await openComponent();
    const link = within(panel).getAllByRole("link", { name: "src/checkout/main.go:520-524" })[0] as HTMLElement;
    expect(link.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(link);
    const code = await within(panel).findByLabelText("Cited code src/checkout/main.go:520-524");
    expect(code.textContent).toBe("resp, err := paymentClient.Charge(ctx, req)");
    expect(mock.calls).toContain("GET /api/projects/p1/evidence/evidence%3Arule%3Allm%3Acheckout.call.payment.Charge.1a2b3c4d");
    fireEvent.click(link);
    expect(within(panel).queryByLabelText(/Cited code/)).toBeNull();
  });

  it("says so when the source is not available instead of showing nothing", async () => {
    api({ evidenceExcerpt: null });
    const panel = await openComponent();
    fireEvent.click(within(panel).getAllByRole("link", { name: "src/checkout/main.go:520-524" })[0] as HTMLElement);
    const code = await within(panel).findByLabelText(/Cited code/);
    expect(code.textContent).toMatch(/no repository is registered/);
  });

  it("shows a rule that did not verify as unverified, with a notice, not hidden", async () => {
    api();
    const panel = await openComponent();
    const item = within(panel).getByText("Payment falls back to cash.").closest("li") as HTMLElement;
    expect(item.getAttribute("data-trust")).toBe("proposed");
    expect(item.querySelector('.trust[data-trust="proposed"] .trust-step.on')?.textContent).toBe("Proposed");
    expect(within(item).getByText(/Not verified: nothing has confirmed/)).toBeTruthy();
    expect(within(item).getByText("no evidence recorded")).toBeTruthy();
  });

  it("edits a rule: sends the person's wording and name, then shows the verified result", async () => {
    const mock = api();
    const panel = await openComponent();
    const first = within(panel).getAllByRole("button", { name: "Edit" })[0] as HTMLElement;
    fireEvent.click(first);
    const form = await within(panel).findByRole("form", { name: /Edit rule/ });
    fireEvent.change(within(form).getByLabelText("What the rule says"), { target: { value: "The shopper sees an error." } });
    fireEvent.change(within(form).getByLabelText("Kind"), { target: { value: "fallback" } });
    expect((within(form).getByRole("button", { name: "Save my wording" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Alex Rivera" } });
    fireEvent.click(within(form).getByRole("button", { name: "Save my wording" }));
    await screen.findByText("Saved and verified against the code.");
    const sent = mock.bodies.find((b) => b.call.startsWith("PUT /api/projects/p1/rules/"));
    expect(sent?.body).toEqual({ editor_name: "Alex Rivera", kind: "fallback", statement: "The shopper sees an error." });
    // The detail was loaded again.
    expect(mock.calls.filter((c) => c.startsWith("GET /api/projects/p1/components/")).length).toBe(2);
  });

  it("says when an edit could not be verified", async () => {
    const body = example("updateRule") as Json;
    body.unverified_reason = "evidence node does not exist";
    body.rule.body.envelope.status = "proposed";
    body.rule.body.envelope.source = "human";
    api({ put: { status: 200, body } });
    const panel = await openComponent();
    fireEvent.click(within(panel).getAllByRole("button", { name: "Edit" })[0] as HTMLElement);
    const form = await within(panel).findByRole("form", { name: /Edit rule/ });
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Alex" } });
    fireEvent.click(within(form).getByRole("button", { name: "Save my wording" }));
    await screen.findByText(/not verified: evidence node does not exist/);
  });

  it("rejects a rule with a reason and removes it from the list", async () => {
    const mock = api();
    const panel = await openComponent();
    const ghost = within(panel).getByText("Payment falls back to cash.").closest("li") as HTMLElement;
    fireEvent.click(within(ghost).getByRole("button", { name: "Reject" }));
    const form = within(ghost).getByRole("form", { name: /Reject rule/ });
    fireEvent.change(within(form).getByLabelText("Why (optional)"), { target: { value: "Not in the code." } });
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Alex" } });
    fireEvent.click(within(form).getByRole("button", { name: "Reject this rule" }));
    await waitFor(() => expect(screen.queryByText("Payment falls back to cash.")).toBeNull());
    const sent = mock.bodies.find((b) => b.call.endsWith("/reject"));
    expect(sent?.body).toEqual({ editor_name: "Alex", reason: "Not in the code." });
  });

  it("shows the server's error when a change is refused, and keeps the form", async () => {
    api({ put: { status: 409, body: { ...errorExample(), code: "conflict", message: "the code stage is approved" } } });
    const panel = await openComponent();
    fireEvent.click(within(panel).getAllByRole("button", { name: "Edit" })[0] as HTMLElement);
    const form = await within(panel).findByRole("form", { name: /Edit rule/ });
    fireEvent.change(within(form).getByLabelText("Your name"), { target: { value: "Alex" } });
    fireEvent.click(within(form).getByRole("button", { name: "Save my wording" }));
    const alert = await within(form).findByRole("alert");
    expect(alert.textContent).toContain("conflict: the code stage is approved");
    expect(within(panel).getByRole("form", { name: /Edit rule/ })).toBeTruthy();
  });

  it("offers no editing unless the code stage is awaiting approval, and says why", async () => {
    api({ codeStatus: "approved" });
    const panel = await openComponent();
    expect(within(panel).queryByRole("button", { name: "Edit" })).toBeNull();
    expect(within(panel).queryByRole("button", { name: "Reject" })).toBeNull();
    expect(within(panel).getByText(/only while the Code stage is awaiting approval/)).toBeTruthy();
  });

  it("keeps the open component in the URL so a reload shows it", async () => {
    api();
    await openComponent();
    expect(window.location.pathname).toBe(`/projects/p1/stages/code/components/${encodeURIComponent(COMPONENT)}`);
    expect(parseRoute(window.location.pathname)).toEqual({ projectId: "p1", stage: "code", component: COMPONENT });
    cleanup();
    render(<App />);
    await screen.findByRole("region", { name: "Component Charge" });
  });
});

describe("routes", () => {
  it("round-trips a component path and ignores components outside the code stage", () => {
    const route = { projectId: "p1", stage: "code" as const, component: "component:a.b" };
    expect(parseRoute(routePath(route))).toEqual(route);
    expect(parseRoute("/projects/p1/stages/topology/components/x").component).toBeNull();
  });
});
