import cytoscape from "cytoscape";
import { describe, expect, it } from "vitest";
import { stylesheet } from "./graph";
import { toElements, toModel } from "./model";
import { call, topology } from "../test-support/topology";

// The classes the model gives an edge only mean something if the stylesheet turns them into a
// different line. These tests build a real (headless) Cytoscape with the real stylesheet and read
// the computed styles, so the legend ("solid / dashed / faded / thick") is held to what is drawn.
function drawn(light = true, large = false) {
  const t = topology();
  // Add an async edge that is observed, and a sync declared-only one, to cover every combination.
  t.nodes.push({ kind: "service", id: "service:cart", name: "cart", body: { id: "service:cart", name: "cart", envelope: { source: "trace", confidence: 0.9, evidence_ref: "evidence:trace:1", stage: "topology", status: "proposed", created_at: 1 } } });
  t.edges.push(call("checkout", "cart", { mode: "async", count: 7, protocol: "kafka" }));
  t.edges.push(call("payment", "cart", { count: 0, env: { source: "manifest", confidence: 0.7 } }));
  const map = { node: "#3b82c4", nodeLine: "#1c4f80", manifest: "#b7a46a", manifestLine: "#7a6a2f", edge: "#7c8794", critical: "#c2410c", measured: "#d9822b", measuredLine: "#8a4b0c", selected: "#0b5cad", high: "#c46b17", sli: "#287548", noData: "#b9c5cb" };
  const theme = light ? { text: "#111111", background: "#ffffff", ...map } : { text: "#eeeeee", background: "#14181d", ...map };
  return cytoscape({ headless: true, styleEnabled: true, elements: toElements(toModel(t)), style: stylesheet(theme, large) });
}

const style = (cy: cytoscape.Core, id: string, prop: string) => cy.getElementById(id).style(prop);
const SYNC = "CALLS|service:checkout|service:payment"; // conflicted, sync
const ASYNC_DECLARED = "CALLS|service:checkout|service:kafka"; // async and declared-only
const ASYNC_SEEN = "CALLS|service:checkout|service:cart"; // async, observed
const SYNC_DECLARED = "CALLS|service:payment|service:cart"; // sync and declared-only

describe("what is drawn", () => {
  it("draws a synchronous call solid and an asynchronous one dashed", () => {
    const cy = drawn();
    expect(style(cy, SYNC, "line-style")).toBe("solid");
    expect(style(cy, ASYNC_SEEN, "line-style")).toBe("dashed");
  });

  it("keeps an asynchronous call dashed even when it is declared only", () => {
    const cy = drawn();
    expect(style(cy, ASYNC_DECLARED, "line-style")).toBe("dashed");
    expect(style(cy, ASYNC_DECLARED, "opacity")).toBe("0.6");
  });

  it("dots a synchronous declared-only call and fades it", () => {
    const cy = drawn();
    expect(style(cy, SYNC_DECLARED, "line-style")).toBe("dotted");
    expect(style(cy, SYNC_DECLARED, "opacity")).toBe("0.6");
  });

  it("gives async a different arrow head from sync", () => {
    const cy = drawn();
    expect(style(cy, ASYNC_SEEN, "target-arrow-shape")).not.toBe(style(cy, SYNC, "target-arrow-shape"));
  });

  it("makes a conflicted call thick and orange, and labels it", () => {
    const cy = drawn();
    expect(Number.parseFloat(style(cy, SYNC, "width"))).toBeGreaterThan(Number.parseFloat(style(cy, SYNC_DECLARED, "width")));
    expect(style(cy, SYNC, "line-color")).not.toBe(style(cy, SYNC_DECLARED, "line-color"));
    expect(style(cy, SYNC, "label")).toContain("conflict");
  });

  it("labels an asynchronous call, declared only or not", () => {
    const cy = drawn();
    expect(style(cy, ASYNC_SEEN, "label")).toContain("async");
    expect(style(cy, ASYNC_DECLARED, "label")).toContain("async");
  });

  it("draws a manifest-only service differently from one seen in traces", () => {
    const cy = drawn();
    expect(style(cy, "service:kafka", "border-style")).toBe("dashed");
    expect(style(cy, "service:payment", "border-style")).toBe("solid");
  });

  it("keeps the label readable on a dark page: the label background follows the page", () => {
    const light = drawn(true);
    const dark = drawn(false);
    expect(style(light, SYNC, "text-background-color")).toBe("rgb(255,255,255)");
    expect(style(dark, SYNC, "text-background-color")).toBe("rgb(20,24,29)");
    expect(style(dark, SYNC, "color")).toBe("rgb(238,238,238)");
    expect(style(dark, SYNC, "text-background-color")).not.toBe(style(dark, SYNC, "color"));
  });

  it("uses straight edges on a large graph and curved ones on a small one", () => {
    expect(style(drawn(true, true), SYNC, "curve-style")).toBe("straight");
    expect(style(drawn(true, false), SYNC, "curve-style")).toBe("bezier");
  });
});

describe("map colours come from the theme (S13.1)", () => {
  it("draws a critical service in the theme's critical colour and others in the node colour", () => {
    const map = { node: "#3b82c4", nodeLine: "#1c4f80", manifest: "#b7a46a", manifestLine: "#7a6a2f", edge: "#7c8794", critical: "#c2410c", measured: "#d9822b", measuredLine: "#8a4b0c", selected: "#0b5cad", high: "#c46b17", sli: "#287548", noData: "#b9c5cb" };
    const cy = cytoscape({
      headless: true,
      styleEnabled: true,
      elements: [
        { group: "nodes", data: { id: "a", label: "a" }, classes: "critical" },
        { group: "nodes", data: { id: "b", label: "b" }, classes: "not-critical" },
      ],
      style: stylesheet({ text: "#111111", background: "#ffffff", ...map }, false),
    });
    expect(cy.getElementById("a").style("background-color")).toBe("rgb(194,65,12)");
    expect(cy.getElementById("b").style("background-color")).toBe("rgb(59,130,196)");
  });
});
