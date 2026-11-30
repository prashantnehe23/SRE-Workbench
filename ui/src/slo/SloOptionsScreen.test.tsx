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
    make("sli:b.avail", "Checkout availability", "approved"),
    make("sli:c.drafted", "A drafted SLI", "proposed"),
  ];
}

function options(over: Json = {}): Json {
  return {
    ...(example("getSloOptions") as Json),
    sli_id: "sli:a.latency",
    ...over,
  };
}

/** An SLO already agreed for `sli:a.latency`, as the contract describes it. */
function agreed(over: Json = {}): Json {
  const base = (example("listSlos") as Json).slos[0] as Json;
  return {
    ...base,
    sli_id: "sli:a.latency",
    slo: {
      ...base.slo,
      id: "slo:a.latency",
      name: "Checkout latency",
      target: 0.99,
    },
    approvals: [
      { name: "Alex Rivera", role: "sre", at: 1764345600000 },
      { name: "Sam Okafor", role: "business", at: 1764345600000 },
    ],
    origin: "synthetic",
    ...over,
  };
}

function api(
  answer: (sliId: string) => { status: number; body: unknown },
  opts: {
    extra?: (
      url: URL,
      method: string,
    ) => { status: number; body: unknown } | undefined;
    agreements?: Json[];
    create?: { status: number; body: unknown };
  } = {},
) {
  let made = opts.agreements ?? [];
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
    if (p === "/api/projects/p1/stages") {
      const list = example("listStages") as { stages: Json[] };
      for (const s of list.stages) s.status = "approved";
      return { status: 200, body: list };
    }
    if (p === "/api/projects/p1/slis" && method === "GET")
      return { status: 200, body: { slis: slis() } };
    const more = opts.extra?.(url, method);
    if (more) return more;
    if (p === "/api/projects/p1/slos" && method === "GET")
      return { status: 200, body: { slos: made } };
    if (p === "/api/projects/p1/slos" && method === "POST") {
      if (opts.create && opts.create.status !== 201) return opts.create;
      made = [agreed()];
      return { status: 201, body: made[0] };
    }
    const m = p.match(/^\/api\/projects\/p1\/slis\/(.+)\/slo-options$/);
    if (m && method === "GET")
      return answer(decodeURIComponent(m[1] as string));
    return undefined;
  });
}

beforeEach(() =>
  window.history.replaceState({}, "", "/projects/p1/stages/slo"),
);
afterEach(cleanup);

describe("SLO options screen", () => {
  it("offers only approved SLIs and shows their three options with the budget and what the baseline would have done", async () => {
    const mock = api((id) => ({ status: 200, body: options({ sli_id: id }) }));
    render(<App />);
    const choice = (await screen.findByLabelText("SLI")) as HTMLSelectElement;
    expect([...choice.options].map((o) => o.text)).toEqual([
      "Checkout latency",
      "Checkout availability",
    ]);
    const cards = await screen.findAllByRole("article");
    expect(cards.map((c) => c.getAttribute("aria-label"))).toEqual([
      "Cautious",
      "Balanced",
      "Ambitious",
    ]);
    const balanced = cards[1] as HTMLElement;
    expect(within(balanced).getByText("99%")).toBeTruthy();
    expect(within(balanced).getByText(/100 bad events/)).toBeTruthy();
    expect(within(balanced).getByText(/432 minutes/)).toBeTruthy();
    expect(within(balanced).getByText(/met by the baseline/i)).toBeTruthy();
    expect(within(balanced).getByText(/60% of the budget/)).toBeTruthy();
    const ambitious = cards[2] as HTMLElement;
    expect(within(ambitious).getByText(/missed by the baseline/i)).toBeTruthy();
    expect(within(ambitious).getByText(/120% of the budget/)).toBeTruthy();
    expect(mock.calls).toContain(
      "GET /api/projects/p1/slis/sli%3Aa.latency/slo-options",
    );
  });

  it("labels the figures synthetic and says production must be observed before committing", async () => {
    api((id) => ({ status: 200, body: options({ sli_id: id }) }));
    render(<App />);
    await screen.findAllByRole("article");
    expect(screen.getAllByText("synthetic").length).toBeGreaterThanOrEqual(1);
    expect(
      screen.getByRole("note", { name: "Production observation" }).textContent,
    ).toMatch(/observe production/i);
  });

  it("drops that notice when imported telemetry exists as well", async () => {
    api((id) => ({
      status: 200,
      body: options({ sli_id: id, requires_production_observation: false }),
    }));
    render(<App />);
    await screen.findAllByRole("article");
    expect(
      screen.queryByRole("note", { name: "Production observation" }),
    ).toBeNull();
  });

  it("shows the explanation as paragraphs", async () => {
    api((id) => ({
      status: 200,
      body: options({
        sli_id: id,
        explanation:
          "First paragraph about the baseline.\n\nSecond paragraph about cautious.",
      }),
    }));
    render(<App />);
    expect(
      await screen.findByText("First paragraph about the baseline."),
    ).toBeTruthy();
    expect(screen.getByText("Second paragraph about cautious.")).toBeTruthy();
  });

  it("asks again when another SLI is chosen", async () => {
    const mock = api((id) => ({ status: 200, body: options({ sli_id: id }) }));
    render(<App />);
    fireEvent.change(await screen.findByLabelText("SLI"), {
      target: { value: "sli:b.avail" },
    });
    await waitFor(() =>
      expect(mock.calls).toContain(
        "GET /api/projects/p1/slis/sli%3Ab.avail/slo-options",
      ),
    );
  });

  it("shows the server's reason when there are no options to offer", async () => {
    api(() => ({
      status: 409,
      body: {
        ...errorExample(),
        code: "conflict",
        message: "this SLI has no finished baseline yet; run a baseline first",
      },
    }));
    render(<App />);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("run a baseline first");
    expect(screen.queryAllByRole("article")).toHaveLength(0);
    // And it says what to do about it.
    fireEvent.click(screen.getByRole("button", { name: "Go to the baseline" }));
    expect(window.location.pathname).toBe("/projects/p1/stages/baseline");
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
        return { status: 200, body: { slis: slis().slice(2) } };
      return undefined;
    });
    render(<App />);
    expect(await screen.findByText(/No approved SLIs yet/)).toBeTruthy();
  });
});

