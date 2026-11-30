import { useState } from "react";
import type { ApiClient } from "../api/client";
import type {
  ApiError,
  BudgetState,
  EvidenceTrail,
  Marker,
  SloStatus,
} from "../api/types";
import { asApiError, ok, useLoad } from "../load";
import {
  budgetLeftText,
  burnText,
  dateText,
  groupMarkers,
  percent,
  STATE_HELP,
  STATE_TEXT,
  statusOf,
} from "./model";
import { Computed, ComputedNote, EvidenceChip, FactBadges, TrustState, factFrame } from "../trust/Trust";
import { ServiceMap } from "../map/ServiceMap";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

/** A state as an icon and a word, never colour alone. */
function StateChip({ state }: { state: BudgetState }) {
  const icon = { healthy: "✓", burning: "▲", exhausted: "✕", no_data: "–" }[
    state
  ];
  return (
    <span className="state-chip" data-state={state} title={STATE_HELP[state]}>
      <span aria-hidden="true">{icon}</span> {STATE_TEXT[state]}
    </span>
  );
}

function Trail({
  api,
  projectId,
  marker,
  status,
}: {
  api: ApiClient;
  projectId: string;
  marker: Marker;
  status: SloStatus | undefined;
}) {
  const trail = useLoad<EvidenceTrail>(
    `trail:${projectId}:${marker.sli_id}`,
    async () =>
      ok(
        api.GET("/api/projects/{projectId}/slis/{sliId}/evidence-trail", {
          params: { path: { projectId, sliId: marker.sli_id } },
        }),
      ),
  );
  return (
    <aside aria-label="Evidence trail" className="trail">
      <h3>
        {marker.component_name} <StateChip state={marker.state} />
      </h3>
      {trail.state === "loading" && <p>Loading the trail…</p>}
      {trail.state === "error" && <Problem error={trail.error} />}
      {trail.state === "ready" && (
        <>
          <section aria-label="SLI" {...factFrame(trail.value.sli.body.envelope.status, trail.value.sli.id)}>
            <h4>
              SLI: {trail.value.sli.name} <FactBadges envelope={trail.value.sli.body.envelope} />
            </h4>
            <p>{trail.value.sli.body.good.description}</p>
            <p className="muted">
              Counted: {trail.value.sli.body.valid.description}
            </p>
          </section>
          <section aria-label="SLO">
            <h4>SLO</h4>
            {trail.value.slo === null ? (
              <p className="muted">No target is agreed for this SLI yet.</p>
            ) : (
              <>
                <p {...factFrame(trail.value.slo.body.envelope.status, trail.value.slo.id)}>
                  {trail.value.slo.name}:{" "}
                  <strong>{percent(trail.value.slo.body.target)}</strong> over
                  30 days, rolling. <FactBadges envelope={trail.value.slo.body.envelope} />
                </p>
                {status && (
                  <ComputedNote>by the workbench from the stored 1-minute event counts, not by a model.</ComputedNote>
                )}
                {status && (
                  <dl className="figures">
                    <div>
                      <dt>Compliance</dt>
                      <dd><Computed tag={false}>{percent(status.compliance)}</Computed></dd>
                    </div>
                    <div>
                      <dt>Budget left</dt>
                      <dd>
                        <Computed tag={false}>
                          {budgetLeftText(
                            status.budget_remaining_ratio,
                            status.budget_remaining_events,
                          )}
                        </Computed>
                      </dd>
                    </div>
                    <div>
                      <dt>Burn rate, last hour</dt>
                      <dd><Computed tag={false}>{burnText(status.burn_rate)}</Computed></dd>
                    </div>
                    <div>
                      <dt>Runs out</dt>
                      <dd><Computed tag={false}>{dateText(status.projected_exhaustion)}</Computed></dd>
                    </div>
                  </dl>
                )}
                {status?.origin !== "observed" && (
                  <p className="notice">
                    These figures come from simulated data. Observe production
                    before relying on them.
                  </p>
                )}
              </>
            )}
          </section>
          <section aria-label="Failure modes">
            <h4>Failure modes it would catch</h4>
            {trail.value.failure_modes.length === 0 ? (
              <p className="muted">None linked.</p>
            ) : (
              <ul>
                {trail.value.failure_modes.map((f) => (
                  <li key={f.id} {...factFrame(f.body.envelope.status, f.id)}>
                    <strong>{f.name}</strong>: {f.body.effect}{" "}
                    <FactBadges envelope={f.body.envelope} />
                  </li>
                ))}
              </ul>
            )}
          </section>
          <section aria-label="Evidence">
            <h4>Evidence</h4>
            {trail.value.evidence.length === 0 ? (
              <p className="muted">None recorded.</p>
            ) : (
              <ul>
                {trail.value.evidence.map((e) => (
                  <li key={e.id} {...factFrame(e.body.envelope.status, e.id)}>
                    <EvidenceChip source={e.body.envelope.source}>{e.name}</EvidenceChip>{" "}
                    <TrustState status={e.body.envelope.status} />
                  </li>
                ))}
              </ul>
            )}
          </section>
        </>
      )}
    </aside>
  );
}

