import { useState } from "react";
import type { ApiClient } from "../api/client";
import type { ApiError, SliList, SloOption, SloOptions } from "../api/types";
import { ok, useLoad } from "../load";
import { minutesText, optionTitle, percentText } from "./model";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

function Card({ o }: { o: SloOption }) {
  const out = o.baseline_outcome;
  const used =
    out.budget_consumed_ratio === null
      ? null
      : percentText(out.budget_consumed_ratio);
  return (
    <article aria-label={optionTitle(o.name)} className="slo-option">
      <h3>{optionTitle(o.name)}</h3>
      <p className="slo-target">{percentText(o.target)}</p>
      <p>
        Budget: {o.budget_events ?? "no"} bad events at the baseline's volume,
        or {minutesText(o.budget_minutes)} minutes of full outage in 30 days.
      </p>
      <p>
        {out.met === null
          ? "No baseline to compare with."
          : out.met
            ? `Met by the baseline, which would have used ${used} of the budget.`
            : `Missed by the baseline: it would have used ${used} of the budget.`}
      </p>
    </article>
  );
}

function Options({ value }: { value: SloOptions }) {
  return (
    <>
      <p>
        <span className="tag synthetic-tag">synthetic</span> These options come
        from baseline {value.simulation_id}, a simulation, not from production.
      </p>
      {value.requires_production_observation && (
        <p role="note" aria-label="Production observation" className="problem">
          Only synthetic data backs these options. Observe production for a
          period before committing to any of them.
        </p>
      )}
      <div className="slo-options">
        {value.options.map((o) => (
          <Card key={o.name} o={o} />
        ))}
      </div>
      <section aria-label="Explanation">
        <h3>What these mean</h3>
        {value.explanation.split("\n\n").map((p) => (
          <p key={p}>{p}</p>
        ))}
      </section>
    </>
  );
}

export function SloOptionsScreen({
  api,
  projectId,
  onGoToBaseline,
}: {
  api: ApiClient;
  projectId: string;
  onGoToBaseline: () => void;
}) {
  const slis = useLoad<SliList>(`slo-slis:${projectId}`, () =>
    ok(
      api.GET("/api/projects/{projectId}/slis", {
        params: { path: { projectId } },
      }),
    ),
  );
  const approved =
    slis.state === "ready"
      ? slis.value.slis.filter((s) => s.sli.envelope.status === "approved")
      : [];
  const [picked, setPicked] = useState("");
  const chosen = picked || approved[0]?.sli.id || "";
  const options = useLoad<SloOptions>(
    chosen ? `slo-options:${projectId}:${chosen}` : null,
    () =>
      ok(
        api.GET("/api/projects/{projectId}/slis/{sliId}/slo-options", {
          params: { path: { projectId, sliId: chosen } },
        }),
      ),
  );
  return (
    <section aria-label="SLO options">
      <h2>SLO options</h2>
      <p className="legend">
        Three candidate targets for an approved SLI, worked out from its
        baseline. They are a starting point for a conversation: choosing and
        agreeing a target comes next, and it is for people to decide.
      </p>
      {slis.state === "loading" && <p>Loading the SLIs…</p>}
      {slis.state === "error" && <Problem error={slis.error} />}
      {slis.state === "ready" && approved.length === 0 && (
        <p>
          No approved SLIs yet. Approve the SLI stage, run a baseline, then come
          back here.
        </p>
      )}
      {approved.length > 0 && (
        <label>
          SLI
          <select value={chosen} onChange={(e) => setPicked(e.target.value)}>
            {approved.map((s) => (
              <option key={s.sli.id} value={s.sli.id}>
                {s.sli.name}
              </option>
            ))}
          </select>
        </label>
      )}
      {chosen && options.state === "loading" && <p>Working out the options…</p>}
      {chosen && options.state === "error" && (
        <>
          <Problem error={options.error} />
          {options.error.code === "conflict" && (
            <p>
              <button type="button" onClick={onGoToBaseline}>
                Go to the baseline
              </button>
            </p>
          )}
        </>
      )}
      {chosen && options.state === "ready" && <Options value={options.value} />}
    </section>
  );
}
