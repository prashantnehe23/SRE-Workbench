// S13.9 (partial): try any target from 98% to 99.99% against the baseline. Each value is evaluated
// by the server with `core` (evaluateSloTarget, R13), 300 ms after the last change; the UI never
// works out the figures. TRADEOFFS (PROGRESS): no baseline trend chart with the target line, no
// burn-rate alerts list on screen, and choosing a fine-tuned target to agree is not wired yet.
import { useEffect, useState } from "react";
import type { ApiClient } from "../api/client";
import type { components } from "../api/schema";
import { asApiError, ok } from "../load";
import { Computed } from "../trust/Trust";

type Figures = components["schemas"]["TargetFigures"];

const pct = new Intl.NumberFormat("en-GB", { style: "percent", maximumFractionDigits: 2 });

export function FineTune({
  api,
  projectId,
  sliId,
  simulationId,
  start,
}: {
  api: ApiClient;
  projectId: string;
  sliId: string;
  simulationId: string;
  start: number;
}) {
  const [target, setTarget] = useState(start);
  const [figures, setFigures] = useState<Figures | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    const t = window.setTimeout(() => {
      ok(
        api.GET("/api/projects/{projectId}/slis/{sliId}/slo-target", {
          params: { path: { projectId, sliId }, query: { target, simulation_id: simulationId } },
        }),
      )
        .then((f) => {
          setFigures(f);
          setError(null);
        })
        .catch((e: unknown) => setError(asApiError(e, "The target could not be evaluated.").message));
    }, 300);
    return () => window.clearTimeout(t);
  }, [api, projectId, sliId, simulationId, target]);
  return (
    <section aria-label="Fine-tune the target" className="card fine-tune">
      <h3>Fine-tune</h3>
      <label>
        Target
        <input
          type="range"
          min={0.98}
          max={0.9999}
          step={0.0001}
          value={target}
          aria-valuetext={pct.format(target)}
          onChange={(e) => setTarget(Number(e.target.value))}
        />
        <input
          type="number"
          aria-label="Target as a number"
          min={0.98}
          max={0.9999}
          step={0.0001}
          value={target}
          onChange={(e) => setTarget(Number(e.target.value))}
        />
      </label>
      {error && <p className="muted">{error}</p>}
      {figures && !error && (
        <p role="status">
          <Computed>{pct.format(figures.target)}</Computed> allows <Computed tag={false}>{figures.budget_events}</Computed> bad
          events or <Computed tag={false}>{Math.round(figures.budget_minutes)}</Computed> minutes of full outage in 30 days.{" "}
          {figures.baseline_met ? "The baseline would have met it, using " : "The baseline misses it, using "}
          <Computed tag={false}>{pct.format(figures.consumed)}</Computed> of the budget.
        </p>
      )}
    </section>
  );
}
