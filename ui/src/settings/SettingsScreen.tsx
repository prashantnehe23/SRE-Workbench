import { useRef, useState } from "react";
import type { ApiClient } from "../api/client";
import type {
  ApiError,
  ModelCatalogue,
  ModelChoice,
  ModelConfigView,
  ProviderList,
  ProviderView,
} from "../api/types";
import { asApiError, ok, useLoad } from "../load";

function Problem({ error }: { error: ApiError }) {
  return (
    <p role="alert" className="problem">
      <strong>{error.code}</strong>: {error.message}
    </p>
  );
}

/** What a key's last check means, in words (never colour alone). */
const STATUS_TEXT: Record<ProviderView["status"], string> = {
  valid: "Key works",
  unchecked: "Not checked yet",
  invalid: "Key was rejected",
  unverified: "Could not check the key",
  missing: "No key yet",
  undecryptable: "The stored key cannot be read",
};

const STATUS_HELP: Partial<Record<ProviderView["status"], string>> = {
  unchecked: "Use Check again to ask the provider whether it accepts this key.",
  invalid: "The provider refused it. Type a new key below.",
  unverified:
    "The provider could not be reached, or the key is not allowed to list models. It is kept and may still work.",
  undecryptable:
    "WORKBENCH_SECRET_KEY has changed since this key was saved. Type the key again, or restore the old secret key.",
};

const STAGE_LABEL: Record<string, string> = {
  journey: "Journey description",
  code: "Code analysis",
  fmea: "FMEA",
  sli: "SLI proposals",
  slo: "SLO explanation",
};

const PROVIDER_NAME: Record<string, string> = {
  openai: "OpenAI",
  mistral: "Mistral",
};

/** `2.5` and `10`: no trailing zeros. Formatting only. */
function money(n: number | null | undefined): string {
  return n === null || n === undefined ? "?" : `$${Number(n.toFixed(2))}`;
}

function KeyStorage({ storage }: { storage: ProviderList["key_storage"] }) {
  return (
    <p
      role="note"
      aria-label="How keys are stored"
      className={storage === "plaintext" ? "notice" : "muted"}
    >
      {storage === "encrypted" ? (
        <>
          Keys you type here are stored encrypted on this computer, and are
          never shown again or sent to a model.
        </>
      ) : (
        <>
          Keys you type here are stored as typed on this computer. That is fine
          for a trial; for anything else, set WORKBENCH_SECRET_KEY first so they
          are encrypted. Make one with{" "}
          <code>cargo run -p server --bin generate-secret-key</code>, then
          restart the workbench.
        </>
      )}
    </p>
  );
}

function Provider({
  api,
  p,
  onChanged,
}: {
  api: ApiClient;
  p: ProviderView;
  onChanged: () => void;
}) {
  const [key, setKey] = useState("");
  const [error, setError] = useState<ApiError | null>(null);
  const [busy, setBusy] = useState(false);
  const run = async (
    work: () => Promise<unknown>,
    fallback: string,
    clear = false,
  ) => {
    setError(null);
    setBusy(true);
    try {
      await work();
      if (clear) setKey("");
      onChanged();
    } catch (e) {
      setError(asApiError(e, fallback));
    } finally {
      setBusy(false);
    }
  };
  const params = { path: { providerId: p.id } };
  return (
    <section aria-label={p.display} className="provider">
      <h3>{p.display}</h3>
      <p>
        <strong>{STATUS_TEXT[p.status]}</strong>
        {p.key_hint && (
          <>
            {" "}
            <code>{p.key_hint}</code>{" "}
            <span className="muted">
              {p.source === "settings"
                ? "typed in Settings"
                : `from ${p.env_var}`}
            </span>
          </>
        )}
      </p>
      {STATUS_HELP[p.status] && (
        <p className="muted">{STATUS_HELP[p.status]}</p>
      )}
      <form
        aria-label={`${p.display} key`}
        onSubmit={(e) => {
          e.preventDefault();
          const typed = key.trim();
          if (!typed) return;
          void run(
            () =>
              ok(
                api.PUT("/api/settings/providers/{providerId}/key", {
                  params,
                  body: { api_key: typed },
                }),
              ),
            "The key could not be saved.",
            true,
          );
        }}
      >
        <label>
          API key
          <input
            type="password"
            autoComplete="off"
            spellCheck={false}
            value={key}
            onChange={(e) => setKey(e.target.value)}
            placeholder={
              p.key_set
                ? "Type a new key to replace it"
                : `Paste your ${p.display} key`
            }
          />
        </label>
        <button
          type="submit"
          disabled={busy || !key.trim()}
          aria-label={`Check and save ${p.display} key`}
        >
          Check and save
        </button>
      </form>
      <p>
        {p.key_set && (
          <button
            type="button"
            disabled={busy}
            aria-label={`Check ${p.display} key again`}
            onClick={() =>
              void run(
                () =>
                  ok(
                    api.POST("/api/settings/providers/{providerId}/verify", {
                      params,
                    }),
                  ),
                "The key could not be checked.",
              )
            }
          >
            Check again
          </button>
        )}{" "}
        {p.source === "settings" && (
          <button
            type="button"
            disabled={busy}
            aria-label={`Remove ${p.display} key`}
            onClick={() =>
              void run(
                () =>
                  ok(
                    api.DELETE("/api/settings/providers/{providerId}/key", {
                      params,
                    }),
                  ),
                "The key could not be removed.",
              )
            }
          >
            Remove
          </button>
        )}
      </p>
      {error && <Problem error={error} />}
    </section>
  );
}

