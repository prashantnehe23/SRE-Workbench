import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "./App";
import { STAGE_LABELS, STAGE_ORDER, STATUS_LABELS } from "./stages";
import { errorExample, mockApi, twoProjectsApi } from "./test-support/contract";

function visit(path: string) {
  window.history.replaceState({}, "", path);
}

beforeEach(() => visit("/"));
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function nav() {
  return within(await screen.findByRole("navigation", { name: "Stages" }));
}

describe("stage navigation", () => {
  it("lists the nine stages in pipeline order", async () => {
    twoProjectsApi();
    visit("/projects/p1");
    render(<App />);
    const items = (await nav()).getAllByRole("listitem");
    expect(items).toHaveLength(9);
    expect(STAGE_ORDER).toHaveLength(9);
    const expected = STAGE_ORDER.map((stage) => STAGE_LABELS[stage]);
    items.forEach((item, i) => {
      expect(item.textContent).toContain(expected[i] ?? "<missing>");
    });
  });

  it("shows a readable label for each of the five statuses", async () => {
    twoProjectsApi({
      p1: ["pending", "running", "awaiting_approval", "approved", "failed"],
    });
    visit("/projects/p1");
    render(<App />);
    const items = (await nav()).getAllByRole("listitem");
    const text = (i: number) => items[i]?.textContent ?? "";
    expect(text(0)).toContain("Not started");
    expect(text(1)).toContain("Running");
    expect(text(2)).toContain("Awaiting approval");
    expect(text(3)).toContain("Approved");
    expect(text(4)).toContain("Failed");
    // Status is text, not colour alone.
    expect(
      items[2]?.querySelector("[data-status]")?.getAttribute("data-status"),
    ).toBe("awaiting_approval");
  });

  it("has a label for every status in the contract", () => {
    expect(STATUS_LABELS).toEqual({
      pending: "Not started",
      running: "Running",
      awaiting_approval: "Awaiting approval",
      approved: "Approved",
      failed: "Failed",
    });
  });

  it("still lists the nine stages, and says why, when the API cannot answer", async () => {
    mockApi((url) => {
      if (url.pathname === "/api/projects") {
        return {
          status: 200,
          body: {
            projects: [
              {
                id: "p1",
                name: "Checkout demo",
                created_at: 1,
                contains_synthetic_data: false,
              },
            ],
          },
        };
      }
      return { status: 501, body: errorExample() };
    });
    visit("/projects/p1");
    render(<App />);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("not_found"); // the contract's example error: code and message are shown
    const items = (await nav()).getAllByRole("listitem");
    expect(items).toHaveLength(9);
    expect(items[0]?.textContent).toContain("Status unavailable");
    // R8: the indicator stays on screen when the stage list fails.
    expect(screen.getByTestId("synthetic-indicator")).toBeTruthy();
  });
});

describe("no project to show", () => {
  it("lists the nine stages as plain text with no status or links, never 'Loading', when the projects cannot be listed", async () => {
    mockApi(() => ({ status: 501, body: errorExample() }));
    render(<App />);
    await screen.findByRole("alert");
    const items = (await nav()).getAllByRole("listitem");
    expect(items).toHaveLength(9);
    for (const item of items) {
      expect(item.textContent).toContain("No project");
      expect(item.textContent).not.toContain("Loading");
      expect(within(item).queryByRole("link")).toBeNull();
    }
    // R8: the indicator is still there, and it does not claim there is no synthetic data.
    const slot = screen.getByTestId("synthetic-indicator");
    expect(slot.getAttribute("data-active")).toBe("unknown");
    expect(slot.textContent).toBe("Synthetic data: unknown");
  });

  it("keeps the synthetic data indicator when the project in the URL does not exist", async () => {
    twoProjectsApi();
    visit("/projects/nope");
    render(<App />);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("does not exist");
    expect(
      screen.getByTestId("synthetic-indicator").getAttribute("data-active"),
    ).toBe("unknown");
  });
});

