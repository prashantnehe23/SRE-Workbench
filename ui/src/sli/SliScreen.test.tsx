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
import { errorExample, example, gatesFor, mockApi } from "../test-support/contract";

const drawn: { elements: unknown[][]; fail: string | null } = {
  elements: [],
  fail: null,
};
vi.mock("../topology/graph", () => ({
  drawGraph: (_el: HTMLElement, elements: unknown[]) => {
    if (drawn.fail) throw new Error(drawn.fail);
    drawn.elements.push(elements);
    return { destroy: () => undefined, select: () => undefined, cy: {} };
  },
}));

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

/** The contract's SLI card, three times: a boundary latency SLI, a boundary availability SLI and a
 *  component SLI that cannot be computed yet. */
function cards(): Json[] {
  const base = (example("listSlis") as Json).slis[0] as Json;
  const make = (
    id: string,
    name: string,
    scope: string,
    tenet: string,
    latency: boolean,
  ): Json => {
    const c: Json = structuredClone(base);
    c.sli.id = id;
    c.sli.name = name;
    c.sli.scope = scope;
    c.sli.tenet = tenet;
    c.sli.envelope.source = "llm";
    c.sli.envelope.status = "proposed";
    c.sli.threshold = latency ? { value: 300, unit: "ms" } : null;
    c.sli.valid.description = "payment requests received by checkout";
    c.sli.good.description = latency
      ? "were answered"
      : "did not end in an error";
    c.position = {
      service: "checkout",
      component: "Charge",
      calls: ["payment"],
      called_by: ["frontend"],
    };
    c.failure_modes = [
      "failure_mode:checkout.call.payment.Charge.sync_call.timeout",
    ];
    c.instrumentation = {
      existing: true,
      existing_spans: ["oteldemo.PaymentService/Charge"],
      to_add: [],
    };
    return c;
  };
  const a = make(
    "sli:boundary.a.availability",
    "Checkout availability",
    "boundary",
    "availability",
    false,
  );
  const b = make(
    "sli:boundary.a.latency",
    "Checkout latency",
    "boundary",
    "latency",
    true,
  );
  const c = make(
    "sli:component.p.availability",
    "Payment availability",
    "component",
    "availability",
    false,
  );
  c.instrumentation = {
    existing: false,
    existing_spans: [],
    to_add: [
      {
        kind: "attribute",
        name: "payment.status",
        where: "Charge (src/checkout/main.go:581)",
        note: "The spans carry no such attribute.",
      },
    ],
  };
  return [a, b, c];
}

function api(
  opts: { status?: string; start?: { status: number; body: unknown } } = {},
) {
  const current = cards();
  let status = opts.status ?? "awaiting_approval";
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
              contains_synthetic_data: false,
            },
          ],
        },
      };
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages)
        s.status = s.stage === "sli" ? status : "approved";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/slis" && method === "GET")
      return { status: 200, body: { slis: current } };
    if (p.startsWith("/api/projects/p1/slis/") && method === "PATCH") {
      const id = decodeURIComponent(p.split("/slis/")[1] as string);
      const card = current.find((c) => c.sli.id === id) as Json;
      return { status: 200, body: card };
    }
    if (p === "/api/projects/p1/stages/sli/start" && method === "POST") {
      if (opts.start && opts.start.status !== 202) return opts.start;
      status = "awaiting_approval";
      return {
        status: 202,
        body: {
          stage: "sli",
          run_id: "r",
          status,
          failure_reason: null,
          updated_at: 1,
        },
      };
    }
    if (p === "/api/projects/p1/steps" && method === "GET") return { status: 200, body: gatesFor("sli", status === "approved") };
    if (p === "/api/projects/p1/steps/sli/approve" && method === "POST") {
      status = "approved";
      return { status: 200, body: (gatesFor("sli", true).steps as Record<string, unknown>[]).find((g) => g.step === "sli") };
    }
    return undefined;
  });
}

beforeEach(() => {
  drawn.elements = [];
  drawn.fail = null;
  window.history.replaceState({}, "", "/projects/p1/stages/sli");
});
afterEach(cleanup);

