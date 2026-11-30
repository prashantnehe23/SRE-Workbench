// S13.7 (partial, UI only): the severity × occurrence matrix and the detail of one failure mode.
// TRADEOFF (PROGRESS): the five bands each way are worked out here from the server's scores
// (1-2, 3-4, ... 9-10), which the backlog would rather have the API serve; Verify and Reject need
// new operations and are not here.
import type { FmeaRow } from "../api/types";
import { Computed, EvidenceChip, FactBadges } from "../trust/Trust";
import { BAND_TEXT } from "./model";

/** The band (1 to 5) of a 1-to-10 score: 1-2 is 1, ... 9-10 is 5. */
export const band = (score: number) => Math.ceil(score / 2);

export function Matrix({
  rows,
  cell,
  onCell,
}: {
  rows: FmeaRow[];
  cell: [number, number] | null;
  onCell: (c: [number, number] | null) => void;
}) {
  const count = (s: number, o: number) => rows.filter((r) => band(r.severity) === s && band(r.occurrence) === o).length;
  return (
    <section aria-label="Risk matrix" className="card matrix-card">
      <h3>Risk matrix</h3>
      <p className="muted">Severity by occurrence. Choose a cell to show only its failure modes; choose it again to clear.</p>
      <table className="matrix" aria-label="Severity by occurrence">
        <thead>
          <tr>
            <th scope="col">
              <span className="sr-only">Severity</span>
            </th>
            {[1, 2, 3, 4, 5].map((o) => (
              <th key={o} scope="col">
                O {o * 2 - 1}–{o * 2}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {[5, 4, 3, 2, 1].map((s) => (
            <tr key={s}>
              <th scope="row">
                S {s * 2 - 1}–{s * 2}
              </th>
              {[1, 2, 3, 4, 5].map((o) => {
                const n = count(s, o);
                const on = cell !== null && cell[0] === s && cell[1] === o;
                return (
                  <td key={o} data-heat={s + o >= 8 ? "crit" : s + o >= 6 ? "high" : s + o >= 4 ? "med" : "low"}>
                    {n > 0 ? (
                      <button
                        type="button"
                        aria-pressed={on}
                        aria-label={`Severity ${s * 2 - 1} to ${s * 2}, occurrence ${o * 2 - 1} to ${o * 2}: ${n}`}
                        onClick={() => onCell(on ? null : [s, o])}
                      >
                        {n}
                      </button>
                    ) : (
                      <span aria-hidden="true">·</span>
                    )}
                  </td>
                )
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  );
}

export function Detail({ row }: { row: FmeaRow | undefined }) {
  if (!row) return null;
  const env = row.failure_mode.body.envelope;
  return (
    <section aria-label={`Failure mode: ${row.failure_mode.name}`} className="card fm-detail">
      <h3>{row.failure_mode.name}</h3>
      <p>
        <span className="tag" data-band={row.priority.band}>
          {BAND_TEXT[row.priority.band]}
        </span>{" "}
        <FactBadges envelope={env} />
      </p>
      <p>
        <strong>Effect on the user:</strong> {row.effect}
      </p>
      <p>
        <strong>Cause:</strong> {row.cause}
      </p>
      <p>
        Severity {row.severity}, occurrence {row.occurrence}, detection {row.detection} · RPN <Computed>{row.rpn}</Computed>
      </p>
      {row.rationale && (
        <p className="note-ai">
          <strong>Rationale ({env.source === "llm" ? "from the model" : env.source}):</strong> {row.rationale}
        </p>
      )}
      <p className="ev-list">
        {row.evidence.map((e) => (
          <EvidenceChip key={e} source="code">
            {e}
          </EvidenceChip>
        ))}
      </p>
    </section>
  );
}
