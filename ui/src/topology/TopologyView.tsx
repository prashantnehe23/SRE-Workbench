import { FactBadges, factFrame } from "../trust/Trust";
import { useEffect, useMemo, useRef, useState } from "react";
import type { ApiClient } from "../api/client";
import { ok, useLoad } from "../load";
import { drawGraph } from "./graph";
import { describe, type Detail, type Selection, toElements, toModel, type Topology } from "./model";

function sameSelection(a: Selection, b: Selection): boolean {
  return a?.type === b?.type && a?.id === b?.id;
}

function FactPanel({ detail, onOpenEvidence }: { detail: Detail; onOpenEvidence: (id: string) => void }) {
  return (
    <section aria-label={`Facts: ${detail.title}`} className="fact-panel">
      <h3>{detail.title}</h3>
      <dl>
        {detail.facts.map((f) => (
          <div key={f.label}>
            <dt>{f.label}</dt>
            <dd>
              {f.label === "Evidence" && detail.evidence ? (
                <a
                  href={`#${detail.evidence.id}`}
                  onClick={(event) => {
                    event.preventDefault();
                    if (detail.evidence) onOpenEvidence(detail.evidence.id);
                  }}
                >
                  {f.value}
                </a>
              ) : (
                f.value
              )}
            </dd>
          </div>
        ))}
      </dl>
      {detail.notices.map((n) => (
        <p key={n} className="notice">
          {n}
        </p>
      ))}
      {detail.conflicts.map((c) => (
        <div key={c.id} className="conflict" role="note">
          <strong>Sources disagree.</strong> {c.reason}
          {c.losing && (
            <>
              {" "}
              Superseded claim:{" "}
              <a
                href={`#${c.losing.id}`}
                onClick={(event) => {
                  event.preventDefault();
                  if (c.losing) onOpenEvidence(c.losing.id);
                }}
              >
                {c.losing.name}
              </a>
            </>
          )}
        </div>
      ))}
    </section>
  );
}

function Loaded({ topology }: { topology: Topology }) {
  const model = useMemo(() => toModel(topology), [topology]);
  const elements = useMemo(() => toElements(model), [model]);
  const [selected, setSelected] = useState<Selection>(null);
  const [drawError, setDrawError] = useState<string | null>(null);
  const container = useRef<HTMLDivElement | null>(null);
  const handle = useRef<ReturnType<typeof drawGraph> | null>(null);

  useEffect(() => {
    const el = container.current;
    if (!el || elements.length === 0) return;
    try {
      handle.current = drawGraph(el, elements, setSelected);
      setDrawError(null);
    } catch (error) {
      setDrawError(error instanceof Error ? error.message : "The graph could not be drawn.");
    }
    return () => {
      handle.current?.destroy();
      handle.current = null;
    };
  }, [elements]);

  useEffect(() => {
    handle.current?.select(selected);
  }, [selected]);

  const detail = describe(topology, selected);
  const conflictedCount = model.calls.filter((c) => c.conflicted).length;

  return (
    <div className="topology">
      <p className="legend">
        Solid line: synchronous call. Dashed line: asynchronous (labelled <em>async</em>). Thick orange line: sources disagree (
        <em>conflict</em>). Faded line (dotted if synchronous, still dashed if asynchronous): declared in a manifest, never seen in traces (tagged <em>declared only</em> in the list of calls). Dashed, tan node: a
        service only a manifest declares.
      </p>
      <p>
        {model.services.length} services, {model.calls.length} calls, {conflictedCount} in conflict.
      </p>
      <div className="topology-body">
        <div
          ref={container}
          className="topology-graph"
          role="img"
          aria-label={`Service graph with ${model.services.length} services and ${model.calls.length} calls. The lists below show the same facts.`}
        />
        <aside aria-label="Selected fact" className="topology-side">
          {drawError && (
            <p role="alert" className="problem">
              The graph could not be drawn here ({drawError}). The lists below show the same facts.
            </p>
          )}
          {detail ? (
            <FactPanel detail={detail} onOpenEvidence={(id) => setSelected({ type: "evidence", id })} />
          ) : (
            <p className="muted">Click a service or a call to see its facts: source, confidence and evidence.</p>
          )}
        </aside>
      </div>
      <h3>Services</h3>
      <ul aria-label="Services" className="fact-list">
        {model.services.map((s) => (
          <li key={s.id} {...factFrame(s.envelope.status, s.id)}>
            <button
              type="button"
              aria-pressed={sameSelection(selected, { type: "node", id: s.id })}
              onClick={() => setSelected({ type: "node", id: s.id })}
            >
              {s.name}
            </button>
            <FactBadges envelope={s.envelope} />
          </li>
        ))}
      </ul>
      <h3>Calls</h3>
      <ul aria-label="Calls" className="fact-list">
        {model.calls.map((c) => (
          <li key={c.id} data-conflicted={c.conflicted} data-declared-only={c.declaredOnly} {...factFrame(c.envelope.status, c.id)}>
            <button
              type="button"
              aria-pressed={sameSelection(selected, { type: "edge", id: c.id })}
              onClick={() => setSelected({ type: "edge", id: c.id })}
            >
              {c.fromName} → {c.toName}
            </button>
            <span className="muted">
              {" "}
              {c.protocol}, {c.mode}
              {c.callCount === null ? "" : `, ${c.callCount} calls`}
            </span>
            {c.mode === "async" && <span className="tag">async</span>}
            {c.conflicted && <span className="tag tag-conflict">conflict</span>}
            {c.declaredOnly && <span className="tag">declared only</span>}
            <FactBadges envelope={c.envelope} />
          </li>
        ))}
      </ul>
    </div>
  );
}

export function TopologyView({ api, projectId }: { api: ApiClient; projectId: string }) {
  const loaded = useLoad<Topology>(`topology:${projectId}`, () =>
    ok(api.GET("/api/projects/{projectId}/graph/topology", { params: { path: { projectId } } })),
  );
  return (
    <section aria-label="Topology">
      <h2>Topology</h2>
      {loaded.state === "loading" && <p>Loading the service graph…</p>}
      {loaded.state === "error" && (
        <p role="alert" className="problem">
          <strong>{loaded.error.code}</strong>: {loaded.error.message}
        </p>
      )}
      {loaded.state === "ready" && loaded.value.nodes.length === 0 && (
        <p>No topology yet. It appears once the topology stage has run.</p>
      )}
      {loaded.state === "ready" && loaded.value.nodes.length > 0 && <Loaded topology={loaded.value} />}
    </section>
  );
}