describe("SLI review screen", () => {
  it("shows a card per SLI with its definition in plain language and where it sits", async () => {
    api();
    render(<App />);
    const latency = await screen.findByRole("article", {
      name: "Checkout latency",
    });
    expect(
      within(latency).getByText(
        /The share of payment requests received by checkout that were answered, within 300 ms\./,
      ),
    ).toBeTruthy();
    expect(
      within(latency).getByText(
        /Measured at Charge in the checkout service, which calls payment\./,
      ),
    ).toBeTruthy();
    expect(
      within(latency).getByText(
        /Would reveal: checkout\.call\.payment\.Charge\.sync_call\.timeout/,
      ),
    ).toBeTruthy();
    expect(
      within(latency).getByText("boundary: where the user meets the system"),
    ).toBeTruthy();
    expect(latency.querySelector('.ev[data-source="llm"]')).not.toBeNull();
    expect(
      within(latency).getByText(
        /Can be computed from spans already in the store: “oteldemo\.PaymentService\/Charge”/,
      ),
    ).toBeTruthy();
    // Boundary cards come before component cards.
    const names = screen
      .getAllByRole("article")
      .map((a) => a.getAttribute("aria-label"));
    expect(names).toEqual([
      "Checkout availability",
      "Checkout latency",
      "Payment availability",
    ]);
  });

  it("says what telemetry is missing and where to add it", async () => {
    api();
    render(<App />);
    const card = await screen.findByRole("article", {
      name: "Payment availability",
    });
    expect(within(card).getByText(/Cannot be computed yet/)).toBeTruthy();
    const list = within(card).getByRole("list", { name: "To add" });
    expect(within(list).getByText("payment.status")).toBeTruthy();
    expect(
      within(list).getByText(/Charge \(src\/checkout\/main\.go:581\)/),
    ).toBeTruthy();
  });

  it("edits an SLI with the person's name and sends the changed fields", async () => {
    const mock = api();
    render(<App />);
    fireEvent.click(
      await screen.findByRole("button", { name: "Edit Checkout latency" }),
    );
    const form = screen.getByRole("form", { name: "Edit Checkout latency" });
    const save = within(form).getByRole("button", {
      name: "Save Checkout latency",
    }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Name"), {
      target: { value: "Checkout is quick" },
    });
    fireEvent.change(within(form).getByLabelText("Threshold"), {
      target: { value: "800" },
    });
    fireEvent.change(within(form).getByLabelText("Your name"), {
      target: { value: "Alex" },
    });
    fireEvent.click(save);
    await waitFor(() =>
      expect(mock.calls).toContain(
        "PATCH /api/projects/p1/slis/sli%3Aboundary.a.latency",
      ),
    );
    expect(
      mock.bodies.find((b) => b.call.startsWith("PATCH"))?.body,
    ).toMatchObject({
      actor: "Alex",
      name: "Checkout is quick",
      threshold: { value: 800, unit: "ms" },
    });
  });

  it("draws where each SLI is measured: who calls the service, the component, what it calls", async () => {
    api();
    render(<App />);
    await screen.findByRole("button", { name: "Drop Payment availability" });
    expect(
      (await screen.findAllByRole("img", { name: /Where .* is measured/ }))
        .length,
    ).toBe(3);
    // The shared service map (S13.4) is drawn too; the first card's own drawing is the one with the
    // measured component.
    const card = drawn.elements.find((els) =>
      (els as { classes?: string }[]).some((e) => e.classes === "measured"),
    ) as unknown[];
    const labels = (card as { data: { label?: string } }[])
      .map((e) => e.data.label)
      .filter(Boolean);
    expect(labels).toEqual(["Charge (checkout)", "frontend", "payment"]);
    const here = (card as { classes?: string }[]).filter(
      (e) => e.classes === "measured",
    );
    expect(here).toHaveLength(1);
  });

  it("keeps the sentence when the drawing cannot be made", async () => {
    drawn.fail = "no canvas";
    api();
    render(<App />);
    expect(
      (
        await screen.findAllByText(
          /Measured at Charge in the checkout service, which calls payment/,
        )
      ).length,
    ).toBeGreaterThan(0);
    await waitFor(() =>
      expect(
        screen.queryAllByRole("img", { name: /Where .* is measured/ }),
      ).toHaveLength(0),
    );
  });

  it("drops an SLI only after the person confirms with their name", async () => {
    const mock = api();
    render(<App />);
    fireEvent.click(
      await screen.findByRole("button", { name: "Drop Payment availability" }),
    );
    const form = screen.getByRole("form", {
      name: "Drop Payment availability",
    });
    const confirm = within(form).getByRole("button", {
      name: "Confirm drop of Payment availability",
    }) as HTMLButtonElement;
    expect(confirm.disabled).toBe(true);
    expect(mock.calls.filter((c) => c.startsWith("PATCH"))).toHaveLength(0);
    fireEvent.change(within(form).getByLabelText("Your name"), {
      target: { value: "Alex" },
    });
    expect(confirm.disabled).toBe(true); // a name alone is not enough: the reason is required too
    fireEvent.change(within(form).getByLabelText("Why it is being dropped"), {
      target: { value: "Too!" },
    });
    expect(confirm.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Why it is being dropped"), {
      target: { value: "The team will not use it" },
    });
    fireEvent.click(confirm);
    await waitFor(() =>
      expect(mock.calls.some((c) => c.startsWith("PATCH"))).toBe(true),
    );
    expect(mock.bodies.find((b) => b.call.startsWith("PATCH"))?.body).toEqual({
      actor: "Alex",
      dropped: true,
      reason: "The team will not use it",
    });
  });

  it("shows the server's reason when an edit is refused", async () => {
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
                contains_synthetic_data: false,
              },
            ],
          },
        };
      if (p === "/api/projects/p1/stages") {
        const list = example("listStages") as { stages: Json[] };
        for (const s of list.stages)
          s.status = s.stage === "sli" ? "awaiting_approval" : "approved";
        return { status: 200, body: list };
      }
      if (p === "/api/projects/p1/slis" && method === "GET")
        return { status: 200, body: { slis: cards() } };
      if (method === "PATCH")
        return {
          status: 400,
          body: {
            ...errorExample(),
            code: "invalid_request",
            message: "an SLI is the ratio of good events to valid events",
          },
        };
      return undefined;
    });
    render(<App />);
    fireEvent.click(
      await screen.findByRole("button", { name: "Edit Checkout availability" }),
    );
    const form = screen.getByRole("form", {
      name: "Edit Checkout availability",
    });
    fireEvent.change(within(form).getByLabelText("Your name"), {
      target: { value: "Alex" },
    });
    fireEvent.click(
      within(form).getByRole("button", { name: "Save Checkout availability" }),
    );
    expect((await screen.findByRole("alert")).textContent).toContain(
      "ratio of good events to valid events",
    );
  });

  it("offers no editing once approved", async () => {
    api({ status: "approved" });
    render(<App />);
    await screen.findByRole("article", { name: "Checkout latency" });
    expect(screen.queryByRole("button", { name: /^Edit / })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Drop / })).toBeNull();
    expect(screen.getByText(/the SLIs the team commits to/)).toBeTruthy();
  });

  it("approves with a named person, a role and a comment", async () => {
    const mock = api();
    render(<App />);
    const form = await screen.findByRole("form", { name: "Approve SLIs" });
    const button = within(form).getByRole("button", { name: "Approve SLIs" }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    fireEvent.change(within(form).getByLabelText("Your name"), {
      target: { value: "Sam" },
    });
    fireEvent.change(within(form).getByLabelText("Comment (optional)"), {
      target: { value: "Drop the third" },
    });
    fireEvent.click(button);
    await waitFor(() =>
      expect(mock.calls).toContain("POST /api/projects/p1/steps/sli/approve"),
    );
    expect(mock.bodies.find((b) => b.call.includes("/approve"))?.body).toEqual({
      approver_name: "Sam",
      approver_role: "sre",
      comment: "Drop the third",
    });
  });

  it("runs the stage when it has not run and says what is missing when it cannot", async () => {
    api({
      status: "pending",
      start: {
        status: 503,
        body: {
          ...errorExample(),
          code: "model_not_configured",
          message: "set OPENAI_API_KEY",
        },
      },
    });
    render(<App />);
    fireEvent.click(
      await screen.findByRole("button", { name: "Propose SLIs" }),
    );
    expect((await screen.findByRole("alert")).textContent).toContain(
      "OPENAI_API_KEY",
    );
  });
});
