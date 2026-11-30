// S13.1: the app shell. A top bar with the project, the journey and the decisions waiting; a left
// menu with Overview, the six "Design reliability" steps with their state, Dashboard and Settings,
// and the Operate items (designed later, not yet available).
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import css from "../App.css?raw";
import App from "../App";
import type { StageState, StageStatus } from "../api/types";
import { STAGE_ORDER } from "../stages";
import { twoProjectsApi } from "../test-support/contract";
import { WorkbenchNav } from "./Nav";
import { STEP_STATE_TEXT, stepState } from "./steps";

vi.mock("../topology/graph", () => ({
  drawGraph: () => ({ destroy: () => undefined, select: () => undefined, cy: {} }),
}));

function visit(path: string) {
  window.history.replaceState({}, "", path);
}
beforeEach(() => visit("/"));
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const menu = async () => within(await screen.findByRole("navigation", { name: "Workbench" }));

/** Nine statuses in stage order: journey approved, topology and code approved, service view
 *  awaiting approval, FMEA awaiting approval, the rest pending. */
const MIXED = ["approved", "approved", "approved", "awaiting_approval", "awaiting_approval", "pending", "pending", "pending", "pending"];

describe("top bar", () => {
  it("shows the project, the journey in focus and how many decisions wait", async () => {
    twoProjectsApi({ p1: MIXED });
    visit("/projects/p1");
    render(<App />);
    const bar = within(await screen.findByRole("banner"));
    expect(bar.getByRole("link", { name: "SRE Workbench" })).toBeTruthy();
    expect((bar.getByRole("combobox", { name: "Project" }) as HTMLSelectElement).value).toBe("p1");
    expect(await bar.findByText("Checkout and payment")).toBeTruthy();
    // Two stages are waiting for a person's approval.
    const decisions = await bar.findByRole("link", { name: /Decisions/ });
    await waitFor(() => expect(decisions.textContent).toContain("2"));
    expect(decisions.getAttribute("aria-label")).toBe("Decisions: 2 waiting");
    expect(bar.getByTestId("synthetic-indicator")).toBeTruthy();
  });
});

describe("left menu", () => {
  it("has Overview, the six design steps in order, Dashboard and Settings, and Operate marked not yet available", async () => {
    twoProjectsApi({ p1: MIXED });
    visit("/projects/p1");
    render(<App />);
    const nav = await menu();
    expect(nav.getByRole("link", { name: /^Overview/ })).toBeTruthy();
    const design = within(nav.getByRole("group", { name: "Design reliability" }));
    const steps = design.getAllByRole("link").map((a) => a.querySelector(".nav-name")?.textContent);
    expect(steps).toEqual(["Journey", "Ingest", "Topology", "Failure modes", "SLIs", "SLOs"]);
    expect(nav.getByRole("link", { name: /^Dashboard/ })).toBeTruthy();
    expect(nav.getByRole("link", { name: /^Settings/ })).toBeTruthy();
    const operate = within(nav.getByRole("group", { name: "Operate" }));
    for (const name of ["Incidents & RCA", "Toil & automation", "Alerts & instrumentation"]) {
      const item = operate.getByText(name).closest("li") as HTMLElement;
      expect(within(item).queryByRole("link")).toBeNull();
      expect(item.textContent).toContain("Not yet available");
    }
  });

  it("shows each step's state in words, from its stages", async () => {
    twoProjectsApi({ p1: MIXED });
    visit("/projects/p1");
    render(<App />);
    const design = within((await menu()).getByRole("group", { name: "Design reliability" }));
    const state = async (name: string) => {
      const link = (await design.findAllByRole("link")).find((a) => a.querySelector(".nav-name")?.textContent === name);
      return link?.querySelector("[data-state]")?.textContent;
    };
    await waitFor(async () => expect(await state("Journey")).toBe("Approved"));
    expect(await state("Ingest")).toBe("Approved");
    expect(await state("Topology")).toBe("Needs approval");
    expect(await state("Failure modes")).toBe("Needs approval");
    expect(await state("SLIs")).toBe("Not started");
  });

  it("opens a step at its first stage and lists the step's stages while it is open", async () => {
    twoProjectsApi({ p1: MIXED });
    visit("/projects/p1/stages/code");
    render(<App />);
    const nav = await menu();
    const topology = nav.getAllByRole("link").find((a) => a.querySelector(".nav-name")?.textContent === "Topology");
    expect(topology?.getAttribute("href")).toBe("/projects/p1/stages/topology");
    expect(topology?.getAttribute("aria-current")).toBe("step");
    const sub = within(await nav.findByRole("list", { name: "Topology stages" }));
    const links = sub.getAllByRole("link");
    expect(links.map((a) => a.textContent)).toEqual([
      expect.stringContaining("Topology"),
      expect.stringContaining("Code"),
      expect.stringContaining("Service view"),
    ]);
    expect(links[1]?.getAttribute("aria-current")).toBe("page");
    expect(links[2]?.textContent).toContain("Awaiting approval");
  });

  it("lists the steps as plain text, with no links, when there is no project", async () => {
    twoProjectsApi();
    vi.unstubAllGlobals();
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(JSON.stringify({ code: "internal", message: "down", detail: null }), { status: 500 })),
    );
    render(<App />);
    const nav = await menu();
    const design = within(nav.getByRole("group", { name: "Design reliability" }));
    expect(design.queryAllByRole("link")).toHaveLength(0);
    expect(design.getByText("Failure modes")).toBeTruthy();
  });
});

