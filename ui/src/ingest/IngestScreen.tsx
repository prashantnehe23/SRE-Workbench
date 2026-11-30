// S13.6 (partial, UI only): what each source contributed, from the topology facts the API already
// serves. TRADEOFFS (PROGRESS): no new operation yet, so span counts, time window, duplicates
// skipped, the repository's commit and languages, and the secret-location count are not shown; the
// per-service table reads each service's source from its fact, not a reconciliation of all three.
import type { ApiClient } from "../api/client";
import { ok, useLoad } from "../load";
import { EvidenceChip, TrustState } from "../trust/Trust";
import type { Topology } from "../topology/model";

export function IngestScreen({ api, projectId, onTopology }: { api: ApiClient; projectId: string; onTopology: () => void }) {
  const t = useLoad<Topology>(`ingest:${projectId}`, () =>
    ok(api.GET("/api/projects/{projectId}/graph/topology", { params: { path: { projectId } } })),
  );
  const services = t.state === "ready" ? t.value.nodes.filter((n) => n.kind === "service") : [];
  const calls = t.state === "ready" ? t.value.edges.filter((e) => e.kind === "CALLS") : [];
  const by = (src: string) => services.filter((s) => s.body.envelope.source === src).length;
  const callsBy = (src: string) => calls.filter((c) => c.body.envelope.source === src).length;
  return (
    <section aria-label="Ingest">
      <h2>Bring in telemetry and code</h2>
      <p className="lead">
        The topology stage reads the traces and the manifests; the code stage reads the repository. This page shows what each
        contributed.
      </p>
      {t.state === "error" && <p className="muted">Nothing read yet: run the topology stage.</p>}
      {t.state === "ready" && (
        <>
          <div className="tiles">
            <div className="tile">
              <span className="eyebrow">OpenTelemetry traces</span>
              <span className="big">{by("trace")}</span>
              <span className="muted">services seen, {callsBy("trace")} calls</span>
            </div>
            <div className="tile">
              <span className="eyebrow">Manifests and contracts</span>
              <span className="big">{by("manifest")}</span>
              <span className="muted">services declared only, {callsBy("manifest")} declared calls</span>
            </div>
            <div className="tile">
              <span className="eyebrow">Source conflicts</span>
              <span className="big">{t.value.conflicts.length}</span>
              <span className="muted">where sources disagree (R5)</span>
            </div>
          </div>
          <div className="table-wrap" tabIndex={0}>
            <table aria-label="What each source says">
              <thead>
                <tr>
                  <th>Service</th>
                  <th>Source</th>
                  <th>Trust</th>
                </tr>
              </thead>
              <tbody>
                {services.map((s) => (
                  <tr key={s.id}>
                    <td>{s.name}</td>
                    <td>
                      <EvidenceChip source={s.body.envelope.source} />
                    </td>
                    <td>
                      <TrustState status={s.body.envelope.status} />
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <p>
            <button type="button" onClick={onTopology}>
              Open the topology
            </button>
          </p>
        </>
      )}
    </section>
  );
}
