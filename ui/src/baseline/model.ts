// What the baseline screen says, in plain words. It only formats what the server sent (R13): the
// ratios, counts and percentiles are all computed there.
import type { Baseline } from "../api/types";

/** `99.4%`, to one decimal place, or a dash when there is no ratio. */
export function ratioText(ratio: number | null | undefined): string {
  return ratio === null || ratio === undefined
    ? "no valid events"
    : `${(ratio * 100).toFixed(1)}%`;
}

/** "9940 of 10000 valid requests were good (99.4%) within 300 ms." */
export function ratioSentence(b: Baseline): string {
  const within = b.threshold
    ? ` within ${b.threshold.value} ${b.threshold.unit}`
    : "";
  return `${b.good} of ${b.valid} valid events were good (${ratioText(b.ratio)})${within}.`;
}

/** A threshold as the SLI states it, e.g. `300 ms`. */
export function thresholdText(value: number, unit: string | undefined): string {
  return unit ? `${value} ${unit}` : String(value);
}

/** Milliseconds for display: whole numbers, or one decimal under ten. `48 ms`, `9.5 ms`. */
export function msText(ms: number): string {
  return ms < 10 ? `${Number(ms.toFixed(1))} ms` : `${Math.round(ms)} ms`;
}
