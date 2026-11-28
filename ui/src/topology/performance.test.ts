import cytoscape from "cytoscape";
import { describe, expect, it } from "vitest";
import { bigTopology } from "../test-support/topology";
import { LAYOUT } from "./graph";
import { toElements, toModel } from "./model";

// S3.6: 200 nodes render in under 2 s. A browser's drawing cannot be measured here, so this times
// the part that dominates it, the model and the force layout, with the real library and the layout
// the screen uses (headless: no canvas). The painting itself is checked in a browser by hand.
describe("200 services", () => {
  it("are laid out, with their edges, in under 2 seconds", () => {
    const started = performance.now();
    const elements = toElements(toModel(bigTopology(200)));
    const cy = cytoscape({ headless: true, elements });
    cy.layout({ ...LAYOUT }).run();
    const elapsed = performance.now() - started;
    expect(cy.nodes().length).toBe(200);
    expect(cy.edges().length).toBeGreaterThan(300);
    // Every node got a position.
    expect(cy.nodes().toArray().every((n) => Number.isFinite(n.position("x")) && Number.isFinite(n.position("y")))).toBe(true);
    cy.destroy();
    expect(elapsed).toBeLessThan(2000);
  });
});