describe("project selector", () => {
  it("offers the projects from the API and switching loads that project's stages", async () => {
    const api = twoProjectsApi();
    visit("/projects/p1");
    render(<App />);
    const select = (await screen.findByRole("combobox", {
      name: "Project",
    })) as HTMLSelectElement;
    await waitFor(() => expect(select.value).toBe("p1"));
    expect(
      within(select)
        .getAllByRole("option")
        .map((o) => o.textContent),
    ).toEqual(["Checkout demo", "Payments demo"]);
    fireEvent.change(select, { target: { value: "p2" } });
    await waitFor(() => expect(window.location.pathname).toBe("/projects/p2"));
    await waitFor(() =>
      expect(api.calls).toContain("GET /api/projects/p2/stages"),
    );
  });

  it("selects the first project when none is chosen", async () => {
    twoProjectsApi();
    render(<App />);
    await waitFor(() => expect(window.location.pathname).toBe("/projects/p1"));
  });
});

describe("synthetic data indicator (R8)", () => {
  it("is always present, and active only for a project with synthetic data", async () => {
    twoProjectsApi();
    visit("/projects/p1");
    render(<App />);
    const slot = await screen.findByTestId("synthetic-indicator");
    await waitFor(() => expect(slot.getAttribute("data-active")).toBe("false"));
    fireEvent.change(await screen.findByRole("combobox", { name: "Project" }), {
      target: { value: "p2" },
    });
    await waitFor(() =>
      expect(
        screen.getByTestId("synthetic-indicator").getAttribute("data-active"),
      ).toBe("true"),
    );
    expect(screen.getByTestId("synthetic-indicator").textContent).toContain(
      "Synthetic data",
    );
  });

  it("stays on screen when moving between stages", async () => {
    twoProjectsApi();
    visit("/projects/p2");
    render(<App />);
    const link = (await nav()).getByRole("link", { name: /FMEA/ });
    fireEvent.click(link);
    await waitFor(() =>
      expect(window.location.pathname).toBe("/projects/p2/stages/fmea"),
    );
    expect(
      screen.getByTestId("synthetic-indicator").getAttribute("data-active"),
    ).toBe("true");
  });
});

describe("reload shows the same state (R17)", () => {
  it("rebuilds the same screen from the URL and the API alone, storing nothing in the browser", async () => {
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    const getItem = vi.spyOn(Storage.prototype, "getItem");
    twoProjectsApi({ p2: ["approved", "awaiting_approval"] });
    visit("/projects/p2/stages/topology");

    const first = render(<App />);
    await nav();
    await waitFor(() =>
      expect(screen.getByRole("combobox", { name: "Project" })).toHaveProperty(
        "value",
        "p2",
      ),
    );
    await waitFor(() =>
      expect(first.container.textContent).toContain("Awaiting approval"),
    );
    const before = document.body.innerHTML;
    cleanup(); // the page is gone: nothing survives but the URL

    const second = render(<App />);
    await waitFor(() =>
      expect(second.container.textContent).toContain("Awaiting approval"),
    );
    await waitFor(() => expect(document.body.innerHTML).toBe(before));
    expect(
      screen
        .getByRole("link", { name: /Topology/ })
        .getAttribute("aria-current"),
    ).toBe("page");
    expect(setItem).not.toHaveBeenCalled();
    expect(getItem).not.toHaveBeenCalled();
    expect(document.cookie).toBe("");
  });
});

describe("overview", () => {
  it("counts approved stages and points at the first one that is not approved", async () => {
    twoProjectsApi({
      p1: ["approved", "approved", "awaiting_approval", "pending"],
    });
    visit("/projects/p1");
    render(<App />);
    const bar = await screen.findByRole("progressbar", {
      name: "Stages approved",
    });
    expect(bar.getAttribute("aria-valuenow")).toBe("2");
    expect(bar.getAttribute("aria-valuemax")).toBe("9");
    const next = within(
      await screen.findByRole("region", { name: "Next step" }),
    );
    expect(
      next.getByRole("heading", {
        name: STAGE_LABELS[STAGE_ORDER[2] ?? "code"],
      }),
    ).toBeTruthy();
    fireEvent.click(next.getByRole("button", { name: /Review/ }));
    await waitFor(() =>
      expect(window.location.pathname).toBe("/projects/p1/stages/code"),
    );
  });

  it("says what a stage is for on its card and links to it", async () => {
    twoProjectsApi();
    visit("/projects/p1");
    render(<App />);
    const cards = await screen.findAllByRole("link", {
      name: /Describe the user journey/,
    });
    expect(cards[0]?.getAttribute("href")).toBe("/projects/p1/stages/journey");
  });
});
