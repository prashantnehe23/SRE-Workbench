// S13.4: the shared service map. A test per overlay draws the contract's example map with the real
// stylesheet (headless Cytoscape) and checks each node's styling and label against its values; the
// edges' encodings; the legend; keyboard selection; and the selection kept in the URL.
import cytoscape from "cytoscape";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createApiClient } from "../api/client";
import { example, mockApi } from "../test-support/contract";
import { stylesheet } from "../topology/graph";
import { ServiceMap } from "./ServiceMap";
import { type Overlay, type ServiceMapData, legend, mapElements } from "./model";

const drawn: { elements: unknown[][]; selected: unknown[]; onSelect: ((s: unknown) => void) | null } = {
  elements: [],
  selected: [],
  onSelect: null,
};
vi.mock("../topology/graph", async (importOriginal) => {
  const real = await importOriginal<typeof import("../topology/graph")>();
  return {
    ...real,
    drawGraph: (_el: HTMLElement, elements: unknown[], onSelect: (s: unknown) => void) => {
      drawn.elements.push(elements);
      drawn.onSelect = onSelect;
      return { destroy: () => undefined, select: (s: unknown) => drawn.selected.push(s), cy: {} };
    },
  };
});

const THEME = {
  text: "#111111",
  background: "#ffffff",
  node: "#3b82c4",
  nodeLine: "#1c4f80",
  manifest: "#b7a46a",
  manifestLine: "#7a6a2f",
  edge: "#7c8794",
  critical: "#c2410c",
  measured: "#d9822b",
  measuredLine: "#8a4b0c",
  selected: "#0b5cad",
  high: "#c46b17",
  sli: "#287548",
  noData: "#b9c5cb",
};
const rgb = (hex: string) => {
  const n = parseInt(hex.slice(1), 16);
  return `rgb(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255})`;
};

/** The contract's example map: checkout (critical, 2 critical + 3 high failure modes, 2 SLIs,
 *  p95 612.4 ms, 7.8% errors), payment (critical, 1 + 1, 1 SLI) and kafka (no spans, nothing). */
const data = () => example("getServiceMap") as unknown as ServiceMapData;

function drawn_(overlay: Overlay) {
  return cytoscape({ headless: true, styleEnabled: true, elements: mapElements(data(), overlay), style: stylesheet(THEME, false) });
}
const style = (cy: cytoscape.Core, id: string, prop: string) => cy.getElementById(id).style(prop);
const label = (cy: cytoscape.Core, id: string) => cy.getElementById(id).data("label");

describe("each overlay styles the nodes from the API's values", () => {
  it("criticality: critical services in the critical colour, the score and the word in the label", () => {
    const cy = drawn_("criticality");
    expect(style(cy, "service:checkout", "background-color")).toBe(rgb(THEME.critical));
    expect(label(cy, "service:checkout")).toBe("checkout 1.00 (critical)");
    expect(label(cy, "service:payment")).toBe("payment 0.92 (critical)");
    expect(style(cy, "service:kafka", "background-color")).toBe(rgb(THEME.node));
    expect(label(cy, "service:kafka")).toBe("kafka 0.31");
  });

  it("p95 latency: the value in the label; a service without spans dashed in the no-data colour", () => {
    const cy = drawn_("latency");
    expect(label(cy, "service:checkout")).toBe("checkout · p95 612 ms");
    expect(label(cy, "service:payment")).toBe("payment · p95 188 ms");
    expect(style(cy, "service:checkout", "background-color")).toBe(rgb(THEME.node));
    expect(label(cy, "service:kafka")).toBe("kafka · no spans");
    expect(style(cy, "service:kafka", "background-color")).toBe(rgb(THEME.noData));
    expect(style(cy, "service:kafka", "border-style")).toBe("dashed");
  });

  it("error rate: the rate in the label; a service with errors in the high colour", () => {
    const cy = drawn_("errors");
    expect(label(cy, "service:checkout")).toBe("checkout · 7.8% errors");
    expect(label(cy, "service:payment")).toBe("payment · 5.1% errors");
    expect(style(cy, "service:checkout", "background-color")).toBe(rgb(THEME.high));
    expect(style(cy, "service:kafka", "background-color")).toBe(rgb(THEME.noData));
  });

  it("failure modes: a badge with the Critical and High counts; the worst band colours the node", () => {
    const cy = drawn_("failure_modes");
    expect(label(cy, "service:checkout")).toBe("checkout · 2 critical, 3 high");
    expect(label(cy, "service:payment")).toBe("payment · 1 critical, 1 high");
    expect(style(cy, "service:checkout", "background-color")).toBe(rgb(THEME.critical));
    expect(label(cy, "service:kafka")).toBe("kafka");
    expect(style(cy, "service:kafka", "background-color")).toBe(rgb(THEME.node));
  });

  it("SLI measurement points: the count in the label; measured services in the SLI colour with a thick border", () => {
    const cy = drawn_("sli");
    expect(label(cy, "service:checkout")).toBe("checkout · 2 SLIs");
    expect(label(cy, "service:payment")).toBe("payment · 1 SLI");
    expect(style(cy, "service:checkout", "background-color")).toBe(rgb(THEME.sli));
    expect(style(cy, "service:checkout", "border-width")).toBe("4px");
    expect(style(cy, "service:kafka", "background-color")).toBe(rgb(THEME.node));
  });
});

