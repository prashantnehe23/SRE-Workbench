import { useEffect, useMemo } from "react";
import { createApiClient } from "./api/client";
import type { Project, StageState } from "./api/types";
import { type Load, ok, useLoad } from "./load";
import { type Route, routePath, useRoute } from "./router";
import { STAGE_LABELS, STAGE_ORDER, STATUS_LABELS } from "./stages";
import { ComponentsView } from "./components/ComponentsView";
import { TopologyView } from "./topology/TopologyView";

/** Always rendered (R8). `undefined` means the UI does not know, which it must not present as
 *  "no synthetic data". */
function SyntheticIndicator({ active }: { active: boolean | undefined }) {
  const text = active === undefined ? "Synthetic data: unknown" : active ? "Synthetic data" : "No synthetic data";
  return (
    <div
      data-testid="synthetic-indicator"
      data-active={active === undefined ? "unknown" : String(active)}
      className={active ? "synthetic synthetic-on" : "synthetic"}
      role="status"
      title="Numbers from simulation are synthetic and are labelled as such everywhere."
    >
      {text}
    </div>
  );
}

function StageNav({ route, stages, navigate }: { route: Route; stages: Load<StageState[]>; navigate: (r: Route) => void }) {
  const byStage = new Map(stages.state === "ready" ? stages.value.map((s) => [s.stage, s]) : []);
  const projectId = route.projectId;
  return (
    <nav aria-label="Stages" className="stage-nav">
      <ol>
        {STAGE_ORDER.map((stage) => {
          const status = byStage.get(stage)?.status;
          const label = !projectId
            ? "No project"
            : status
              ? STATUS_LABELS[status]
              : stages.state === "loading"
                ? "Loading"
                : "Status unavailable";
          const body = (
            <>
              <span className="stage-name">{STAGE_LABELS[stage]}</span>
              <span className="stage-status" data-status={status ?? "unknown"}>
                {label}
              </span>
            </>
          );
          // Without a project there is nowhere to go, so the stage is shown but is not a link.
          if (!projectId) {
            return (
              <li key={stage}>
                <div className="stage-row">{body}</div>
              </li>
            );
          }
          return (
            <li key={stage}>
              <a
                href={routePath({ projectId, stage })}
                aria-current={route.stage === stage ? "page" : undefined}
                onClick={(event) => {
                  event.preventDefault();
                  navigate({ projectId, stage });
                }}
              >
                {body}
              </a>
            </li>
          );
        })}
      </ol>
    </nav>
  );
}

export default function App() {
  const api = useMemo(() => createApiClient(), []);
  const [route, navigate] = useRoute();
  const projects = useLoad<Project[]>("projects", async () => (await ok(api.GET("/api/projects"))).projects);
  const stages = useLoad<StageState[]>(route.projectId, async () =>
    (await ok(api.GET("/api/projects/{projectId}/stages", { params: { path: { projectId: route.projectId ?? "" } } }))).stages,
  );

  const list = projects.state === "ready" ? projects.value : [];
  const selected = list.find((p) => p.id === route.projectId);

  useEffect(() => {
    const first = list[0];
    if (projects.state === "ready" && first && !route.projectId) {
      navigate({ projectId: first.id, stage: null }, true);
    }
  }, [projects.state, list, route.projectId, navigate]);

  const problem =
    projects.state === "error"
      ? projects.error
      : projects.state === "ready" && route.projectId && !selected
        ? { code: "not_found", message: `Project ${route.projectId} does not exist.`, detail: null }
        : stages.state === "error"
          ? stages.error
          : null;

  return (
    <div className="shell">
      <header className="top">
        <h1>SRE Workbench</h1>
        <label className="project-picker">
          <span>Project</span>
          <select
            aria-label="Project"
            value={selected ? selected.id : ""}
            onChange={(event) => navigate({ projectId: event.target.value, stage: null })}
          >
            {!selected && <option value="">Select a project</option>}
            {list.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        </label>
        <SyntheticIndicator active={selected?.contains_synthetic_data} />
      </header>
      {problem && (
        <div role="alert" className="problem">
          <strong>{problem.code}</strong>: {problem.message}
        </div>
      )}
      <div className="body">
        <StageNav route={route} stages={stages} navigate={navigate} />
        <main>
          {route.stage === "topology" && route.projectId ? (
            <TopologyView api={api} projectId={route.projectId} />
          ) : route.stage === "code" && route.projectId ? (
            <ComponentsView
              api={api}
              projectId={route.projectId}
              selected={route.component ?? null}
              onSelect={(component) => navigate({ ...route, component })}
              canEdit={stages.state === "ready" && stages.value.find((s) => s.stage === "code")?.status === "awaiting_approval"}
            />
          ) : route.stage ? (
            <>
              <h2>{STAGE_LABELS[route.stage]}</h2>
              <p>The screen for this stage is built with its epic.</p>
            </>
          ) : (
            <p>Choose a stage on the left to see where it stands.</p>
          )}
        </main>
      </div>
    </div>
  );
}
