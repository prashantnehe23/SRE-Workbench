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

/** The part of an SLI the objective sentence needs. */
export interface ObjectiveSli {
  tenet: string;
  threshold?: { value: number; unit: string } | null;
}

/** A rate threshold such as `20 requests/s`, which makes a throughput SLI count seconds. */
export function isRate(unit: string): boolean {
  return ["requests/s", "req/s", "rps", "requests per second", "requests/second"].includes(unit.trim().toLowerCase());
}

/** The percentile a latency target stands for: `p99.5` for 0.995. */
function percentile(target: number): string {
  return `p${Number((target * 100).toFixed(2))}`;
}

/** What a target means for this kind of SLI, in the words an SRE uses for it (R6, R13: the number is
 *  the server's; this only says it). Latency is a percentile against a time, `p99 ≤ 300 ms`, which is
 *  the same statement as "99% of requests complete within 300 ms". Throughput is a rate per second:
 *  a second is good when it served at least the minimum, and only seconds with traffic count.
 *  `null` for SLIs that are plain good ÷ valid ratios (availability and the rest). */
export function objectiveText(sli: ObjectiveSli | undefined, target: number): { headline: string; detail: string } | null {
  const t = sli?.threshold;
  if (!sli || !t) return null;
  const pct = percentText(target);
  if (sli.tenet === "latency") {
    return {
      headline: `${percentile(target)} latency ≤ ${t.value} ${t.unit}`,
      detail: `${pct} of requests complete within ${t.value} ${t.unit}.`,
    };
  }
  if (sli.tenet === "throughput" && isRate(t.unit)) {
    return {
      headline: `≥ ${t.value} requests/s in ${pct} of seconds`,
      detail: `A second is good when it serves at least ${t.value} requests, bad when it serves fewer. Seconds with no traffic are not counted.`,
    };
  }
  return null;
}