describe("edges and legend", () => {
  it("draws sync calls solid, async calls dashed and a conflicted call in the warning colour", () => {
    const cy = drawn_("criticality");
    const pay = "CALLS|service:checkout|service:payment";
    const kafka = "CALLS|service:checkout|service:kafka";
    expect(style(cy, pay, "line-style")).toBe("solid");
    expect(style(cy, pay, "line-color")).toBe(rgb(THEME.measured));
    expect(style(cy, kafka, "line-style")).toBe("dashed");
    expect(style(cy, kafka, "line-color")).toBe(rgb(THEME.edge));
  });

  it("keeps a proposed async call dashed and a proposed sync call solid, only fading them", () => {
    const d = data();
    for (const e of d.edges) e.status = "proposed";
    const cy = cytoscape({ headless: true, styleEnabled: true, elements: mapElements(d, "criticality"), style: stylesheet(THEME, false) });
    const kafka = "CALLS|service:checkout|service:kafka";
    const pay = "CALLS|service:checkout|service:payment";
    expect(style(cy, kafka, "line-style")).toBe("dashed");
    expect(style(cy, pay, "line-style")).toBe("solid");
    expect(style(cy, kafka, "opacity")).toBe("0.55");
  });

  it("names every encoding in use, and only those", () => {
    const keys = legend(data(), "failure_modes").map((l) => l.cls);
    expect(keys).toEqual(expect.arrayContaining(["fm-critical", "fm-none", "sync", "async", "conflicted"]));
    expect(keys).not.toContain("fm-high"); // both services with modes have a Critical one
    expect(keys).not.toContain("sli-measured");
    for (const cls of keys) expect(mapElements(data(), "failure_modes").some((e) => String(e.classes).split(" ").includes(cls))).toBe(true);
  });
});

describe("the map component", () => {
  beforeEach(() => {
    drawn.elements = [];
    drawn.selected = [];
    drawn.onSelect = null;
    window.history.replaceState({}, "", "/projects/p1/stages/topology");
  });
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
  });

  it("lets a keyboard user pick a service from the list, and keeps the selection in the URL", async () => {
    mockApi(() => undefined);
    const onSelect = vi.fn();
    render(<ServiceMap api={createApiClient()} projectId="p1" onSelect={onSelect} />);
    const list = within(await screen.findByRole("list", { name: "Services on the map" }));
    const payment = list.getByRole("button", { name: "payment 0.92 (critical)" });
    payment.focus();
    expect(document.activeElement).toBe(payment);
    fireEvent.click(payment);
    expect(payment.getAttribute("aria-pressed")).toBe("true");
    expect(window.location.search).toBe("?service=service%3Apayment");
    expect(onSelect).toHaveBeenCalledWith({ type: "node", id: "service:payment" });
    await waitFor(() => expect(drawn.selected.at(-1)).toEqual({ type: "node", id: "service:payment" }));
  });

  it("reopens the selection from a link", async () => {
    window.history.replaceState({}, "", "/projects/p1/stages/topology?service=service%3Akafka");
    mockApi(() => undefined);
    const onSelect = vi.fn();
    render(<ServiceMap api={createApiClient()} projectId="p1" onSelect={onSelect} />);
    const list = within(await screen.findByRole("list", { name: "Services on the map" }));
    expect(list.getByRole("button", { name: "kafka 0.31" }).getAttribute("aria-pressed")).toBe("true");
    await waitFor(() => expect(onSelect).toHaveBeenCalledWith({ type: "node", id: "service:kafka" }));
  });

  it("switches lens and overlay, asking the API for the lens", async () => {
    const mock = mockApi(() => undefined);
    render(<ServiceMap api={createApiClient()} projectId="p1" />);
    await screen.findByRole("list", { name: "Services on the map" });
    fireEvent.click(screen.getByRole("button", { name: "Everything seen" }));
    await waitFor(() => expect(mock.calls.filter((c) => c === "GET /api/projects/p1/service-map")).toHaveLength(2));
    fireEvent.change(screen.getByLabelText("Overlay"), { target: { value: "sli" } });
    expect(await screen.findByRole("button", { name: "checkout · 2 SLIs" })).toBeTruthy();
    expect(within(screen.getByRole("list", { name: "Legend" })).getByText("An SLI is measured here")).toBeTruthy();
  });
});

describe("performance (the S3.6 budget kept)", () => {
  it("lays out a 200-service map with its calls in under 2 seconds", async () => {
    const { LAYOUT } = await import("../topology/graph");
    const nodes = Array.from({ length: 200 }, (_, i) => ({
      id: `service:s${i}`,
      name: `s${i}`,
      status: "verified" as const,
      on_journey: i % 3 !== 0,
      criticality: i % 3 === 0 ? null : { label: i % 7 === 0 ? ("critical" as const) : ("not_critical" as const), score: 0.5 },
      requests: 100,
      error_rate: 0.01,
      p95_ms: 120,
      failure_modes: { critical: i % 11 === 0 ? 1 : 0, high: i % 5 === 0 ? 2 : 0 },
      sli_points: i % 13 === 0 ? 1 : 0,
    }));
    const edges = nodes.flatMap((n, i) =>
      [1, 7].map((k) => ({
        id: `CALLS|${n.id}|service:s${(i + k) % 200}`,
        from: n.id,
        to: `service:s${(i + k) % 200}`,
        mode: (k === 7 ? "async" : "sync") as "sync" | "async",
        protocol: "grpc",
        status: "verified" as const,
        conflicted: i % 17 === 0,
      })),
    );
    const started = performance.now();
    const cy = cytoscape({ headless: true, elements: mapElements({ lens: "all", journey_available: true, nodes, edges }, "failure_modes") });
    cy.layout({ ...LAYOUT }).run();
    const elapsed = performance.now() - started;
    expect(cy.nodes().length).toBe(200);
    expect(cy.edges().length).toBe(400);
    cy.destroy();
    expect(elapsed).toBeLessThan(2000);
  });
});
