// S13.10: every screen that shows a fact draws it with the shared trust language. Each fact type is
// rendered on its real screen, through the real App and routes, in each of the four trust states, from
// the contract's own examples with only the state changed. The fact's frame must carry the state and
// hold the shared trust label.
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { parse } from "yaml";
import contractText from "../../../api/openapi.yaml?raw";
import App from "../App";
import { example, mockApi } from "../test-support/contract";
import { topology } from "../test-support/topology";
import { TRUST_TEXT } from "./Trust";
import type { TrustStatus } from "./Trust";

vi.mock("../topology/graph", () => ({
  drawGraph: () => ({ destroy: () => undefined, select: () => undefined, cy: {} }),
}));

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

const STATES: TrustStatus[] = ["proposed", "verified", "approved", "rejected"];

/** Every GET operation of the contract, as a path pattern and its operation id. */
const GETS: { re: RegExp; op: string }[] = (() => {
  const doc = parse(contractText) as Json;
  const out: { re: RegExp; op: string }[] = [];
  for (const [path, item] of Object.entries(doc.paths as Json)) {
    const get = (item as Json).get as Json | undefined;
    if (!get?.operationId) continue;
    const re = new RegExp(`^${path.replace(/\{[^}]+\}/g, "[^/]+")}$`);
    out.push({ re, op: get.operationId as string });
  }
  return out;
})();

interface FactCase {
  /** What the fact is, for the test name. */
  name: string;
  /** The screen it is shown on. */
  route: string;
  /** The operation that serves it, and where its envelope and id sit in the answer. */
  op: string;
  envelope: (body: Json) => Json;
  id: (body: Json) => string;
  /** The answer to serve, when the contract's example lacks the fact (default: the example). */
  make?: () => Json;
  /** Other answers the screen needs, by operation id (default: the contract's examples). */
  others?: Record<string, () => Json>;
  /** Where on the screen to look, when the same fact is shown in more than one place. */
  scope?: string;
  /** Anything a person does to bring the fact on screen. */
  open?: () => Promise<void>;
}

/** The first call between services in a topology answer. */
const callEdge = (b: Json): Json => (b.edges as Json[]).find((e) => e.kind === "CALLS") as Json;

const CODE = "component:checkout.call.payment.Charge";

