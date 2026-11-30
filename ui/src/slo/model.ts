// What the SLO options screen says, in plain words. It only formats what the server sent (R13):
// the targets, budgets and shares of budget are all computed there.

/** `99.5%`: a ratio as a percentage, without trailing zeros. */
export function percentText(ratio: number): string {
  return `${Number((ratio * 100).toFixed(2))}%`;
}

/** `Cautious`: an option's name for a heading. */
export function optionTitle(name: string): string {
  return name.charAt(0).toUpperCase() + name.slice(1);
}

/** Minutes without a long tail of decimals: `43.2`, `432`. */
export function minutesText(minutes: number): string {
  return String(Number(minutes.toFixed(1)));
}

/** The roles an approver may have, in the order they are offered. */
export const ROLES = [
  { value: "sre", label: "SRE" },
  { value: "development", label: "Development" },
  { value: "business", label: "Business" },
] as const;

/** `SRE`, `Development`, `Business`. */
export function roleLabel(role: string): string {
  return ROLES.find((r) => r.value === role)?.label ?? role;
}

/** `2025-11-28`: a unix-millisecond time as a calendar date (UTC), so it reads the same everywhere. */
export function dateText(ms: number): string {
  return new Date(ms).toISOString().slice(0, 10);
}
