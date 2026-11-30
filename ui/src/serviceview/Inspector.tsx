// S13.5 (partial, UI only): the service inspector. For the service selected on the map: its
// criticality label and "criticality score" (R20) with each input drawn as a bar, its calls in and
// out with protocol and mode, and its evidence. TRADEOFFS (PROGRESS): p95, error rate and request
// rate come from the map; timeouts, retries and fallbacks (E4), the conflict view and links to the
// service's failure modes are not here yet.
import type { ServiceViewData } from "../api/types";
import { Computed, EvidenceChip } from "../trust/Trust";
import { INPUT_TEXT, labelLine, score } from "./model";

type Inputs = ServiceViewData["services"][number]["inputs"];

export function Inspector({ view, serviceId }: { view: ServiceViewData; serviceId: string | null }) {
  const s = view.services.find((x) => x.service.id === serviceId);
  if (!serviceId) return <p className="muted">Select a service on the map to inspect it.</p>;
  if (!s) return <p className="muted">That service is not on this journey's service view.</p>;
  const name = (id: string) => view.services.find((x) => x.service.id === id)?.service.name ?? id.replace(/^service:/, "");
  const calls = (dir: "out" | "in") =>
    view.edges.filter((e) => (dir === "out" ? e.from === s.service.id : e.to === s.service.id));
  const mode = (e: ServiceViewData["edges"][number]) => ((e.body as { mode?: string }).mode === "async" ? "async" : "sync");
  const protocol = (e: ServiceViewData["edges"][number]) => (e.body as { protocol?: string }).protocol ?? "";
  return (
    <section aria-label={`Inspector: ${s.service.name}`} className="inspector card">
      <h3>{s.service.name}</h3>
      <p>
        {labelLine(s)} · <Computed label="criticality score">{score(s.score)}</Computed> · {s.traces} journey traces
      </p>
      <dl className="inputs">
        {(Object.keys(INPUT_TEXT) as (keyof Inputs)[]).map((k) => (
          <div key={k}>
            <dt>{INPUT_TEXT[k]}</dt>
            <dd>
              {/* The value is the server's (0 to 1); the bar only draws it. */}
              <meter min={0} max={1} value={s.inputs[k].value} aria-label={INPUT_TEXT[k]} /> <span className="muted">{s.inputs[k].basis}</span>
            </dd>
          </div>
        ))}
      </dl>
      <h4>Calls out</h4>
      {calls("out").length === 0 ? (
        <p className="muted">None on this journey.</p>
      ) : (
        <ul>
          {calls("out").map((e) => (
            <li key={e.id}>
              → {name(e.to)} ({protocol(e)}, {mode(e)})
            </li>
          ))}
        </ul>
      )}
      <h4>Called by</h4>
      {calls("in").length === 0 ? (
        <p className="muted">Nobody on this journey (it is the entry point, or only called from outside it).</p>
      ) : (
        <ul>
          {calls("in").map((e) => (
            <li key={e.id}>
              {name(e.from)} → ({protocol(e)}, {mode(e)})
            </li>
          ))}
        </ul>
      )}
      <h4>Evidence</h4>
      <p className="ev-list">
        {s.evidence.length === 0 ? (
          <span className="muted">No evidence ids.</span>
        ) : (
          s.evidence.slice(0, 12).map((ev) => (
            <EvidenceChip key={ev} source={ev.includes(":trace") ? "trace" : ev.includes(":code") ? "code" : ev.includes(":manifest") ? "manifest" : "human"}>
              {ev.replace(/^evidence:/, "")}
            </EvidenceChip>
          ))
        )}
      </p>
    </section>
  );
}