const same = (a: ModelChoice | null, b: ModelChoice | null) =>
  a?.provider === b?.provider && a?.model === b?.model;
const encode = (c: ModelChoice | null) => (c ? `${c.provider}/${c.model}` : "");
const decode = (v: string): ModelChoice | null => {
  const i = v.indexOf("/");
  return i < 0
    ? null
    : {
        provider: v.slice(0, i) as ModelChoice["provider"],
        model: v.slice(i + 1),
      };
};

function ModelOptions({ models }: { models: ModelCatalogue["models"] }) {
  return (
    <>
      {models.map((m) => (
        <option
          key={`${m.provider}/${m.model}`}
          value={`${m.provider}/${m.model}`}
          disabled={!m.key_ready}
        >
          {m.model} ({PROVIDER_NAME[m.provider]})
          {m.key_ready ? "" : ": add a key first"}
        </option>
      ))}
    </>
  );
}

function Models({
  api,
  projectId,
  config,
  catalogue,
  onSaved,
}: {
  api: ApiClient;
  projectId: string;
  config: ModelConfigView;
  catalogue: ModelCatalogue;
  onSaved: () => void;
}) {
  const [def, setDef] = useState(encode(config.default));
  const [stages, setStages] = useState<Record<string, string>>(() =>
    Object.fromEntries(
      Object.entries(config.stages).map(([s, c]) => [s, encode(c)]),
    ),
  );
  const [error, setError] = useState<ApiError | null>(null);
  const [saved, setSaved] = useState(false);
  const choice = decode(def);
  if (!config.default && !choice)
    return (
      <p>
        Add a provider key above first: then you can choose which model each
        stage uses.
      </p>
    );
  const save = async () => {
    setError(null);
    setSaved(false);
    const overrides: Record<string, ModelChoice> = {};
    for (const [stage, v] of Object.entries(stages)) {
      const c = decode(v);
      if (c && !same(c, choice)) overrides[stage] = c;
    }
    try {
      await ok(
        api.PUT("/api/projects/{projectId}/model-config", {
          params: { path: { projectId } },
          body: { default: choice as ModelChoice, stages: overrides },
        }),
      );
      setSaved(true);
      onSaved();
    } catch (e) {
      setError(asApiError(e, "The models could not be saved."));
    }
  };
  return (
    <>
      <label>
        Default model
        <select value={def} onChange={(e) => setDef(e.target.value)}>
          <ModelOptions models={catalogue.models} />
        </select>
      </label>
      <p className="muted">
        Every stage uses this unless you pick another below.
      </p>
      <div className="table-wrap" tabIndex={0}>
      <table aria-label="Model for each stage">
        <thead>
          <tr>
            <th>Stage</th>
            <th>Model</th>
            <th>In use</th>
          </tr>
        </thead>
        <tbody>
          {config.effective.map((e) => (
            <tr key={e.stage}>
              <th scope="row">{STAGE_LABEL[e.stage] ?? e.stage}</th>
              <td>
                <select
                  aria-label={`Model for ${STAGE_LABEL[e.stage] ?? e.stage}`}
                  value={stages[e.stage] ?? ""}
                  onChange={(ev) =>
                    setStages({ ...stages, [e.stage]: ev.target.value })
                  }
                >
                  <option value="">Use the default</option>
                  <ModelOptions models={catalogue.models} />
                </select>
              </td>
              <td>
                {e.overridden ? (
                  <strong>Overridden</strong>
                ) : (
                  <span>Uses the default</span>
                )}
                <br />
                <span className="muted">
                  {e.model}: {money(e.input_per_1m)} in,{" "}
                  {money(e.output_per_1m)} out per million tokens
                </span>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      </div>
      <p>
        <button type="button" onClick={() => void save()}>
          Save models
        </button>{" "}
        {saved && <span role="status">Saved.</span>}
      </p>
      {error && <Problem error={error} />}
    </>
  );
}

export function SettingsScreen({
  api,
  projectId,
}: {
  api: ApiClient;
  projectId: string | null;
}) {
  const [version, setVersion] = useState(0);
  const providers = useLoad<ProviderList>(`providers:${version}`, () =>
    ok(api.GET("/api/settings/providers")),
  );
  const catalogue = useLoad<ModelCatalogue>(`catalogue:${version}`, () =>
    ok(api.GET("/api/settings/models")),
  );
  const config = useLoad<ModelConfigView>(
    projectId ? `model-config:${projectId}:${version}` : null,
    () =>
      ok(
        api.GET("/api/projects/{projectId}/model-config", {
          params: { path: { projectId: projectId ?? "" } },
        }),
      ),
  );
  const changed = () => setVersion((n) => n + 1);
  // While a fresh answer loads, keep showing the last one: the list must not vanish on every save.
  const lastProviders = useRef<ProviderList | null>(null);
  const lastConfig = useRef<ModelConfigView | null>(null);
  const lastCatalogue = useRef<ModelCatalogue | null>(null);
  if (providers.state === "ready") lastProviders.current = providers.value;
  if (config.state === "ready") lastConfig.current = config.value;
  if (catalogue.state === "ready") lastCatalogue.current = catalogue.value;
  const shownProviders =
    providers.state === "ready" ? providers.value : lastProviders.current;
  const shownConfig =
    config.state === "ready" ? config.value : lastConfig.current;
  const shownCatalogue =
    catalogue.state === "ready" ? catalogue.value : lastCatalogue.current;
  return (
    <section aria-label="Settings">
      <h2>Settings</h2>
      <h3>API keys</h3>
      <p className="legend">
        A provider needs a key before any stage can use its models. A key typed
        here wins over the provider's environment variable.
      </p>
      {!shownProviders && providers.state === "loading" && (
        <p>Loading the providers…</p>
      )}
      {providers.state === "error" && <Problem error={providers.error} />}
      {shownProviders && (
        <>
          <KeyStorage storage={shownProviders.key_storage} />
          {shownProviders.providers.map((p) => (
            <Provider
              key={`${p.id}:${p.status}:${p.key_hint ?? ""}`}
              api={api}
              p={p}
              onChanged={changed}
            />
          ))}
        </>
      )}
      <h3>Models for this project</h3>
      {!projectId && <p>Open a project to choose its models.</p>}
      {projectId &&
        (config.state === "loading" || catalogue.state === "loading") && (
          <p>Loading the models…</p>
        )}
      {projectId && config.state === "error" && (
        <Problem error={config.error} />
      )}
      {projectId && catalogue.state === "error" && (
        <Problem error={catalogue.error} />
      )}
      {projectId && shownConfig && shownCatalogue && (
        <Models
          key={projectId}
          api={api}
          projectId={projectId}
          config={shownConfig}
          catalogue={shownCatalogue}
          onSaved={changed}
        />
      )}
    </section>
  );
}