/** Every agreed SLO at a glance: the server's figures, formatted and never recalculated (R13). */
export function SloStatusPanel({
  statuses,
  markers,
}: {
  statuses: SloStatus[];
  markers: Marker[];
}) {
  if (statuses.length === 0) {
    return (
      <section aria-label="SLO status">
        <h3>SLO status</h3>
        <p className="muted">
          No SLO is agreed yet. Agree a target on the SLO stage and its status
          appears here.
        </p>
      </section>
    );
  }
  return (
    <section aria-label="SLO status">
      <h3>SLO status</h3>
      <ComputedNote>by the workbench from the stored 1-minute event counts, not by a model.</ComputedNote>
      <div className="table-wrap" tabIndex={0}>
      <table>
        <thead>
          <tr>
            <th scope="col">SLO</th>
            <th scope="col">State</th>
            <th scope="col">Target</th>
            <th scope="col">Compliance, 30 days</th>
            <th scope="col">Budget left</th>
            <th scope="col">Burn rate, last hour</th>
            <th scope="col">Runs out</th>
          </tr>
        </thead>
        <tbody>
          {statuses.map((s) => {
            const m = markers.find((x) => x.slo_id === s.slo_id);
            return (
              <tr key={s.slo_id}>
                <th scope="row">
                  {m ? `${m.service_name}: ${m.component_name}` : s.slo_id}
                  {s.origin !== "observed" && (
                    <span className="tag synthetic-tag">{s.origin}</span>
                  )}
                </th>
                <td>
                  <StateChip state={s.state} />
                </td>
                <td><Computed tag={false}>{percent(s.target)}</Computed></td>
                <td><Computed tag={false}>{percent(s.compliance)}</Computed></td>
                <td>
                  <Computed tag={false}>
                    {budgetLeftText(
                      s.budget_remaining_ratio,
                      s.budget_remaining_events,
                    )}
                  </Computed>
                </td>
                <td><Computed tag={false}>{burnText(s.burn_rate)}</Computed></td>
                <td><Computed tag={false}>{dateText(s.projected_exhaustion)}</Computed></td>
              </tr>
            );
          })}
        </tbody>
      </table>
      </div>
    </section>
  );
}

/** The whole journey in one view: the steps, the services that carry it, and where we measure. */
export function DashboardScreen({
  api,
  projectId,
}: {
  api: ApiClient;
  projectId: string;
}) {
  const data = useLoad(`dashboard:${projectId}`, async () =>
    ok(
      api.GET("/api/projects/{projectId}/dashboard", {
        params: { path: { projectId } },
      }),
    ).catch((e: unknown) => {
      throw asApiError(e, "The dashboard could not be loaded.");
    }),
  );
  const [picked, setPicked] = useState<string | null>(null);
  if (data.state === "loading") return <p>Loading the dashboard…</p>;
  if (data.state === "error") return <Problem error={data.error} />;
  const d = data.value;
  const groups = groupMarkers(
    d.markers,
    d.service_view.services.map((s) => s.service.id),
  );
  const marker = d.markers.find((m) => m.sli_id === picked) ?? null;
  return (
    <section aria-label="Dashboard">
      <h2>Dashboard</h2>
      <ServiceMap api={api} projectId={projectId} title="Service map" defaultOverlay="sli" />
      <p className="lead">
        The journey, the services that carry it, and where each SLI is measured.
        A marker shows how its error budget is doing.
      </p>
      {d.contains_synthetic_data && (
        <p role="note" className="notice">
          Some figures here come from simulated data and are labelled as such.
        </p>
      )}
      <section aria-label="Journey">
        <h3>{d.journey.journey.name}</h3>
        <ol className="steps">
          {d.journey.steps.map((s) => (
            <li key={s.id} {...factFrame(s.envelope.status, s.id)}>
              <span className="step-name">{s.name}</span>
              <FactBadges envelope={s.envelope} />
            </li>
          ))}
        </ol>
      </section>
      <SloStatusPanel statuses={d.slo_status} markers={d.markers} />
      <div className="dashboard-body">
        <section aria-label="Where we measure">
          <h3>Where we measure</h3>
          {groups.length === 0 && (
            <p className="muted">
              No SLI is placed on a component yet. An SLI appears here once the
              SLI stage links it to the component where it is measured.
            </p>
          )}
          {groups.map((g) => (
            <article key={g.id} aria-label={g.name} className="service-block">
              <h4>{g.name}</h4>
              <ul className="markers">
                {g.markers.map((m) => (
                  <li key={m.sli_id}>
                    <button
                      type="button"
                      aria-pressed={picked === m.sli_id}
                      onClick={() => setPicked(m.sli_id)}
                    >
                      <span>{m.component_name}</span>{" "}
                      <StateChip state={m.state} />
                    </button>
                  </li>
                ))}
              </ul>
            </article>
          ))}
        </section>
        {marker ? (
          <Trail
            key={marker.sli_id}
            api={api}
            projectId={projectId}
            marker={marker}
            status={statusOf(d.slo_status, marker.slo_id)}
          />
        ) : (
          groups.length > 0 && (
            <p className="muted">
              Choose a marker to see its SLI, its SLO and where it comes from.
            </p>
          )
        )}
      </div>
    </section>
  );
}
