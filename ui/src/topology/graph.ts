// The Cytoscape.js drawing of the service graph. Kept apart from the React view so the view can be
// tested without a canvas.
import cytoscape, { type Core, type ElementDefinition } from "cytoscape";
import { THEME_EVENT } from "../shell/theme";
import type { Selection } from "./model";

export interface GraphHandle {
  destroy(): void;
  /** Highlight a node or edge (an evidence selection highlights nothing). */
  select(selection: Selection): void;
  /** The Cytoscape instance, for tests. */
  cy: Core;
}

/** The page's own colours, so the drawing follows the light or dark theme. Cytoscape cannot read
 *  CSS variables, so the values of the `--map-*` tokens (tokens.css, S13.1) are read at draw time. */
export interface Theme {
  text: string;
  background: string;
  node: string;
  nodeLine: string;
  manifest: string;
  manifestLine: string;
  edge: string;
  critical: string;
  measured: string;
  measuredLine: string;
  selected: string;
  /** S13.4 map overlays. */
  high: string;
  sli: string;
  noData: string;
}

/** Read the colours the page is using now. */
export function currentTheme(container: HTMLElement): Theme {
  const root = getComputedStyle(document.documentElement);
  const token = (name: string) => root.getPropertyValue(name).trim();
  return {
    text: getComputedStyle(container).color,
    background: getComputedStyle(document.body).backgroundColor,
    node: token("--map-node"),
    nodeLine: token("--map-node-line"),
    manifest: token("--map-manifest"),
    manifestLine: token("--map-manifest-line"),
    edge: token("--map-edge"),
    critical: token("--map-critical"),
    measured: token("--map-measured"),
    measuredLine: token("--map-measured-line"),
    selected: token("--map-selected"),
    high: token("--map-high"),
    sli: token("--map-sli"),
    noData: token("--map-nodata"),
  };
}

/** The drawing's styles. Mid-tone colours read on a light and a dark page; label colours follow the page. */
export function stylesheet(theme: Theme, large: boolean): cytoscape.StylesheetJson {
  const textColor = theme.text;
  return [
    {
      selector: "node",
      style: {
        label: "data(label)",
        "font-size": 11,
        color: textColor,
        "text-valign": "bottom",
        "text-margin-y": 4,
        "background-color": theme.node,
        "border-width": 2,
        "border-color": theme.nodeLine,
        width: 22,
        height: 22,
      },
    },
    // A service only a manifest declares is drawn hollow-ish and dashed: nobody has observed it.
    { selector: "node.source-manifest", style: { "background-color": theme.manifest, "border-style": "dashed", "border-color": theme.manifestLine } },
    // A service labelled critical on the service view (the label also says so, not colour alone).
    { selector: "node.critical", style: { "background-color": theme.critical } },
    {
      selector: "edge",
      style: {
        width: 2,
        "line-color": theme.edge,
        "target-arrow-color": theme.edge,
        "target-arrow-shape": "triangle",
        // Curved edges are nicer but cost much more to draw; past this size straight ones keep the
        // screen quick (S3.6: 200 nodes in under 2 s).
        "curve-style": large ? "straight" : "bezier",
        label: "data(label)",
        "font-size": 9,
        color: textColor,
        "text-background-color": theme.background,
        "text-background-opacity": 0.8,
        "text-background-padding": "1px",
      },
    },
    // Synchronous: a solid line. Asynchronous: dashed, with a different arrow head and the word.
    { selector: "edge.sync", style: { "line-style": "solid" } },
    { selector: "edge.async", style: { "line-style": "dashed", "line-dash-pattern": [8, 5], "target-arrow-shape": "triangle-backcurve" } },
    // Declared-only is a modifier: it fades the edge and, for a synchronous one, dots the line. It
    // must never take the dashes off an asynchronous edge, which is how async is told from sync.
    { selector: "edge.declared-only", style: { opacity: 0.6 } },
    { selector: "edge.sync.declared-only", style: { "line-style": "dotted" } },
    // Where an SLI is measured: the one node a card is about.
    { selector: "node.measured", style: { "background-color": theme.measured, "border-color": theme.measuredLine, width: 30, height: 30, "font-weight": "bold" } },
    { selector: "edge.conflicted", style: { width: 5, "line-color": theme.measured, "target-arrow-color": theme.measured } },
    // S13.4 shared map overlays: the label says the value; the colour repeats it.
    { selector: "node.crit-critical, node.fm-critical", style: { "background-color": theme.critical } },
    { selector: "node.fm-high, node.has-errors", style: { "background-color": theme.high } },
    { selector: "node.sli-measured", style: { "background-color": theme.sli, "border-width": 4, "border-color": theme.sli } },
    { selector: "node.no-data, node.crit-unknown", style: { "background-color": theme.noData, "border-style": "dashed" } },
    { selector: "node.off-journey", style: { opacity: 0.5 } },
    { selector: "node.proposed", style: { "border-style": "dotted", "border-width": 3 } },
    // A proposed call is faded, never re-dashed: solid and dashed must keep saying sync and async.
    { selector: "edge.proposed", style: { opacity: 0.55 } },
    { selector: ":selected", style: { "border-width": 4, "border-color": theme.selected, "overlay-opacity": 0.15, "overlay-color": theme.selected } },
  ];
}

/** The force layout, tuned: enough iterations to untangle a few hundred services, few enough to be quick. */
export const LAYOUT = {
  name: "cose",
  animate: false,
  randomize: true,
  numIter: 250,
  nodeRepulsion: () => 40000,
  idealEdgeLength: () => 140,
  nodeOverlap: 20,
} as const;

/** Draw the graph in `container`. Throws if the browser cannot draw it (no canvas). */
export function drawGraph(
  container: HTMLElement,
  elements: ElementDefinition[],
  onSelect: (selection: Selection) => void,
): GraphHandle {
  performance.mark("topology-draw-start");
  const large = elements.length > 150;
  const cy = cytoscape({
    container,
    elements,
    style: stylesheet(currentTheme(container), large),
    layout: { ...LAYOUT },
    minZoom: 0.2,
    maxZoom: 3,
    // Scrolling the page must not be hijacked by the graph.
    userZoomingEnabled: false,
  });
  // Follow the page when the colour scheme changes.
  const media = typeof window.matchMedia === "function" ? window.matchMedia("(prefers-color-scheme: dark)") : null;
  const restyle = () => cy.style(stylesheet(currentTheme(container), large));
  media?.addEventListener("change", restyle);
  window.addEventListener(THEME_EVENT, restyle);
  performance.mark("topology-draw-end");
  performance.measure("topology-draw", "topology-draw-start", "topology-draw-end");
  // Tapping the empty canvas clears the selection.
  cy.on("tap", (event) => {
    if (event.target === cy) onSelect(null);
  });
  cy.on("tap", "node", (event) => onSelect({ type: "node", id: event.target.id() }));
  cy.on("tap", "edge", (event) => onSelect({ type: "edge", id: event.target.id() }));
  return {
    cy,
    destroy: () => {
      media?.removeEventListener("change", restyle);
      window.removeEventListener(THEME_EVENT, restyle);
      cy.destroy();
    },
    select: (selection) => {
      cy.elements().unselect();
      if (selection && selection.type !== "evidence") cy.getElementById(selection.id).select();
    },
  };
}
