import { useEffect, useMemo, useState } from "react";
import { createApiClient } from "./api/client";
import type { Project, StageState } from "./api/types";
import { type Load, asApiError, ok, useLoad } from "./load";
import { type Route, routePath, useRoute } from "./router";
import { STAGE_LABELS, STAGE_ORDER, STATUS_LABELS } from "./stages";
import { BaselineScreen } from "./baseline/BaselineScreen";
import { SliScreen } from "./sli/SliScreen";
import { SettingsScreen } from "./settings/SettingsScreen";
import { SloOptionsScreen } from "./slo/SloOptionsScreen";
import { FmeaScreen } from "./fmea/FmeaScreen";
import { ServiceViewScreen } from "./serviceview/ServiceViewScreen";
import { JourneyView } from "./journey/JourneyView";
import { ComponentsView } from "./components/ComponentsView";
import { TopologyView } from "./topology/TopologyView";

/** Always rendered (R8). `undefined` means the UI does not know, which it must not present as
 *  "no synthetic data". */
function SyntheticIndicator({ active }: { active: boolean | undefined }) {
  const text =
    active === undefined
      ? "Synthetic data: unknown"
      : active
        ? "Synthetic data"
        : "No synthetic data";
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

/** Start a project: the name is all it needs. */
function NewProject({
  api,
  onCreated,
}: {
  api: ReturnType<typeof createApiClient>;
  onCreated: (id: string) => void;
}) {
  const [name, setName] = useState("");
  const [error, setError] = useState<string | null>(null);
  const create = async () => {
    setError(null);
    try {
      const project = await ok(api.POST("/api/projects", { body: { name } }));
      setName("");
      onCreated(project.id);
    } catch (e) {
      setError(asApiError(e, "The project could not be created.").message);
    }
  };
  return (
    <form
      aria-label="New project"
      className="project-picker"
      onSubmit={(e) => {
        e.preventDefault();
        void create();
      }}
    >
      <input
        aria-label="New project name"
        placeholder="New project name"
        value={name}
        onChange={(e) => setName(e.target.value)}
      />
      <button type="submit" disabled={!name.trim()}>
        Create project
      </button>
      {error && (
        <span role="alert" className="problem">
          {error}
        </span>
      )}
    </form>
  );
}

function StageNav({
  route,
  stages,
  navigate,
}: {
  route: Route;
  stages: Load<StageState[]>;
  navigate: (r: Route) => void;
}) {
  const byStage = new Map(
    stages.state === "ready" ? stages.value.map((s) => [s.stage, s]) : [],
  );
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
  const [projectsVersion, setProjectsVersion] = useState(0);
  const projects = useLoad<Project[]>(
    `projects:${projectsVersion}`,
    async () => (await ok(api.GET("/api/projects"))).projects,
  );
  const [stagesVersion, setStagesVersion] = useState(0);
  const stages = useLoad<StageState[]>(
    `${route.projectId}:${stagesVersion}`,
    async () =>
      (
        await ok(
          api.GET("/api/projects/{projectId}/stages", {
            params: { path: { projectId: route.projectId ?? "" } },
          }),
        )
      ).stages,
  );

  const list = projects.state === "ready" ? projects.value : [];
  const selected = list.find((p) => p.id === route.projectId);

  useEffect(() => {
    const first = list[0];
    if (projects.state === "ready" && first && !route.projectId) {
      navigate(
        { projectId: first.id, stage: null, settings: route.settings },
        true,
      );
    }
  }, [projects.state, list, route.projectId, route.settings, navigate]);

  const problem =
    projects.state === "error"
      ? projects.error
      : projects.state === "ready" && route.projectId && !selected
        ? {
            code: "not_found",
            message: `Project ${route.projectId} does not exist.`,
            detail: null,
          }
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
            onChange={(event) =>
              navigate({ projectId: event.target.value, stage: null })
            }
          >
            {!selected && <option value="">Select a project</option>}
            {list.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        </label>
        <NewProject
          api={api}
          onCreated={(id) => {
            setProjectsVersion((v) => v + 1);
            navigate({ projectId: id, stage: "journey" });
          }}
        />
        <a
          href={routePath({
            projectId: route.projectId,
            stage: null,
            settings: true,
          })}
          aria-current={route.settings ? "page" : undefined}
          onClick={(event) => {
            event.preventDefault();
            navigate({
              projectId: route.projectId,
              stage: null,
              settings: true,
            });
          }}
        >
          Settings
        </a>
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
          {route.settings ? (
            <SettingsScreen api={api} projectId={route.projectId} />
          ) : route.stage === "journey" && route.projectId ? (
            <JourneyView
              api={api}
              projectId={route.projectId}
              canEdit={
                stages.state === "ready" &&
                stages.value.find((s) => s.stage === "journey")?.status ===
                  "awaiting_approval"
              }
              onChanged={() => setStagesVersion((v) => v + 1)}
            />
          ) : route.stage === "sli" && route.projectId ? (
            <SliScreen
              api={api}
              projectId={route.projectId}
              stageStatus={
                stages.state === "ready"
                  ? stages.value.find((s) => s.stage === "sli")?.status
                  : undefined
              }
              onChanged={() => setStagesVersion((v) => v + 1)}
            />
          ) : route.stage === "slo" && route.projectId ? (
            <SloOptionsScreen
              api={api}
              projectId={route.projectId}
              onGoToBaseline={() =>
                navigate({ projectId: route.projectId, stage: "baseline" })
              }
            />
          ) : route.stage === "baseline" && route.projectId ? (
            <BaselineScreen
              api={api}
              projectId={route.projectId}
              simulationId={route.simulation ?? null}
              onOpen={(simulation) => navigate({ ...route, simulation })}
              onChanged={() => setProjectsVersion((v) => v + 1)}
            />
          ) : route.stage === "fmea" && route.projectId ? (
            <FmeaScreen
              api={api}
              projectId={route.projectId}
              stageStatus={
                stages.state === "ready"
                  ? stages.value.find((s) => s.stage === "fmea")?.status
                  : undefined
              }
              onChanged={() => setStagesVersion((v) => v + 1)}
            />
          ) : route.stage === "service_view" && route.projectId ? (
            <ServiceViewScreen
              api={api}
              projectId={route.projectId}
              stageStatus={
                stages.state === "ready"
                  ? stages.value.find((s) => s.stage === "service_view")?.status
                  : undefined
              }
              onChanged={() => setStagesVersion((v) => v + 1)}
            />
          ) : route.stage === "topology" && route.projectId ? (
            <TopologyView api={api} projectId={route.projectId} />
          ) : route.stage === "code" && route.projectId ? (
            <ComponentsView
              api={api}
              projectId={route.projectId}
              selected={route.component ?? null}
              onSelect={(component) => navigate({ ...route, component })}
              canEdit={
                stages.state === "ready" &&
                stages.value.find((s) => s.stage === "code")?.status ===
                  "awaiting_approval"
              }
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
