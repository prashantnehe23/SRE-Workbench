// S13.1: the top bar, as in the redesign: the workbench, the project and the journey in focus, the
// decisions waiting for a person, and the synthetic-data indicator (R8).
import { type ReactNode, useState } from "react";
import type { ApiClient } from "../api/client";
import type { Project, StageState } from "../api/types";
import { type Load, asApiError, ok, useLoad } from "../load";
import { type Route, routePath } from "../router";
import { type ThemeChoice, applyTheme, isDark, savedTheme } from "./theme";

/** Always rendered (R8). `undefined` means the UI does not know, which it must not present as
 *  "no synthetic data". */
function SyntheticIndicator({ active }: { active: boolean | undefined }) {
  const text = active === undefined ? "Synthetic data: unknown" : active ? "Synthetic data" : "No synthetic data";
  return (
    <span
      data-testid="synthetic-indicator"
      role="status"
      data-active={active === undefined ? "unknown" : String(active)}
      className={active ? "synthetic synthetic-on" : "synthetic"}
      title="Numbers from simulation are synthetic and are labelled as such everywhere."
    >
      {text}
    </span>
  );
}

function Brand() {
  return (
    <span className="brand-mark" aria-hidden="true">
      <svg width="16" height="16" viewBox="0 0 16 16" fill="none">
        <circle cx="4" cy="8" r="2.2" fill="currentColor" />
        <circle cx="12" cy="4" r="2.2" fill="currentColor" />
        <circle cx="12" cy="12" r="2.2" fill="currentColor" />
        <path d="M6 8l4-3.4M6 8l4 3.4" stroke="currentColor" strokeWidth="1.4" />
      </svg>
    </span>
  );
}

/** The journey's name, or a plain note when none has been described yet. */
function JourneyName({ api, projectId }: { api: ApiClient; projectId: string }) {
  const journey = useLoad<string | null>(`topbar-journey:${projectId}`, async () => {
    try {
      const v = await ok(api.GET("/api/projects/{projectId}/journey", { params: { path: { projectId } } }));
      return v.journey.name;
    } catch (e) {
      if (asApiError(e, "").code === "not_found") return null;
      throw e;
    }
  });
  if (journey.state === "ready") return journey.value ? <b>{journey.value}</b> : <span className="faint">No journey yet</span>;
  if (journey.state === "error") return <span className="faint">Journey unavailable</span>;
  return <span className="faint">…</span>;
}

/** Light/dark switch. The first press leaves the system choice for the opposite of what is showing. */
function ThemeToggle() {
  const [choice, setChoice] = useState<ThemeChoice>(savedTheme);
  const dark = choice === "dark" || (choice === "system" && isDark());
  return (
    <button
      type="button"
      className="btn"
      aria-label={dark ? "Switch to light mode" : "Switch to dark mode"}
      title={dark ? "Switch to light mode" : "Switch to dark mode"}
      onClick={() => {
        const next: ThemeChoice = dark ? "light" : "dark";
        applyTheme(next);
        setChoice(next);
      }}
    >
      {dark ? "Light" : "Dark"}
    </button>
  );
}

export function TopBar({
  api,
  route,
  navigate,
  projects,
  selected,
  stages,
  newProject,
  copilotOpen,
  onCopilot,
}: {
  api: ApiClient;
  route: Route;
  navigate: (r: Route) => void;
  projects: Project[];
  selected: Project | undefined;
  stages: Load<StageState[]>;
  newProject: ReactNode;
  copilotOpen?: boolean;
  onCopilot?: () => void;
}) {
  const overview: Route = { projectId: route.projectId, stage: null };
  // Gates waiting for a person (S13.3 widens this to every decision on the overview).
  const waiting = stages.state === "ready" ? stages.value.filter((s) => s.status === "awaiting_approval").length : null;
  return (
    <header className="topbar">
      <h1 className="brand-h">
      <a
        className="brand"
        href={routePath(overview)}
        onClick={(e) => {
          e.preventDefault();
          navigate(overview);
        }}
      >
        <Brand />
        SRE Workbench
      </a>
      </h1>
      <div className="journey-pick">
        <span className="eyebrow">Journey</span>
        {selected ? <JourneyName api={api} projectId={selected.id} /> : <span className="faint">No project</span>}
        <label className="project-picker">
          <span className="faint">Project</span>
          <select
            aria-label="Project"
            value={selected ? selected.id : ""}
            onChange={(e) => navigate({ projectId: e.target.value, stage: null })}
          >
            {!selected && <option value="">Select a project</option>}
            {projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name}
              </option>
            ))}
          </select>
        </label>
      </div>
      <div className="top-right">
        {onCopilot && (
          <button type="button" className="btn btn-ai" aria-pressed={!!copilotOpen} onClick={onCopilot}>
            Copilot
          </button>
        )}
        <ThemeToggle />
        <SyntheticIndicator active={selected?.contains_synthetic_data} />
        {newProject}
        {route.projectId && (
          <a
            className="btn"
            href={routePath(overview)}
            aria-label={waiting === null ? "Decisions" : `Decisions: ${waiting} waiting`}
            onClick={(e) => {
              e.preventDefault();
              navigate(overview);
            }}
          >
            Decisions
            {waiting !== null && (
              <span className={waiting > 0 ? "badge-count" : "badge-count none"} aria-hidden="true">
                {waiting}
              </span>
            )}
          </a>
        )}
      </div>
    </header>
  );
}