describe("the menu, rendered for every combination of one group's statuses", () => {
  // The Topology step's three stages (topology, code, service view): 5^3 = 125 combinations.
  const STATUSES: StageStatus[] = ["pending", "running", "awaiting_approval", "approved", "failed"];
  it("shows the derived state on the step for all 125", () => {
    const i = STAGE_ORDER.indexOf("topology");
    for (const a of STATUSES)
      for (const b of STATUSES)
        for (const c of STATUSES) {
          const statuses: StageStatus[] = STAGE_ORDER.map(() => "pending");
          statuses[i] = a;
          statuses[i + 1] = b;
          statuses[i + 2] = c;
          const stages: StageState[] = STAGE_ORDER.map((stage, k) => ({
            stage,
            run_id: "r",
            status: statuses[k] as StageStatus,
            failure_reason: null,
            updated_at: null,
          }));
          const { unmount, container } = render(
            <WorkbenchNav
              route={{ projectId: "p1", stage: null }}
              stages={{ state: "ready", value: stages }}
              navigate={() => undefined}
            />,
          );
          const expected = stepState([a, b, c]);
          const link = [...container.querySelectorAll("a")].find((x) => x.querySelector(".nav-name")?.textContent === "Topology");
          const shown = link?.querySelector("[data-state]");
          expect(shown?.getAttribute("data-state"), `${a},${b},${c}`).toBe(expected);
          expect(shown?.textContent, `${a},${b},${c}`).toBe(expected ? STEP_STATE_TEXT[expected] : "");
          unmount();
        }
  });
});

describe("keyboard", () => {
  it("reaches every menu item and top-bar control with Tab", async () => {
    twoProjectsApi({ p1: MIXED });
    visit("/projects/p1/stages/code");
    render(<App />);
    const nav = await menu();
    const items = nav.getAllByRole("link");
    expect(items.length).toBeGreaterThanOrEqual(12);
    for (const el of items) {
      expect(el.getAttribute("href"), el.textContent ?? "").toBeTruthy();
      expect(el.getAttribute("tabindex"), el.textContent ?? "").not.toBe("-1");
    }
    const bar = screen.getByRole("banner");
    for (const el of bar.querySelectorAll("a, button, select, input")) {
      expect(el.getAttribute("tabindex"), el.outerHTML).not.toBe("-1");
    }
  });

  it("draws a visible focus ring from a token", () => {
    expect(css).toMatch(/:focus-visible\s*\{[^}]*outline:\s*\d+px solid var\(--accent\)/);
    expect(css).not.toMatch(/outline:\s*(none|0)\s*[;}]/);
  });
});
