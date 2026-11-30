import { useEffect, useMemo, useState } from "react";
import { createApiClient } from "./api/client";
import type { Project, StageState } from "./api/types";
import { type Load, asApiError, ok, useLoad } from "./load";
import { type Route, routePath, useRoute } from "./router";
import {
  STAGE_GROUPS,
  STAGE_LABELS,
  STAGE_ORDER,
  STAGE_PURPOSE,
  STATUS_LABELS,
} from "./stages";
import { BaselineScreen } from "./baseline/BaselineScreen";
import { SliScreen } from "./sli/SliScreen";
import { SettingsScreen } from "./settings/SettingsScreen";
import { SloOptionsScreen } from "./slo/SloOptionsScreen";
import { FmeaScreen } from "./fmea/FmeaScreen";
import { ServiceViewScreen } from "./serviceview/ServiceViewScreen";
import { DashboardScreen } from "./dashboard/DashboardScreen";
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

function StatusIcon({ status }: { status: string | undefined }) {
  if (status === "approved")
    return (
      <svg
        className="step-icon"
        viewBox="0 0 24 24"
        role="img"
        aria-label="Approved"
      >
        <circle cx="12" cy="12" r="11" fill="var(--done)" />
        <path
          d="M7 12.5l3.2 3.2L17 8.8"
          fill="none"
          stroke="#fff"
          strokeWidth="2.2"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    );
  if (status === "awaiting_approval" || status === "running")
    return (
      <svg
        className="step-icon"
        viewBox="0 0 24 24"
        role="img"
        aria-label="Needs your attention"
      >
        <circle
          cx="12"
          cy="12"
          r="10"
          fill="var(--surface)"
          stroke="var(--accent)"
          strokeWidth="2.2"
        />
        <circle cx="12" cy="12" r="4.5" fill="var(--accent)" />
      </svg>
    );
  if (status === "failed")
    return (
      <svg
        className="step-icon"
        viewBox="0 0 24 24"
        role="img"
        aria-label="Failed"
      >
        <circle cx="12" cy="12" r="11" fill="var(--trouble)" />
        <path
          d="M8 8l8 8M16 8l-8 8"
          stroke="#fff"
          strokeWidth="2.2"
          strokeLinecap="round"
        />
      </svg>
    );
  return (
    <svg
      className="step-icon"
      viewBox="0 0 24 24"
      role="img"
      aria-label="Not started"
    >
      <circle
        cx="12"
        cy="12"
        r="10"
        fill="var(--surface)"
        stroke="var(--line-strong)"
        strokeWidth="2"
      />
    </svg>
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
  const approved = STAGE_ORDER.filter(
    (s) => byStage.get(s)?.status === "approved",
  ).length;
  const groupOf = new Map(
    STAGE_GROUPS.flatMap((g) => g.stages.map((s) => [s, g] as const)),
  );
  return (
    <nav aria-label="Stages" className="stage-nav">
      {stages.state === "ready" && (
        <div className="progress">
          <div className="eyebrow">Your progress</div>
          <div className="progress-count">
            {approved} of {STAGE_ORDER.length} stages approved
          </div>
          <div
            role="progressbar"
            aria-label="Stages approved"
            aria-valuemin={0}
            aria-valuemax={STAGE_ORDER.length}
            aria-valuenow={approved}
            className="bar"
          >
            <div
              style={{ width: `${(approved / STAGE_ORDER.length) * 100}%` }}
            />
          </div>
        </div>
      )}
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
          const group = groupOf.get(stage);
          const heading =
            group && group.stages[0] === stage ? (
              <div className="stage-group" aria-hidden="true">
                {group.label}
              </div>
            ) : null;
          const body = (
            <>
              <StatusIcon status={status} />
              <span className="stage-text">
                <span className="stage-name">{STAGE_LABELS[stage]}</span>
                <span
                  className="stage-status"
                  data-status={status ?? "unknown"}
                >
                  {label}
                </span>
              </span>
            </>
          );
          // Without a project there is nowhere to go, so the stage is shown but is not a link.
          if (!projectId) {
            return (
              <li key={stage}>
                {heading}
                <div className="stage-row">{body}</div>
              </li>
            );
          }
          return (
            <li key={stage}>
              {heading}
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

/** Where a project stands and what to do next. */
function Overview({
  stages,
  projectId,
  navigate,
}: {
  stages: Load<StageState[]>;
  projectId: string | null;
  navigate: (r: Route) => void;
}) {
  if (!projectId)
    return (
      <>
        <h2>Welcome</h2>
        <p className="lead">
          Create a project with the box at the top to start. The workbench takes
          one user journey from a description to an agreed target, an error
          budget and a dashboard.
        </p>
      </>
    );
  const byStage = new Map(
    stages.state === "ready" ? stages.value.map((s) => [s.stage, s]) : [],
  );
  const next = STAGE_ORDER.find((s) => byStage.get(s)?.status !== "approved");
  const nextStatus = next ? byStage.get(next)?.status : undefined;
  return (
    <>
      <h2>Overview</h2>
      <p className="lead">
        Nine stages take one journey from a description to an agreed target.
        Each stage waits for your approval before the next one builds on it.
      </p>
      {stages.state === "ready" && (
        <section className="card next" aria-label="Next step">
          {next ? (
            <>
              <div>
                <div className="eyebrow">Next step</div>
                <h3>{STAGE_LABELS[next]}</h3>
                <p className="muted">
                  {STAGE_PURPOSE[next]}
                  {nextStatus === "awaiting_approval"
                    ? " It is waiting for you to review and approve it."
                    : ""}
                </p>
              </div>
              <button
                type="button"
                className="primary"
                onClick={() => navigate({ projectId, stage: next })}
              >
                {nextStatus === "awaiting_approval" ? "Review" : "Open"}{" "}
                {STAGE_LABELS[next]}
              </button>
            </>
          ) : (
            <div>
              <div className="eyebrow">All done</div>
              <h3>Every stage is approved</h3>
            </div>
          )}
        </section>
      )}
      {STAGE_GROUPS.map((g) => (
        <section key={g.label} aria-label={g.label}>
          <h3 className="group-title">{g.label}</h3>
          <div className="overview-grid">
            {g.stages.map((stage) => {
              const status = byStage.get(stage)?.status;
              return (
                <a
                  key={stage}
                  className="card stage-card"
                  href={routePath({ projectId, stage })}
                  onClick={(e) => {
                    e.preventDefault();
                    navigate({ projectId, stage });
                  }}
                >
                  <span className="stage-card-head">
                    <StatusIcon status={status} />
                    <strong>{STAGE_LABELS[stage]}</strong>
                  </span>
                  <span className="muted">{STAGE_PURPOSE[stage]}</span>
                  <span
                    className="stage-status"
                    data-status={status ?? "unknown"}
                  >
                    {status ? STATUS_LABELS[status] : "Status unavailable"}
                  </span>
                </a>
              );
            })}
          </div>
        </section>
      ))}
    </>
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
        <h1>
          <a
            href={routePath({ projectId: route.projectId, stage: null })}
            onClick={(event) => {
              event.preventDefault();
              navigate({ projectId: route.projectId, stage: null });
            }}
          >
            SRE Workbench
          </a>
        </h1>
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
          {route.stage && !route.settings && (
            <div className="eyebrow">
              Stage {STAGE_ORDER.indexOf(route.stage) + 1} of{" "}
              {STAGE_ORDER.length}
            </div>
          )}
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
          ) : route.stage === "dashboard" && route.projectId ? (
            <DashboardScreen api={api} projectId={route.projectId} />
          ) : route.stage ? (
            <>
              <h2>{STAGE_LABELS[route.stage]}</h2>
              <p>The screen for this stage is built with its epic.</p>
            </>
          ) : (
            <Overview
              stages={stages}
              projectId={route.projectId}
              navigate={navigate}
            />
          )}
        </main>
      </div>
    </div>
  );
}
