// S13.8 (partial, UI only): every Critical or High failure mode with the SLI that covers it and a
// state: covered (a verified or approved SLI detects it), proposed (only a proposed SLI does), or
// uncovered. TRADEOFFS (PROGRESS): "waived", "Propose SLI" and "Waive" need new operations; the
// 14-day trend and the gate-3 blockers for uncovered modes are not here yet.
import type { ApiClient } from "../api/client";
import type { Fmea, SliList } from "../api/types";
import { ok, useLoad } from "../load";
import { BAND_TEXT, componentName } from "../fmea/model";
import { TrustState } from "../trust/Trust";

type State = "covered" | "proposed" | "uncovered";

export function Traceability({ api, projectId }: { api: ApiClient; projectId: string }) {
  const data = useLoad<{ fmea: Fmea; slis: SliList }>(`trace:${projectId}`, async () => ({
    fmea: await ok(api.GET("/api/projects/{projectId}/fmea", { params: { path: { projectId } } })),
    slis: await ok(api.GET("/api/projects/{projectId}/slis", { params: { path: { projectId } } })),
  }));
  if (data.state !== "ready") return null;
  const urgent = data.value.fmea.rows.filter((r) => r.priority.band !== "medium");
  if (urgent.length === 0) return null;
  const rows = urgent.map((r) => {
    const by = data.value.slis.slis.filter((v) => v.failure_modes.includes(r.failure_mode.id));
    const checked = by.filter((v) => v.sli.envelope.status === "verified" || v.sli.envelope.status === "approved");
    const state: State = checked.length > 0 ? "covered" : by.length > 0 ? "proposed" : "uncovered";
    return { r, by: checked.length > 0 ? checked : by, state };
  });
  return (
    <section aria-label="Failure mode to SLI" className="card">
      <h3>Failure mode → SLI</h3>
      <div className="table-wrap" tabIndex={0}>
        <table aria-label="Failure modes and the SLIs that cover them">
          <thead>
            <tr>
              <th>Failure mode</th>
              <th>Priority</th>
              <th>Measured by</th>
              <th>State</th>
            </tr>
          </thead>
          <tbody>
            {rows.map(({ r, by, state }) => (
              <tr key={r.failure_mode.id} data-state={state}>
                <td>
                  {componentName(r.component_id)}: {r.failure_mode.name}
                </td>
                <td>{BAND_TEXT[r.priority.band]}</td>
                <td>
                  {by.length === 0 ? (
                    <span className="muted">None</span>
                  ) : (
                    by.map((v) => (
                      <span key={v.sli.id}>
                        {v.sli.name} <TrustState status={v.sli.envelope.status} />{" "}
                      </span>
                    ))
                  )}
                </td>
                <td>
                  <span className={`pill ${state === "covered" ? "ok" : "wait"}`}>{state}</span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}