const CASES: FactCase[] = [
  { name: "journey", route: "/projects/p1/stages/journey", op: "getJourney", envelope: (b) => b.journey.envelope, id: (b) => b.journey.id },
  { name: "journey step", route: "/projects/p1/stages/journey", op: "getJourney", envelope: (b) => b.steps[0].envelope, id: (b) => b.steps[0].id },
  { name: "service (topology)", route: "/projects/p1/stages/topology", op: "getTopology", envelope: (b) => b.nodes[0].body.envelope, id: (b) => b.nodes[0].id },
  { name: "call (topology)", route: "/projects/p1/stages/topology", op: "getTopology", make: () => structuredClone(topology()) as Json, envelope: (b) => callEdge(b).body.envelope, id: (b) => callEdge(b).id },
  { name: "component", scope: 'aside[aria-label="Component detail"]', route: `/projects/p1/stages/code/components/${encodeURIComponent(CODE)}`, op: "getComponent", envelope: (b) => b.component.body.envelope, id: (b) => b.component.id },
  { name: "call (code)", scope: 'aside[aria-label="Component detail"]', route: `/projects/p1/stages/code/components/${encodeURIComponent(CODE)}`, op: "getComponent", envelope: (b) => b.calls[0].body.envelope, id: (b) => b.calls[0].id },
  { name: "rule", scope: 'aside[aria-label="Component detail"]', route: `/projects/p1/stages/code/components/${encodeURIComponent(CODE)}`, op: "getComponent", envelope: (b) => b.rules[0].body.envelope, id: (b) => b.rules[0].id },
  { name: "component (list)", scope: 'ul[aria-label="Component list"]', route: "/projects/p1/stages/code", op: "listComponents", envelope: (b) => b.components[0].body.envelope, id: (b) => b.components[0].id },
  { name: "journey step (service view)", scope: 'ol[aria-label="Journey steps"]', route: "/projects/p1/stages/service_view", op: "getServiceView", envelope: (b) => b.steps[0].envelope, id: (b) => b.steps[0].id },
  { name: "journey step (dashboard)", scope: 'section[aria-label="Journey"]', route: "/projects/p1/stages/dashboard", op: "getDashboard", envelope: (b) => b.journey.steps[0].envelope, id: (b) => b.journey.steps[0].id },
  { name: "service (service view)", route: "/projects/p1/stages/service_view", op: "getServiceView", envelope: (b) => b.services[0].service.body.envelope, id: (b) => b.services[0].service.id },
  {
    name: "criticality override",
    route: "/projects/p1/stages/service_view",
    op: "getServiceView",
    make: () => {
      const b = example("getServiceView") as Json;
      const s = b.services[0];
      s.overridden = true;
      s.label_override = {
        id: `override:${s.service.id}`,
        label: "critical",
        computed_label: s.computed_label,
        reason: "Payment failures lose orders.",
        actor: "Alex Rivera",
        score_at_decision: s.score,
        envelope: { ...s.service.body.envelope, source: "human", stage: "service_view" },
      };
      return b;
    },
    envelope: (b) => b.services[0].label_override.envelope,
    id: (b) => b.services[0].label_override.id,
  },
  { name: "failure mode", route: "/projects/p1/stages/fmea", op: "getFmea", envelope: (b) => b.rows[0].failure_mode.body.envelope, id: (b) => b.rows[0].failure_mode.id },
  { name: "SLI", route: "/projects/p1/stages/sli", op: "listSlis", envelope: (b) => b.slis[0].sli.envelope, id: (b) => b.slis[0].sli.id },
  {
    name: "SLO (agreement)",
    route: "/projects/p1/stages/slo",
    op: "listSlos",
    others: {
      listSlis: () => {
        const b = example("listSlis") as Json;
        b.slis[0].sli.envelope.status = "approved";
        return b;
      },
    },
    envelope: (b) => b.slos[0].slo.envelope,
    id: (b) => b.slos[0].slo.id,
  },
  {
    name: "failure mode (dashboard trail)",
    route: "/projects/p1/stages/dashboard",
    op: "getEvidenceTrail",
    envelope: (b) => b.failure_modes[0].body.envelope,
    id: (b) => b.failure_modes[0].id,
    open: openTrail,
  },
  {
    name: "SLI (dashboard trail)",
    route: "/projects/p1/stages/dashboard",
    op: "getEvidenceTrail",
    envelope: (b) => b.sli.body.envelope,
    id: (b) => b.sli.id,
    open: openTrail,
  },
  {
    name: "evidence (dashboard trail)",
    route: "/projects/p1/stages/dashboard",
    op: "getEvidenceTrail",
    envelope: (b) => b.evidence[0].body.envelope,
    id: (b) => b.evidence[0].id,
    open: openTrail,
  },
  {
    name: "SLO (dashboard trail)",
    route: "/projects/p1/stages/dashboard",
    op: "getEvidenceTrail",
    make: () => {
      const b = example("getEvidenceTrail") as Json;
      const slo = (example("listSlos") as Json).slos[0].slo as Json;
      b.slo = { kind: "slo", id: slo.id, name: slo.name, body: slo };
      return b;
    },
    envelope: (b) => b.slo.body.envelope,
    id: (b) => b.slo.id,
    open: openTrail,
  },
];

async function openTrail(): Promise<void> {
  const where = await screen.findByRole("region", { name: "Where we measure" });
  const [marker] = within(where).getAllByRole("button");
  if (!marker) throw new Error("no marker to open the trail");
  fireEvent.click(marker);
}

