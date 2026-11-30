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

function api(answer: (sliId: string) => { status: number; body: unknown }) {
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