describe("Agreeing a target", () => {
  const ok = (id: string) => ({ status: 200, body: options({ sli_id: id }) });

  async function choose(name: string) {
    const card = (await screen.findAllByRole("article")).find(
      (c) => c.getAttribute("aria-label") === name,
    )!;
    fireEvent.click(
      within(card).getByRole("radio", { name: `Choose the ${name} target` }),
    );
  }

  it("lets a person pick one of the options and name who agrees to it", async () => {
    const mock = api(ok);
    render(<App />);
    await choose("Balanced");
    const form = await screen.findByRole("form", {
      name: "Record the agreement",
    });
    expect(within(form).getByText(/99%/)).toBeTruthy();
    const submit = within(form).getByRole("button", {
      name: "Record agreement",
    }) as HTMLButtonElement;
    expect(submit.disabled).toBe(true); // nobody has agreed yet
    fireEvent.change(within(form).getByLabelText("Approver name"), {
      target: { value: "  Alex Rivera  " },
    });
    fireEvent.change(within(form).getByLabelText("Role"), {
      target: { value: "sre" },
    });
    expect(submit.disabled).toBe(false);
    fireEvent.click(submit);
    await waitFor(() =>
      expect(mock.calls).toContain("POST /api/projects/p1/slos"),
    );
    expect(
      mock.bodies.find((b) => b.call === "POST /api/projects/p1/slos")?.body,
    ).toEqual({
      sli_id: "sli:a.latency",
      target: (example("getSloOptions") as Json).options[1].target,
      approvals: [{ name: "Alex Rivera", role: "sre" }],
    });
  });

  it("offers the three roles and more than one approver, and sends only the rows with a name", async () => {
    const mock = api(ok);
    render(<App />);
    await choose("Cautious");
    const form = await screen.findByRole("form", {
      name: "Record the agreement",
    });
    const role = within(form).getByLabelText("Role") as HTMLSelectElement;
    expect([...role.options].map((o) => o.text)).toEqual([
      "SRE",
      "Development",
      "Business",
    ]);
    fireEvent.click(
      within(form).getByRole("button", { name: "Add another approver" }),
    );
    fireEvent.click(
      within(form).getByRole("button", { name: "Add another approver" }),
    );
    const names = within(form).getAllByLabelText("Approver name");
    const roles = within(form).getAllByLabelText("Role");
    expect(names).toHaveLength(3);
    fireEvent.change(names[0]!, { target: { value: "Alex Rivera" } });
    fireEvent.change(roles[0]!, { target: { value: "sre" } });
    fireEvent.change(names[2]!, { target: { value: "Sam Okafor" } });
    fireEvent.change(roles[2]!, { target: { value: "business" } });
    // The middle row stays blank and is not sent.
    fireEvent.click(
      within(form).getByRole("button", { name: "Record agreement" }),
    );
    await waitFor(() =>
      expect(mock.calls).toContain("POST /api/projects/p1/slos"),
    );
    expect(
      (
        mock.bodies.find((b) => b.call === "POST /api/projects/p1/slos")
          ?.body as Json
      ).approvals,
    ).toEqual([
      { name: "Alex Rivera", role: "sre" },
      { name: "Sam Okafor", role: "business" },
    ]);
  });

  it("can take an approver row away again, but never the last one", async () => {
    api(ok);
    render(<App />);
    await choose("Balanced");
    const form = await screen.findByRole("form", {
      name: "Record the agreement",
    });
    expect(
      within(form).queryByRole("button", { name: /Remove approver/ }),
    ).toBeNull();
    fireEvent.click(
      within(form).getByRole("button", { name: "Add another approver" }),
    );
    fireEvent.click(
      within(form).getAllByRole("button", { name: /Remove approver/ })[0]!,
    );
    expect(within(form).getAllByLabelText("Approver name")).toHaveLength(1);
  });

  it("shows the server's reason when the agreement is refused", async () => {
    api(ok, {
      create: {
        status: 409,
        body: {
          ...errorExample(),
          code: "sli_not_approved",
          message: "the SLI is not approved yet",
        },
      },
    });
    render(<App />);
    await choose("Balanced");
    const form = await screen.findByRole("form", {
      name: "Record the agreement",
    });
    fireEvent.change(within(form).getByLabelText("Approver name"), {
      target: { value: "Alex" },
    });
    fireEvent.click(
      within(form).getByRole("button", { name: "Record agreement" }),
    );
    const alert = await within(form).findByRole("alert");
    expect(alert.textContent).toContain("sli_not_approved");
  });

  it("shows the recorded agreement with who agreed it, once it is made", async () => {
    api(ok);
    render(<App />);
    await choose("Balanced");
    const form = await screen.findByRole("form", {
      name: "Record the agreement",
    });
    fireEvent.change(within(form).getByLabelText("Approver name"), {
      target: { value: "Alex Rivera" },
    });
    fireEvent.click(
      within(form).getByRole("button", { name: "Record agreement" }),
    );
    const panel = await screen.findByRole("region", { name: "Agreed SLO" });
    expect(within(panel).getByText("99%")).toBeTruthy();
    expect(
      screen.queryByRole("form", { name: "Record the agreement" }),
    ).toBeNull();
  });

  it("on a reload shows an agreement already made, with its approvers, roles and the 30-day window", async () => {
    api(ok, { agreements: [agreed()] });
    render(<App />);
    const panel = await screen.findByRole("region", { name: "Agreed SLO" });
    expect(within(panel).getByText("99%")).toBeTruthy();
    expect(within(panel).getByText(/30 days, rolling/i)).toBeTruthy();
    const rows = within(
      within(panel).getByRole("table", { name: "Who agreed" }),
    )
      .getAllByRole("row")
      .slice(1);
    expect(rows).toHaveLength(2);
    expect(within(rows[0]!).getByText("Alex Rivera")).toBeTruthy();
    expect(within(rows[0]!).getByText("SRE")).toBeTruthy();
    expect(within(rows[1]!).getByText("Business")).toBeTruthy();
    expect(within(rows[0]!).getByText("2025-11-28")).toBeTruthy();
    // Nothing more to decide for this SLI: no form and no target to pick.
    expect(
      screen.queryByRole("form", { name: "Record the agreement" }),
    ).toBeNull();
    expect(screen.queryByRole("radio")).toBeNull();
  });

  it("says plainly when an agreement rests on synthetic data only", async () => {
    api(ok, { agreements: [agreed({ origin: "synthetic" })] });
    render(<App />);
    const panel = await screen.findByRole("region", { name: "Agreed SLO" });
    expect(within(panel).getByText("synthetic")).toBeTruthy();
    expect(panel.textContent).toMatch(/observe production/i);
    cleanup();
    api(ok, { agreements: [agreed({ origin: "mixed" })] });
    render(<App />);
    const mixed = await screen.findByRole("region", { name: "Agreed SLO" });
    expect(mixed.textContent).not.toMatch(/observe production/i);
  });

  it("looks at the agreement of the SLI that is chosen, not another's", async () => {
    api(ok, { agreements: [agreed()] });
    render(<App />);
    await screen.findByRole("region", { name: "Agreed SLO" });
    fireEvent.change(screen.getByLabelText("SLI"), {
      target: { value: "sli:b.avail" },
    });
    await waitFor(() =>
      expect(screen.queryByRole("region", { name: "Agreed SLO" })).toBeNull(),
    );
    expect((await screen.findAllByRole("radio")).length).toBe(3);
  });

  it("still shows an agreement that was made when the options can no longer be worked out", async () => {
    api(
      () => ({
        status: 409,
        body: {
          ...errorExample(),
          code: "conflict",
          message:
            "this SLI has no finished baseline yet; run a baseline first",
        },
      }),
      { agreements: [agreed()] },
    );
    render(<App />);
    const panel = await screen.findByRole("region", { name: "Agreed SLO" });
    expect(within(panel).getByText("99%")).toBeTruthy();
    expect(within(panel).getByText("Alex Rivera")).toBeTruthy();
  });
});

