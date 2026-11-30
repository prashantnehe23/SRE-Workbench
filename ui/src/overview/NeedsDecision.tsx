// S13.3 (partial, UI only): the overview's tiles and "Needs your decision" list, from the APIs that
// exist (listSteps, getServiceMap, listSlos). TRADEOFF, recorded in PROGRESS: the backlog asks for one
// new API operation that reads only verified and approved facts; until it exists the tiles add up the
// map's per-service counts here (counting only, no risk or SLO arithmetic) and recent activity is not shown.
import type { ApiClient } from "../api/client";
import type { components } from "../api/schema";
import { ok, useLoad } from "../load";
import { type Route, routePath } from "../router";

type StepGate = components["schemas"]["StepGate"];
type ServiceMap = components["schemas"]["ServiceMap"];

export function OverviewTiles({ api, projectId }: { api: ApiClient; projectId: string }) {
  const map = useLoad<ServiceMap>(`ov-map:${projectId}`, () =>
    ok(api.GET("/api/projects/{projectId}/service-map", { params: { path: { projectId }, query: { lens: "journey" } } })),
  );
  const slos = useLoad<number>(`ov-slos:${projectId}`, async () =>
    (await ok(api.GET("/api/projects/{projectId}/slos", { params: { path: { projectId } } }))).slos.length,
  );
  if (map.state !== "ready") return null;
  const nodes = map.value.nodes;
  const critical = nodes.reduce((n, s) => n + s.failure_modes.critical, 0);
  const high = nodes.reduce((n, s) => n + s.failure_modes.high, 0);
  const measured = nodes.filter((s) => s.sli_points > 0).length;
  const onCriticalPath = nodes.filter((s) => s.criticality?.label === "critical").length;
  return (
    <div className="tiles" aria-label="Where the journey stands">
      <div className="tile">
        <span className="eyebrow">Services on the journey</span>
        <span className="big">{nodes.length}</span>
        <span className="muted">{onCriticalPath} critical</span>
      </div>
      <div className="tile">
        <span className="eyebrow">Critical and high failure modes</span>
        <span className="big">{critical + high}</span>
        <span className="muted">
          {critical} critical, {high} high
        </span>
      </div>
      <div className="tile">
        <span className="eyebrow">Services with an SLI</span>
        <span className="big">{measured}</span>
        <span className="muted">of {nodes.length}</span>
      </div>
      <div className="tile">
        <span className="eyebrow">SLOs agreed</span>
        <span className="big">{slos.state === "ready" ? slos.value : "…"}</span>
      </div>
    </div>
  );
}

/** Gates waiting for a person, and what blocks the others, each linking to where it is resolved. */
export function NeedsDecision({
  api,
  projectId,
  navigate,
}: {
  api: ApiClient;
  projectId: string;
  navigate: (r: Route) => void;
}) {
  const steps = useLoad<StepGate[]>(`ov-steps:${projectId}`, async () =>
    (await ok(api.GET("/api/projects/{projectId}/steps", { params: { path: { projectId } } }))).steps,
  );
  if (steps.state !== "ready") return null;
  const items: { key: string; text: string; to: Route }[] = [];
  for (const g of steps.value) {
    const to: Route = { projectId, stage: g.stages[0] ?? null };
    if (g.awaiting.length > 0)
      items.push({
        key: `${g.step}:await`,
        text: `${g.gate === null ? "The journey" : `Gate ${g.gate} (${g.label})`} is waiting for your approval.`,
        to,
      });
    for (const b of g.blockers.filter((b) => b.code === "proposed_facts" || b.code === "no_baseline" || b.code === "no_slo"))
      items.push({ key: `${g.step}:${b.code}`, text: b.message, to });
    for (const w of g.warnings) items.push({ key: `${g.step}:${w.code}`, text: w.message, to });
  }
  return (
    <section aria-label="Needs your decision" className="card">
      <h3>Needs your decision</h3>
      {items.length === 0 ? (
        <p className="muted">Nothing is waiting for you.</p>
      ) : (
        <ul className="decisions">
          {items.map((i) => (
            <li key={i.key}>
              <a
                href={routePath(i.to)}
                onClick={(e) => {
                  e.preventDefault();
                  navigate(i.to);
                }}
              >
                {i.text}
              </a>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
