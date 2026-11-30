import { useEffect, useMemo, useState } from "react";
import { type ApiClient, createApiClient } from "./api/client";
import type { Project, Stage, StageState } from "./api/types";
import { type Load, asApiError, ok, useLoad } from "./load";
import { type Route, routePath, useRoute } from "./router";
import {
  STAGE_GROUPS,
  STAGE_LABELS,
  STAGE_ORDER,
  STAGE_PURPOSE,
  STATUS_LABELS,
} from "./stages";
import { WorkbenchNav } from "./shell/Nav";
import { ServiceMap } from "./map/ServiceMap";
import { NeedsDecision, OverviewTiles } from "./overview/NeedsDecision";
import { TopBar } from "./shell/TopBar";
import { type GateView, STEPS, stepOf } from "./shell/steps";
import { StepStrip, currentStep } from "./shell/StepStrip";
import { GateCard, type GatedStep } from "./shell/GateCard";
import { RunStage } from "./stages/RunStage";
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
          stroke="var(--on-accent)"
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
          stroke="var(--on-accent)"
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

/** Where a project stands and what to do next. */
function Overview({
  api,
  stages,
  projectId,
  navigate,
}: {
  api: ApiClient;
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
  const approved = STAGE_ORDER.filter((s) => byStage.get(s)?.status === "approved").length;
  const nextStatus = next ? byStage.get(next)?.status : undefined;
  return (
    <>
      <h2>Overview</h2>
      <OverviewTiles api={api} projectId={projectId} />
      <NeedsDecision api={api} projectId={projectId} navigate={navigate} />
      <ServiceMap
        api={api}
        projectId={projectId}
        title="Where the risk sits"
        defaultOverlay="failure_modes"
        compact
        onSelect={(sel) => {
          if (sel?.type !== "node") return;
          navigate({ projectId, stage: "topology" });
          // The selection travels in the link, so the topology opens with it (S13.4).
          window.history.replaceState(window.history.state, "", `${window.location.pathname}?service=${encodeURIComponent(sel.id)}`);
        }}
      />
      <p className="lead">
        Nine stages take one journey from a description to an agreed target.
        Each stage waits for your approval before the next one builds on it.
      </p>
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
            <div style={{ width: `${(approved / STAGE_ORDER.length) * 100}%` }} />
          </div>
        </div>
      )}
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

  // The design steps' gates (S13.2): they correct the state the menu and the strip show.
  const gates = useLoad<GateView[]>(`gates:${route.projectId}:${stagesVersion}`, async () =>
    route.projectId
      ? (
          await ok(
            api.GET("/api/projects/{projectId}/steps", {
              params: { path: { projectId: route.projectId } },
            }),
          )
        ).steps
      : [],
  );
  const gateList = gates.state === "ready" ? gates.value : undefined;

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

  // The step this page belongs to, if it has a gate (S13.2).
  const stepHere = route.settings ? undefined : currentStep(route)?.id;
  const gated: GatedStep | undefined =
    stepHere && stepHere !== "ingest" ? stepHere : undefined;

  return (
    <div className="app">
      <TopBar
        api={api}
        route={route}
        navigate={navigate}
        projects={list}
        selected={selected}
        stages={stages}
        newProject={
          <NewProject
            api={api}
            onCreated={(id) => {
              setProjectsVersion((v) => v + 1);
              navigate({ projectId: id, stage: "journey" });
            }}
          />
        }
      />
      {problem && (
        <div role="alert" className="problem">
          <strong>{problem.code}</strong>: {problem.message}
        </div>
      )}
      <WorkbenchNav route={route} stages={stages} navigate={navigate} gates={gateList} />
      <main className="main">
        <div className="main-inner">
          {route.stage && !route.settings && <StepEyebrow stage={route.stage} />}
          {!route.settings && <StepStrip route={route} stages={stages} navigate={navigate} gates={gateList} />}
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
            <>
              <RunStage
                api={api}
                projectId={route.projectId}
                stage="topology"
                label="topology"
                status={stages.state === "ready" ? stages.value.find((s) => s.stage === "topology")?.status : undefined}
                onDone={() => setStagesVersion((v) => v + 1)}
              />
              <TopologyView key={stagesVersion} api={api} projectId={route.projectId} />
            </>
          ) : route.stage === "code" && route.projectId ? (
            <>
            <RunStage
              api={api}
              projectId={route.projectId}
              stage="code"
              label="code"
              status={stages.state === "ready" ? stages.value.find((s) => s.stage === "code")?.status : undefined}
              onDone={() => setStagesVersion((v) => v + 1)}
            />
            <ComponentsView
              key={stagesVersion}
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
            </>
          ) : route.stage === "dashboard" && route.projectId ? (
            <DashboardScreen api={api} projectId={route.projectId} />
          ) : route.view === "ingest" && route.projectId ? (
            <IngestPlaceholder
              onTopology={() => navigate({ projectId: route.projectId, stage: "topology" })}
            />
          ) : route.stage ? (
            <>
              <h2>{STAGE_LABELS[route.stage]}</h2>
              <p>The screen for this stage is built with its epic.</p>
            </>
          ) : (
            <Overview
              api={api}
              stages={stages}
              projectId={route.projectId}
              navigate={navigate}
            />
          )}
          {gated && route.projectId && (
            <GateCard
              api={api}
              projectId={route.projectId}
              step={gated}
              version={stagesVersion}
              onChanged={() => setStagesVersion((v) => v + 1)}
            />
          )}
        </div>
      </main>
    </div>
  );
}

/** Which design step, and which of its stages, the page is on. */
function StepEyebrow({ stage }: { stage: Stage }) {
  const step = stepOf(stage);
  if (!step) return <div className="eyebrow">{STAGE_LABELS[stage]}</div>;
  const n = STEPS.indexOf(step) + 1;
  return (
    <div className="eyebrow">
      Step {n} of {STEPS.length} · {step.label}
      {step.stages.length > 1 ? ` · ${STAGE_LABELS[stage]}` : ""}
    </div>
  );
}

/** The Ingest step until its screen exists (S13.6): what is brought in, and where it is checked. */
function IngestPlaceholder({ onTopology }: { onTopology: () => void }) {
  return (
    <section aria-label="Ingest">
      <div className="eyebrow">Step 2 of {STEPS.length} · Ingest</div>
      <h2>Bring in telemetry and code</h2>
      <p className="lead">
        Traces, the code repository and the manifests are read when the topology stage runs. A screen that shows
        what each source contributed comes with the ingest status story.
      </p>
      <p>
        <button type="button" onClick={onTopology}>
          Open the topology
        </button>
      </p>
    </section>
  );
}
