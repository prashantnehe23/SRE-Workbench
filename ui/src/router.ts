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
}

export function parseRoute(pathname: string): Route {
  const parts = pathname.split("/").filter(Boolean).map(decodeURIComponent);
  if (parts[0] !== "projects" || !parts[1]) return { projectId: null, stage: null, component: null };
  const stage = parts[2] === "stages" && isStage(parts[3]) ? parts[3] : null;
  const component = stage === "code" && parts[4] === "components" && parts[5] ? parts[5] : null;
  return { projectId: parts[1], stage, component };
}

export function routePath(route: Route): string {
  if (!route.projectId) return "/";
  const base = `/projects/${encodeURIComponent(route.projectId)}`;
  if (!route.stage) return base;
  const stage = `${base}/stages/${route.stage}`;
  return route.stage === "code" && route.component
    ? `${stage}/components/${encodeURIComponent(route.component)}`
    : stage;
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
