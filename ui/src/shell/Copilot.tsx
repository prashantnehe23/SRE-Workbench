// S13.11 (partial, UI only): the copilot side panel from the redesign. It shows notes for the step
// you are on and suggested questions. TRADEOFFS (PROGRESS): answering needs a new API operation that
// builds its context from verified and approved facts only (R4, R10, R11, R12, R14) and S11.6's
// guardrail tests first, so the question box says so instead of asking a model.
import { STAGE_PURPOSE } from "../stages";
import type { Stage } from "../api/types";

const QUESTIONS: Partial<Record<Stage, string[]>> = {
  topology: ["Which services does checkout call synchronously?", "Where do the sources disagree?"],
  code: ["Which calls have no timeout?", "Which rules are still unverified?"],
  service_view: ["Why is payment critical?", "What would lower a service's criticality score?"],
  fmea: ["Which failure modes have no SLI yet?", "Why is this failure mode high?"],
  sli: ["Which critical failure modes are uncovered?", "What does this SLI count as good?"],
  slo: ["What does the balanced target allow per month?", "What would the baseline have used?"],
};

export function Copilot({ stage, onClose }: { stage: Stage | null; onClose: () => void }) {
  const questions = (stage && QUESTIONS[stage]) ?? ["What should I do next?", "What is waiting for my approval?"];
  return (
    <aside aria-label="Copilot" className="copilot">
      <div className="copilot-head">
        <h3>Copilot</h3>
        <button type="button" className="link" onClick={onClose} aria-label="Close the copilot">
          Close
        </button>
      </div>
      <p className="note-ai">{stage ? STAGE_PURPOSE[stage] : "Pick a step to see notes for it."}</p>
      <h4>Suggested questions</h4>
      <ul className="chips">
        {questions.map((q) => (
          <li key={q} className="chip">
            {q}
          </li>
        ))}
      </ul>
      <label>
        Ask about this step
        <input disabled placeholder="Not available yet" />
      </label>
      <p className="muted">
        Answers need the copilot API, which uses only verified and approved facts and cites their evidence. It is not built
        yet.
      </p>
    </aside>
  );
}
