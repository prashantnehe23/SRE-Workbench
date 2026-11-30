// Minimal client-side routing. The URL is the only place the UI keeps "where am I": reloading or
// sharing the link shows the same screen (R17). The server serves the app for these paths.
import { useCallback, useEffect, useState } from "react";
import type { Stage } from "./api/types";
import { isStage } from "./stages";

export interface Route {
  projectId: string | null;
  stage: Stage | null;
  /** The component open in the code stage's detail drawer. */
  component?: string | null;
  /** The simulation open on the baseline screen. */
  simulation?: string | null;
  /** The settings screen: keys for everyone, and the open project's models. */
  settings?: boolean;
  /** A project page that is not a stage: the Ingest step (S13.1; its screen is S13.6). */
  view?: "ingest";
}

export function parseRoute(pathname: string): Route {
  const parts = pathname.split("/").filter(Boolean).map(decodeURIComponent);
  if (parts[0] === "settings")
    return { projectId: null, stage: null, component: null, settings: true };
  if (parts[0] === "projects" && parts[1] && parts[2] === "settings")
    return {
      projectId: parts[1],
      stage: null,
      component: null,
      settings: true,
    };
  if (parts[0] !== "projects" || !parts[1])
    return { projectId: null, stage: null, component: null };
  if (parts[2] === "ingest") return { projectId: parts[1], stage: null, component: null, view: "ingest" };
  const stage = parts[2] === "stages" && isStage(parts[3]) ? parts[3] : null;
  const component =
    stage === "code" && parts[4] === "components" && parts[5] ? parts[5] : null;
  const simulation =
    stage === "baseline" && parts[4] === "simulations" && parts[5]
      ? parts[5]
      : null;
  return simulation
    ? { projectId: parts[1], stage, component, simulation }
    : { projectId: parts[1], stage, component };
}

export function routePath(route: Route): string {
  if (route.settings)
    return route.projectId
      ? `/projects/${encodeURIComponent(route.projectId)}/settings`
      : "/settings";
  if (!route.projectId) return "/";
  const base = `/projects/${encodeURIComponent(route.projectId)}`;
  if (route.view === "ingest") return `${base}/ingest`;
  if (!route.stage) return base;
  const stage = `${base}/stages/${route.stage}`;
  if (route.stage === "code" && route.component)
    return `${stage}/components/${encodeURIComponent(route.component)}`;
  if (route.stage === "baseline" && route.simulation)
    return `${stage}/simulations/${encodeURIComponent(route.simulation)}`;
  return stage;
}

export function useRoute(): [Route, (route: Route, replace?: boolean) => void] {
  const [path, setPath] = useState(window.location.pathname);
  useEffect(() => {
    const onPop = () => setPath(window.location.pathname);
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  const navigate = useCallback((route: Route, replace = false) => {
    const next = routePath(route);
    if (next === window.location.pathname) return;
    if (replace) window.history.replaceState({}, "", next);
    else window.history.pushState({}, "", next);
    setPath(next);
  }, []);
  return [parseRoute(path), navigate];
}
