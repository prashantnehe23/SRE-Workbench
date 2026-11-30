import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { errorExample, mockApi } from "../test-support/contract";
import { topology } from "../test-support/topology";

// The drawing needs a canvas, which jsdom does not have: replace it with a recorder, and let a
// test "tap" the graph through the callback the view gave it.
const drawn = vi.hoisted(() => ({
  calls: [] as { elements: unknown[]; onSelect: (s: { type: "node" | "edge"; id: string }) => void }[],
  fail: null as string | null,
  selected: [] as unknown[],
}));
vi.mock("./graph", () => ({
  drawGraph: (_el: HTMLElement, elements: unknown[], onSelect: (s: { type: "node" | "edge"; id: string }) => void) => {
    if (drawn.fail) throw new Error(drawn.fail);
    drawn.calls.push({ elements, onSelect });
    return { destroy: () => undefined, select: (s: unknown) => drawn.selected.push(s), cy: {} };
  },
}));

function visit(path: string) {
  window.history.replaceState({}, "", path);
}

beforeEach(() => {
  drawn.calls.length = 0;
  drawn.selected.length = 0;
  drawn.fail = null;
  visit("/projects/p1/stages/topology");
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function api(body: unknown = topology(), status = 200) {
  return mockApi((url) => {
    if (url.pathname === "/api/projects")
      return { status: 200, body: { projects: [{ id: "p1", name: "Demo", created_at: 1, contains_synthetic_data: false }] } };
    if (url.pathname === "/api/projects/p1/stages") return { status: 200, body: { stages: [] } };
    if (url.pathname === "/api/projects/p1/graph/topology") return { status, body };
    return undefined;
  });
}

async function ready() {
  render(<App />);
  return screen.findByRole("region", { name: "Topology" });
}

describe("the topology screen", () => {
  it("is shown for the topology stage and loads the graph from the API", async () => {
    const mock = api();
    await ready();
    await screen.findByText(/3 services, 2 calls, 1 in conflict/);
    expect(mock.calls).toContain("GET /api/projects/p1/graph/topology");
  });

  it("draws every service and call, with sync and async edges distinguished", async () => {
    api();
    await ready();
    await waitFor(() => expect(drawn.calls).toHaveLength(1));
    const els = drawn.calls[0]?.elements as { group: string; data: { id: string; label?: string }; classes?: string }[];
    expect(els.filter((e) => e.group === "nodes")).toHaveLength(3);
    const edges = els.filter((e) => e.group === "edges");
    expect(edges).toHaveLength(2);
    expect(edges.find((e) => e.classes?.includes("async"))?.data.label).toContain("async");
    expect(edges.find((e) => e.classes?.includes("conflicted"))).toBeTruthy();
  });

  it("explains the line styles in words", async () => {
    api();
    await ready();
    // S13.4: the shared map's legend names every encoding in use.
    const legend = await screen.findByRole("list", { name: "Legend" });
    expect(legend.textContent).toMatch(/Synchronous call \(solid line\)/);
    expect(legend.textContent).toMatch(/Asynchronous call \(dashed line\)/);
    expect(legend.textContent).toMatch(/Sources disagree/);
    expect(screen.getByText(/Declared-only calls/).textContent).toMatch(/tagged in the list of calls/);
  });

  it("lists the same services and calls as text, marking conflicted and declared-only ones", async () => {
    api();
    await ready();
    const calls = within(await screen.findByRole("list", { name: "Calls" }));
    const items = calls.getAllByRole("listitem");
    expect(items).toHaveLength(2);
    expect(items[0]?.textContent).toContain("checkout → payment");
    expect(items[0]?.textContent).toContain("conflict");
    expect(items[1]?.textContent).toContain("async");
    expect(items[1]?.textContent).toContain("declared only");
    expect(within(screen.getByRole("list", { name: "Services" })).getAllByRole("listitem")).toHaveLength(3);
  });

  it("opens a service's facts with source, confidence and evidence when it is clicked", async () => {
    api();
    await ready();
    fireEvent.click(await screen.findByRole("button", { name: "kafka" }));
    const panel = within(await screen.findByRole("region", { name: "Facts: kafka" }));
    expect(panel.getByText("Source").nextSibling?.textContent).toBe("manifest");
    expect(panel.getByText("Confidence").nextSibling?.textContent).toBe("0.70");
    expect(panel.getByRole("link", { name: "evidence:trace:1" })).toBeTruthy();
  });

  it("opens a call's facts, its conflict and the superseded claim", async () => {
    api();
    await ready();
    fireEvent.click(await screen.findByRole("button", { name: "checkout → payment" }));
    const panel = within(await screen.findByRole("region", { name: "Facts: checkout → payment" }));
    expect(panel.getByText("Mode").nextSibling?.textContent).toBe("sync");
    expect(panel.getByText("Protocol").nextSibling?.textContent).toBe("grpc");
    expect(panel.getByText("Source").nextSibling?.textContent).toBe("trace");
    expect(panel.getByRole("note").textContent).toContain("Sources disagree");
    expect(panel.getByRole("note").textContent).toContain("the manifest declares http");
    // The superseded manifest claim is a link to its evidence.
    fireEvent.click(panel.getByRole("link", { name: /compose.yaml: services.checkout.environment.EMAIL_ADDR/ }));
    const evidence = within(await screen.findByRole("region", { name: /Facts: compose.yaml/ }));
    expect(evidence.getByText("File").nextSibling?.textContent).toBe("compose.yaml");
    expect(evidence.getByText("Key").nextSibling?.textContent).toBe("services.checkout.environment.EMAIL_ADDR");
    expect(evidence.getByText("Source")).toBeTruthy();
  });

  it("follows the evidence link from a fact to where the evidence points", async () => {
    api();
    await ready();
    fireEvent.click(await screen.findByRole("button", { name: "payment" }));
    fireEvent.click(await screen.findByRole("link", { name: "evidence:trace:1" }));
    const evidence = within(await screen.findByRole("region", { name: /Facts: trace aaaa/ }));
    expect(evidence.getByText("Trace").nextSibling?.textContent).toBe("aaaa");
    expect(evidence.getByText("Span").nextSibling?.textContent).toBe("bbbb");
  });

  it("opens the facts when the graph itself is tapped, and highlights the selection", async () => {
    api();
    await ready();
    await waitFor(() => expect(drawn.calls).toHaveLength(1));
    drawn.calls[0]?.onSelect({ type: "edge", id: "CALLS|service:checkout|service:kafka" });
    await screen.findByRole("region", { name: "Facts: checkout → kafka" });
    expect(screen.getByText(/Declared, not observed/)).toBeTruthy();
    await waitFor(() => expect(drawn.selected.at(-1)).toEqual({ type: "edge", id: "CALLS|service:checkout|service:kafka" }));
  });

  it("still shows the lists, with a reason, when the graph cannot be drawn", async () => {
    drawn.fail = "Canvas not supported";
    api();
    await ready();
    expect((await screen.findByRole("alert")).textContent).toContain("Canvas not supported");
    expect(screen.getByRole("list", { name: "Calls" })).toBeTruthy();
  });

  it("says so when there is no topology yet", async () => {
    api({ nodes: [], edges: [], conflicts: [] });
    await ready();
    await screen.findByText(/No topology yet/);
    expect(drawn.calls).toHaveLength(0);
  });

  it("shows an API error", async () => {
    api(errorExample(), 404);
    await ready();
    expect((await screen.findByRole("alert")).textContent).toContain("not_found");
  });

  it("does not own any data: it keeps nothing in browser storage (R17)", async () => {
    api();
    await ready();
    fireEvent.click(await screen.findByRole("button", { name: "kafka" }));
    expect(window.localStorage.length).toBe(0);
    expect(window.sessionStorage.length).toBe(0);
  });
});