function serve(c: FactCase, status: TrustStatus) {
  const body = c.make ? c.make() : example(c.op);
  c.envelope(body).status = status;
  return {
    id: c.id(body),
    source: c.envelope(body).source as string,
    api: mockApi((url, method) => {
      const p = url.pathname;
      if (method !== "GET") return undefined;
      if (p === "/api/projects")
        return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false }] } };
      if (p === "/api/projects/p1/stages") {
        const list = example("listStages") as { stages: Json[] };
        for (const s of list.stages) s.status = "approved";
        return { status: 200, body: list };
      }
      const match = GETS.find((g) => g.re.test(p));
      if (!match) return undefined;
      const other = c.others?.[match.op];
      return { status: 200, body: match.op === c.op ? body : other ? other() : example(match.op) };
    }),
  };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.history.pushState({}, "", "/");
});

describe("every fact on every screen carries the shared trust language", () => {
  for (const c of CASES) {
    it.each(STATES)(`${c.name}: %s`, async (status) => {
      const { id, source } = serve(c, status);
      window.history.pushState({}, "", c.route);
      render(<App />);
      if (c.open) await c.open();
      const frame = await waitFor(() => {
        const root = c.scope ? document.querySelector(c.scope) : document;
        const el = root?.querySelector(`[data-fact-id="${CSS.escape(id)}"]`);
        if (!el) throw new Error(`no fact frame for ${id}`);
        return el;
      });
      expect(frame.getAttribute("data-trust")).toBe(status);
      expect(frame.classList.contains("fact")).toBe(true);
      const badge = frame.querySelector(`.trust[data-trust="${status}"]`);
      expect(badge, "the shared trust label").not.toBeNull();
      expect(badge?.querySelector(".trust-step.on")?.textContent).toBe(TRUST_TEXT[status].label);
      // The shared evidence component, showing the fact's own source.
      expect(frame.querySelector(`.ev[data-source="${source}"]`), "the shared evidence chip").not.toBeNull();
    });
  }
});

describe("computed values are labelled and never styled as a model's", () => {
  it("labels every figure on an SLO option card as computed", async () => {
    const options = example("getSloOptions") as Json;
    mockApi((url, method) => {
      const p = url.pathname;
      if (method !== "GET") return undefined;
      if (p === "/api/projects")
        return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: true }] } };
      if (p === "/api/projects/p1/stages") {
        const list = example("listStages") as { stages: Json[] };
        for (const s of list.stages) s.status = "approved";
        return { status: 200, body: list };
      }
      if (p === "/api/projects/p1/slis") {
        const b = example("listSlis") as Json;
        b.slis[0].sli.envelope.status = "approved";
        b.slis[0].sli.id = options.sli_id;
        return { status: 200, body: b };
      }
      if (p === "/api/projects/p1/slos") return { status: 200, body: { slos: [] } };
      const match = GETS.find((g) => g.re.test(p));
      return match ? { status: 200, body: match.op === "getSloOptions" ? options : example(match.op) } : undefined;
    });
    window.history.pushState({}, "", "/projects/p1/stages/slo");
    render(<App />);
    const first = options.options[0] as Json;
    const card = await screen.findByRole("article", { name: new RegExp(first.name as string, "i") });
    expect(card.querySelector(".computed-note")).not.toBeNull();
    const computed = [...card.querySelectorAll(".computed")].map((e) => e.textContent ?? "");
    // The target, the budget in events and minutes, and the share of budget the baseline used.
    expect(computed.length, computed.join(" | ")).toBeGreaterThanOrEqual(first.baseline_outcome.budget_consumed_ratio === null ? 3 : 4);
    expect(computed.some((t) => t.includes(String(first.budget_events ?? "no")))).toBe(true);
    for (const el of card.querySelectorAll(".computed")) {
      expect(el.closest("[data-trust]")).toBeNull();
    }
  });
});
