// S13.4: the one service map every design step adds to, drawn with the existing Cytoscape view
// (`topology/graph`). Two lenses (this journey, everything seen); five overlays, each from the API;
// a legend naming every encoding in use; services reachable and selectable with the keyboard; the
// selection kept in the URL (`?service=`), so a link reopens it.
import { useEffect, useMemo, useRef, useState } from "react";
import type { ApiClient } from "../api/client";
import { asApiError, ok, useLoad } from "../load";
import { drawGraph } from "../topology/graph";
import type { Selection } from "../topology/model";
import { LENSES, type Lens, OVERLAYS, type Overlay, type ServiceMapData, legend, mapElements, nodeFace } from "./model";

const PARAM = "service";

/** The service selected in the URL, if any. */
export function selectedFromUrl(): string | null {
  return new URLSearchParams(window.location.search).get(PARAM);
}

function writeSelection(id: string | null) {
  const url = new URL(window.location.href);
  if (id) url.searchParams.set(PARAM, id);
  else url.searchParams.delete(PARAM);
  window.history.replaceState(window.history.state, "", `${url.pathname}${url.search}`);
}

export function ServiceMap({
  api,
  projectId,
  title = "Service map",
  defaultLens = "journey",
  defaultOverlay = "criticality",
  compact = false,
  onSelect,
}: {
  api: ApiClient;
  projectId: string;
  title?: string;
  defaultLens?: Lens;
  defaultOverlay?: Overlay;
  /** A smaller map without the service list (the overview). */
  compact?: boolean;
  /** Told about every selection, a service or a call. */
  onSelect?: (selection: Selection) => void;
}) {
  const [lens, setLens] = useState<Lens>(defaultLens);
  const [overlay, setOverlay] = useState<Overlay>(defaultOverlay);
  const [selected, setSelected] = useState<Selection>(() => {
    const id = selectedFromUrl();
    return id ? { type: "node", id } : null;
  });
  const loaded = useLoad<ServiceMapData>(`map:${projectId}:${lens}`, () =>
    ok(api.GET("/api/projects/{projectId}/service-map", { params: { path: { projectId }, query: { lens } } })),
  );
  const map = loaded.state === "ready" ? loaded.value : null;
  const elements = useMemo(() => (map ? mapElements(map, overlay) : []), [map, overlay]);
  const container = useRef<HTMLDivElement>(null);
  const handle = useRef<ReturnType<typeof drawGraph> | null>(null);
  const [drawError, setDrawError] = useState<string | null>(null);

  const choose = (s: Selection) => {
    setSelected(s);
    // Services are kept in the link; a call is highlighted but not linked.
    if (s?.type === "node") writeSelection(s.id);
    onSelect?.(s);
  };

  useEffect(() => {
    const el = container.current;
    if (!el || elements.length === 0) return;
    try {
      handle.current = drawGraph(el, elements, choose);
      setDrawError(null);
    } catch (e) {
      setDrawError(e instanceof Error ? e.message : String(e));
    }
    return () => {
      handle.current?.destroy();
      handle.current = null;
    };
    // `choose` only writes state and the URL; redrawing on its identity would loop.
  }, [elements]);

  useEffect(() => {
    if (selected) handle.current?.select(selected);
  }, [selected, elements]);

  // A selection in the link tells the screen too, once the map is there.
  useEffect(() => {
    if (map && selected?.type === "node" && map.nodes.some((n) => n.id === selected.id)) onSelect?.(selected);
  }, [map]);

  const keys = map ? legend(map, overlay) : [];
  const picked = selected?.type === "node" ? map?.nodes.find((n) => n.id === selected.id) : undefined;
  return (
    <section aria-label={title} className={compact ? "service-map compact" : "service-map"}>
      <div className="map-head">
        <h3>{title}</h3>
        <div className="seg" role="group" aria-label="Lens">
          {LENSES.map((l) => (
            <button key={l.id} type="button" aria-pressed={lens === l.id} onClick={() => setLens(l.id)}>
              {l.label}
            </button>
          ))}
        </div>
        <label className="map-overlay">
          Overlay
          <select value={overlay} onChange={(e) => setOverlay(e.target.value as Overlay)}>
            {OVERLAYS.map((o) => (
              <option key={o.id} value={o.id}>
                {o.label}
              </option>
            ))}
          </select>
        </label>
      </div>
      {loaded.state === "loading" && <p className="muted">Loading the map…</p>}
      {loaded.state === "error" && (
        <p className="muted">The map is not available: {asApiError(loaded.error, "").message}</p>
      )}
      {map && map.nodes.length === 0 && (
        <p className="muted">
          {lens === "journey" && !map.journey_available
            ? "No service view yet: describe the journey and bring in traces, then the map shows its services."
            : "No services seen yet."}
        </p>
      )}
      {map && map.nodes.length > 0 && (
        <>
          <div
            ref={container}
            className="map-canvas"
            role="img"
            aria-label={`${title}: ${map.nodes.length} services and ${map.edges.length} calls, ${OVERLAYS.find((o) => o.id === overlay)?.label}. The list below shows the same.`}
          />
          {drawError && (
            <p role="alert" className="problem">
              The map could not be drawn here ({drawError}). The list below shows the same.
            </p>
          )}
          <ul className="map-legend" aria-label="Legend">
            {keys.map((k) => (
              <li key={k.cls} data-key={k.cls}>
                <span className={`swatch ${k.cls}`} aria-hidden="true" />
                {k.text}
              </li>
            ))}
          </ul>
          <ul className="map-nodes" aria-label="Services on the map">
            {map.nodes.map((n) => {
              const face = nodeFace(n, overlay);
              return (
                <li key={n.id}>
                  <button
                    type="button"
                    aria-pressed={selected?.type === "node" && selected.id === n.id}
                    data-cls={face.cls}
                    onClick={() => choose({ type: "node", id: n.id })}
                  >
                    {face.label}
                  </button>
                </li>
              );
            })}
          </ul>
          {picked && !compact && (
            <p className="map-picked" role="status">
              Selected: <strong>{picked.name}</strong>
              {picked.on_journey ? "" : " (not on this journey)"}
            </p>
          )}
        </>
      )}
    </section>
  );
}
