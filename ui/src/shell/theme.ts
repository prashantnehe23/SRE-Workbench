// A manual light/dark choice on top of the system one. "system" leaves `data-theme` off so the
// `prefers-color-scheme` rules in tokens.css apply; "light" and "dark" force it.
export type ThemeChoice = "system" | "light" | "dark";

const KEY = "workbench-theme";
/** Fired on `window` after the theme changes, so a canvas drawing (Cytoscape) can restyle itself. */
export const THEME_EVENT = "workbench-theme-change";

export function savedTheme(): ThemeChoice {
  try {
    const v = window.localStorage.getItem(KEY);
    return v === "light" || v === "dark" ? v : "system";
  } catch {
    return "system";
  }
}

export function applyTheme(choice: ThemeChoice): void {
  const root = document.documentElement;
  if (choice === "system") root.removeAttribute("data-theme");
  else root.setAttribute("data-theme", choice);
  try {
    if (choice === "system") window.localStorage.removeItem(KEY);
    else window.localStorage.setItem(KEY, choice);
  } catch {
    // Storage can be blocked; the choice then lasts until the page is closed.
  }
  window.dispatchEvent(new Event(THEME_EVENT));
}

/** Whether the page is dark right now, whichever way that was chosen. */
export function isDark(): boolean {
  const forced = document.documentElement.getAttribute("data-theme");
  if (forced) return forced === "dark";
  return typeof window.matchMedia === "function" && window.matchMedia("(prefers-color-scheme: dark)").matches;
}