describe("Error budget policy", () => {
  const ok = (id: string) => ({ status: 200, body: options({ sli_id: id }) });
  const DRAFT =
    "Error budget policy for Checkout latency\n\nWhen the budget is spent\n- Development: freeze.";
  const draftRoute = (url: URL, method: string) =>
    method === "GET" && /\/slos\/.+\/policy-draft$/.test(url.pathname)
      ? { status: 200, body: { draft: DRAFT } }
      : undefined;

  it("offers to draft a policy for an agreement that has none, and puts the draft in an editor", async () => {
    const mock = api(ok, { agreements: [agreed()], extra: draftRoute });
    render(<App />);
    const panel = await screen.findByRole("region", {
      name: "Error budget policy",
    });
    expect(within(panel).getByText(/no policy yet/i)).toBeTruthy();
    fireEvent.click(
      within(panel).getByRole("button", { name: "Draft a policy" }),
    );
    const editor = (await within(panel).findByLabelText(
      "Policy",
    )) as HTMLTextAreaElement;
    expect(editor.value).toBe(DRAFT);
    expect(
      mock.calls.some(
        (c) => c.startsWith("GET") && c.endsWith("/policy-draft"),
      ),
    ).toBe(true);
    // Nothing is saved by drafting.
    expect(mock.calls.some((c) => c.startsWith("PATCH"))).toBe(false);
  });

  it("saves the edited policy under the name of the person who edited it", async () => {
    const saved = agreed({
      error_budget_policy: "Freeze releases when the budget is spent.",
    });
    const mock = api(ok, {
      agreements: [agreed()],
      extra: (url, method) =>
        method === "PATCH"
          ? { status: 200, body: saved }
          : draftRoute(url, method),
    });
    render(<App />);
    const panel = await screen.findByRole("region", {
      name: "Error budget policy",
    });
    fireEvent.click(
      within(panel).getByRole("button", { name: "Draft a policy" }),
    );
    const editor = await within(panel).findByLabelText("Policy");
    const save = within(panel).getByRole("button", {
      name: "Save policy",
    }) as HTMLButtonElement;
    expect(save.disabled).toBe(true); // no name yet
    fireEvent.change(editor, {
      target: { value: "Freeze releases when the budget is spent." },
    });
    fireEvent.change(within(panel).getByLabelText("Your name"), {
      target: { value: " Alex Rivera " },
    });
    expect(save.disabled).toBe(false);
    fireEvent.click(save);
    await waitFor(() =>
      expect(mock.calls.some((c) => c.startsWith("PATCH"))).toBe(true),
    );
    expect(mock.bodies.find((b) => b.call.startsWith("PATCH"))?.body).toEqual({
      actor: "Alex Rivera",
      error_budget_policy: "Freeze releases when the budget is spent.",
    });
  });

  it("shows a saved policy, who approved it, and when", async () => {
    api(ok, {
      agreements: [
        agreed({
          error_budget_policy: "The policy text.",
          policy_approvals: [
            { name: "Alex Rivera", role: "sre", at: 1764345600000 },
          ],
        }),
      ],
    });
    render(<App />);
    const panel = await screen.findByRole("region", {
      name: "Error budget policy",
    });
    expect(within(panel).getByText("The policy text.")).toBeTruthy();
    const rows = within(
      within(panel).getByRole("table", { name: "Who approved the policy" }),
    )
      .getAllByRole("row")
      .slice(1);
    expect(rows).toHaveLength(1);
    expect(within(rows[0]!).getByText("Alex Rivera")).toBeTruthy();
    expect(within(rows[0]!).getByText("SRE")).toBeTruthy();
    expect(within(rows[0]!).getByText("2025-11-28")).toBeTruthy();
  });

  it("says plainly when nobody has approved the policy yet, and takes an approver's name and role", async () => {
    const approved = agreed({
      error_budget_policy: "The policy text.",
      policy_approvals: [
        { name: "Sam Okafor", role: "business", at: 1764345600000 },
      ],
    });
    const mock = api(ok, {
      agreements: [agreed({ error_budget_policy: "The policy text." })],
      extra: (_url, method) =>
        method === "POST" ? { status: 200, body: approved } : undefined,
    });
    render(<App />);
    const panel = await screen.findByRole("region", {
      name: "Error budget policy",
    });
    expect(within(panel).getByText(/not approved yet/i)).toBeTruthy();
    const approve = within(panel).getByRole("button", {
      name: "Approve policy",
    }) as HTMLButtonElement;
    expect(approve.disabled).toBe(true);
    fireEvent.change(within(panel).getByLabelText("Approver name"), {
      target: { value: "Sam Okafor" },
    });
    fireEvent.change(within(panel).getByLabelText("Role"), {
      target: { value: "business" },
    });
    fireEvent.click(approve);
    await waitFor(() =>
      expect(
        mock.calls.some(
          (c) => c.startsWith("POST") && c.endsWith("/policy-approval"),
        ),
      ).toBe(true),
    );
    expect(
      mock.bodies.find((b) => b.call.endsWith("/policy-approval"))?.body,
    ).toEqual({ name: "Sam Okafor", role: "business" });
  });

  it("lets the policy be edited again, starting from what it says now", async () => {
    api(ok, {
      agreements: [agreed({ error_budget_policy: "The policy text." })],
    });
    render(<App />);
    const panel = await screen.findByRole("region", {
      name: "Error budget policy",
    });
    fireEvent.click(within(panel).getByRole("button", { name: "Edit policy" }));
    const editor = (await within(panel).findByLabelText(
      "Policy",
    )) as HTMLTextAreaElement;
    expect(editor.value).toBe("The policy text.");
    expect(within(panel).getByText(/approvals are taken back/i)).toBeTruthy();
  });

  it("shows the server's reason when the policy cannot be saved or approved", async () => {
    api(ok, {
      agreements: [agreed({ error_budget_policy: "The policy text." })],
      extra: (_url, method) =>
        method === "POST"
          ? {
              status: 422,
              body: {
                ...errorExample(),
                code: "approver_required",
                message: "an SLO needs at least one named approver",
              },
            }
          : undefined,
    });
    render(<App />);
    const panel = await screen.findByRole("region", {
      name: "Error budget policy",
    });
    fireEvent.change(within(panel).getByLabelText("Approver name"), {
      target: { value: "X" },
    });
    fireEvent.click(
      within(panel).getByRole("button", { name: "Approve policy" }),
    );
    const alert = await within(panel).findByRole("alert");
    expect(alert.textContent).toContain("approver_required");
  });

  it("does not offer a policy for an SLI that has no agreement yet", async () => {
    api(ok);
    render(<App />);
    await screen.findAllByRole("article");
    expect(
      screen.queryByRole("region", { name: "Error budget policy" }),
    ).toBeNull();
  });
});

describe("Export", () => {
  it("links to both formats for an agreed SLO and says when simulation backs it", async () => {
    api((id) => ({ status: 200, body: options({ sli_id: id }) }), {
      agreements: [agreed()],
    });
    render(<App />);
    const panel = await screen.findByRole("region", { name: "Export" });
    const open = within(panel).getByRole("link", {
      name: "Download OpenSLO YAML",
    });
    expect(open.getAttribute("href")).toMatch(
      /^\/api\/projects\/[^/]+\/slos\/[^/]+\/export\?format=openslo$/,
    );
    const prom = within(panel).getByRole("link", {
      name: "Download Prometheus rules",
    });
    expect(prom.getAttribute("href")).toMatch(/export\?format=prometheus$/);
    expect(panel.textContent).toMatch(/simulated data backs this target/);
  });
});
