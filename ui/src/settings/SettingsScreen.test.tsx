import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../App";
import { errorExample, example, mockApi } from "../test-support/contract";

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

const TYPED = "sk-typed-openai-KEY1234567890abcd";

function providers(over: Json = {}): Json {
  return {
    key_storage: "encrypted",
    providers: [
      {
        id: "openai",
        display: "OpenAI",
        env_var: "OPENAI_API_KEY",
        key_set: true,
        key_hint: "••••abcd",
        source: "settings",
        status: "valid",
      },
      {
        id: "mistral",
        display: "Mistral",
        env_var: "MISTRAL_API_KEY",
        key_set: false,
        key_hint: null,
        source: null,
        status: "missing",
      },
    ],
    ...over,
  };
}

const CATALOGUE = {
  models: [
    {
      provider: "openai",
      model: "gpt-4o",
      input_per_1m: 2.5,
      output_per_1m: 10,
      key_ready: true,
    },
    {
      provider: "openai",
      model: "gpt-4o-mini",
      input_per_1m: 0.15,
      output_per_1m: 0.6,
      key_ready: true,
    },
    {
      provider: "mistral",
      model: "mistral-large-latest",
      input_per_1m: 2,
      output_per_1m: 6,
      key_ready: false,
    },
    {
      provider: "mistral",
      model: "mistral-small-latest",
      input_per_1m: 0.2,
      output_per_1m: 0.6,
      key_ready: false,
    },
  ],
};

const STAGES = ["journey", "code", "fmea", "sli", "slo"];

function config(over: { default?: Json; stages?: Json } = {}): Json {
  const def = over.default ?? { provider: "openai", model: "gpt-4o-mini" };
  const stages = over.stages ?? {};
  const price = (m: string) => (m === "gpt-4o" ? [2.5, 10] : [0.15, 0.6]);
  return {
    configured: true,
    default: def,
    stages,
    effective: STAGES.map((s) => {
      const c = stages[s] ?? def;
      const [i, o] = price(c.model);
      return {
        stage: s,
        provider: c.provider,
        model: c.model,
        overridden: Boolean(stages[s]),
        input_per_1m: i,
        output_per_1m: o,
      };
    }),
  };
}

function api(
  opts: {
    noProjects?: boolean;
    providers?: Json;
    config?: Json;
    putKey?: { status: number; body: unknown };
    putConfig?: { status: number; body?: unknown };
  } = {},
) {
  let current = opts.config ?? config();
  let prov = opts.providers ?? providers();
  const mock = mockApi((url, method) => {
    const p = url.pathname;
    if (p === "/api/projects")
      return {
        status: 200,
        body: {
          projects: opts.noProjects
            ? []
            : [
                {
                  id: "p1",
                  name: "Demo",
                  created_at: 1,
                  contains_synthetic_data: false,
                },
              ],
        },
      };
    if (p === "/api/projects/p1/stages")
      return { status: 200, body: example("listStages") };
    if (p === "/api/settings/providers" && method === "GET")
      return { status: 200, body: prov };
    if (p === "/api/settings/models") return { status: 200, body: CATALOGUE };
    if (p === "/api/projects/p1/model-config" && method === "GET")
      return { status: 200, body: current };
    if (p === "/api/projects/p1/model-config" && method === "PUT") {
      if (opts.putConfig && opts.putConfig.status !== 200)
        return { status: opts.putConfig.status, body: opts.putConfig.body };
      return { status: 200, body: current };
    }
    const key = p.match(/^\/api\/settings\/providers\/(\w+)\/(key|verify)$/);
    if (key && method === "PUT") {
      if (opts.putKey && opts.putKey.status !== 200) return opts.putKey;
      prov = providers({
        providers: providers().providers.map((x: Json) =>
          x.id === key[1]
            ? {
                ...x,
                key_set: true,
                source: "settings",
                status: "valid",
                key_hint: "••••abcd",
              }
            : x,
        ),
      });
      return {
        status: 200,
        body: (prov.providers as Json[]).find((x) => x.id === key[1]),
      };
    }
    if (key && method === "DELETE")
      return {
        status: 200,
        body: {
          ...(prov.providers as Json[])[0],
          key_set: false,
          source: null,
          status: "missing",
          key_hint: null,
        },
      };
    if (key && method === "POST")
      return {
        status: 200,
        body: (prov.providers as Json[]).find((x) => x.id === key[1]),
      };
    return undefined;
  });
  return { mock, setConfig: (c: Json) => (current = c) };
}

beforeEach(() => window.history.replaceState({}, "", "/projects/p1/settings"));
afterEach(cleanup);

describe("Settings screen", () => {
  it("shows each provider with its status, where its key came from, and only the end of the key", async () => {
    api();
    render(<App />);
    const openai = await screen.findByRole("region", { name: "OpenAI" });
    expect(within(openai).getByText("Key works")).toBeTruthy();
    expect(within(openai).getByText(/abcd/)).toBeTruthy();
    expect(within(openai).getByText(/typed in Settings/i)).toBeTruthy();
    const mistral = screen.getByRole("region", { name: "Mistral" });
    expect(within(mistral).getByText("No key yet")).toBeTruthy();
    expect(document.body.textContent).not.toContain(TYPED);
  });

  it("warns when keys are stored as typed and says how to encrypt them", async () => {
    api({ providers: providers({ key_storage: "plaintext" }) });
    render(<App />);
    const warn = await screen.findByRole("note", {
      name: "How keys are stored",
    });
    expect(warn.textContent).toMatch(/as typed/i);
    expect(warn.textContent).toContain("WORKBENCH_SECRET_KEY");
    expect(warn.textContent).toContain("generate-secret-key");
  });

  it("says keys are encrypted when they are", async () => {
    api();
    render(<App />);
    const note = await screen.findByRole("note", {
      name: "How keys are stored",
    });
    expect(note.textContent).toMatch(/encrypted/i);
    expect(note.textContent).not.toContain("generate-secret-key");
  });

  it("takes a key in a password field, sends it once, and then forgets it", async () => {
    const { mock } = api();
    render(<App />);
    const mistral = await screen.findByRole("region", { name: "Mistral" });
    const field = within(mistral).getByLabelText("API key") as HTMLInputElement;
    expect(field.type).toBe("password");
    expect(field.autocomplete).toBe("off");
    const save = within(mistral).getByRole("button", {
      name: "Check and save Mistral key",
    }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    fireEvent.change(field, {
      target: { value: "  typed-mistral-KEY1234567890wxyz  " },
    });
    expect(save.disabled).toBe(false);
    fireEvent.click(save);
    await waitFor(() =>
      expect(mock.calls).toContain("PUT /api/settings/providers/mistral/key"),
    );
    expect(
      mock.bodies.find(
        (b) => b.call === "PUT /api/settings/providers/mistral/key",
      )?.body,
    ).toEqual({ api_key: "typed-mistral-KEY1234567890wxyz" });
    await waitFor(() => expect(field.value).toBe(""));
    expect(document.body.textContent).not.toContain("typed-mistral-KEY");
  });

  it("shows the server's reason when a key is refused, and keeps what was typed so it can be fixed", async () => {
    api({
      putKey: {
        status: 422,
        body: {
          ...errorExample(),
          code: "key_rejected",
          message: "Mistral rejected this key. Check it and try again.",
        },
      },
    });
    render(<App />);
    const mistral = await screen.findByRole("region", { name: "Mistral" });
    const field = within(mistral).getByLabelText("API key") as HTMLInputElement;
    fireEvent.change(field, { target: { value: "wrong-key-1234567890" } });
    fireEvent.click(
      within(mistral).getByRole("button", {
        name: "Check and save Mistral key",
      }),
    );
    const alert = await within(mistral).findByRole("alert");
    expect(alert.textContent).toContain("rejected this key");
    expect(field.value).toBe("wrong-key-1234567890");
  });

  it("offers Remove only for a key typed in Settings, and Check again for any key in use", async () => {
    const env = providers({
      providers: [
        {
          id: "openai",
          display: "OpenAI",
          env_var: "OPENAI_API_KEY",
          key_set: true,
          key_hint: "••••zzzz",
          source: "environment",
          status: "unchecked",
        },
        {
          id: "mistral",
          display: "Mistral",
          env_var: "MISTRAL_API_KEY",
          key_set: true,
          key_hint: "••••wxyz",
          source: "settings",
          status: "valid",
        },
      ],
    });
    const { mock } = api({ providers: env });
    render(<App />);
    const openai = await screen.findByRole("region", { name: "OpenAI" });
    expect(within(openai).getByText(/OPENAI_API_KEY/)).toBeTruthy();
    expect(within(openai).queryByRole("button", { name: /Remove/ })).toBeNull();
    expect(within(openai).getByText("Not checked yet")).toBeTruthy();
    fireEvent.click(
      within(openai).getByRole("button", { name: "Check OpenAI key again" }),
    );
    await waitFor(() =>
      expect(mock.calls).toContain(
        "POST /api/settings/providers/openai/verify",
      ),
    );
    const mistral = screen.getByRole("region", { name: "Mistral" });
    fireEvent.click(
      within(mistral).getByRole("button", { name: "Remove Mistral key" }),
    );
    await waitFor(() =>
      expect(mock.calls).toContain(
        "DELETE /api/settings/providers/mistral/key",
      ),
    );
  });

  it("explains each status in words, not colour alone", async () => {
    api({
      providers: providers({
        providers: [
          {
            id: "openai",
            display: "OpenAI",
            env_var: "OPENAI_API_KEY",
            key_set: true,
            key_hint: "••••abcd",
            source: "settings",
            status: "invalid",
          },
          {
            id: "mistral",
            display: "Mistral",
            env_var: "MISTRAL_API_KEY",
            key_set: false,
            key_hint: null,
            source: null,
            status: "undecryptable",
          },
        ],
      }),
    });
    render(<App />);
    expect(await screen.findByText("Key was rejected")).toBeTruthy();
    expect(screen.getByText(/cannot be read/i)).toBeTruthy();
  });

  it("shows each stage's model with its price, and which are overridden", async () => {
    api({
      config: config({
        stages: {
          code: { provider: "openai", model: "gpt-4o" },
          fmea: { provider: "openai", model: "gpt-4o" },
        },
      }),
    });
    render(<App />);
    const table = await screen.findByRole("table", {
      name: "Model for each stage",
    });
    const rows = within(table).getAllByRole("row").slice(1);
    expect(rows).toHaveLength(5);
    const code = rows.find((r) => within(r).queryByText("Code analysis"))!;
    expect(within(code).getByText(/\$2\.5.* in/)).toBeTruthy();
    expect(within(code).getByText("Overridden")).toBeTruthy();
    const journey = rows.find((r) =>
      within(r).queryByText("Journey description"),
    )!;
    expect(within(journey).getByText("Uses the default")).toBeTruthy();
  });

  it("saves a default and overrides for code and FMEA, and only sends the overrides", async () => {
    const { mock } = api();
    render(<App />);
    fireEvent.change(await screen.findByLabelText("Default model"), {
      target: { value: "openai/gpt-4o-mini" },
    });
    fireEvent.change(screen.getByLabelText("Model for Code analysis"), {
      target: { value: "openai/gpt-4o" },
    });
    fireEvent.change(screen.getByLabelText("Model for FMEA"), {
      target: { value: "openai/gpt-4o" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save models" }));
    await waitFor(() =>
      expect(mock.calls).toContain("PUT /api/projects/p1/model-config"),
    );
    expect(
      mock.bodies.find((b) => b.call === "PUT /api/projects/p1/model-config")
        ?.body,
    ).toEqual({
      default: { provider: "openai", model: "gpt-4o-mini" },
      stages: {
        code: { provider: "openai", model: "gpt-4o" },
        fmea: { provider: "openai", model: "gpt-4o" },
      },
    });
  });

  it("does not offer a model whose provider has no key, and says why", async () => {
    api();
    render(<App />);
    const select = (await screen.findByLabelText(
      "Model for FMEA",
    )) as HTMLSelectElement;
    const mistral = [...select.options].find(
      (o) => o.value === "mistral/mistral-large-latest",
    )!;
    expect(mistral.disabled).toBe(true);
    expect(mistral.text).toMatch(/add a key first/i);
    const gpt = [...select.options].find((o) => o.value === "openai/gpt-4o")!;
    expect(gpt.disabled).toBe(false);
  });

  it("shows the server's reason when a choice is refused", async () => {
    api({
      putConfig: {
        status: 409,
        body: {
          ...errorExample(),
          code: "missing_api_key",
          message: "no API key is set for Mistral. Add one first in Settings.",
        },
      },
    });
    render(<App />);
    fireEvent.change(await screen.findByLabelText("Model for FMEA"), {
      target: { value: "openai/gpt-4o" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save models" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "missing_api_key",
    );
  });

  it("has a Settings link in the header that opens it", async () => {
    window.history.replaceState({}, "", "/projects/p1/stages/journey");
    api();
    render(<App />);
    fireEvent.click(await screen.findByRole("link", { name: "Settings" }));
    expect(window.location.pathname).toBe("/projects/p1/settings");
    expect(
      await screen.findByRole("heading", { name: "Settings" }),
    ).toBeTruthy();
  });

  it("on a first run, with no project yet, shows the keys so one can be added before anything else", async () => {
    window.history.replaceState({}, "", "/settings");
    const { mock } = api({ noProjects: true });
    render(<App />);
    expect(await screen.findByRole("region", { name: "OpenAI" })).toBeTruthy();
    expect(
      screen.getByText(/open a project to choose its models/i),
    ).toBeTruthy();
    expect(mock.calls.some((c) => c.includes("model-config"))).toBe(false);
    expect(window.location.pathname).toBe("/settings");
  });

  it("opening Settings with no project in the address picks the first project and keeps Settings open", async () => {
    window.history.replaceState({}, "", "/settings");
    api();
    render(<App />);
    expect(
      await screen.findByRole("table", { name: "Model for each stage" }),
    ).toBeTruthy();
    expect(window.location.pathname).toBe("/projects/p1/settings");
  });

  it("keeps the providers on screen while it refreshes after a save", async () => {
    api();
    render(<App />);
    const mistral = await screen.findByRole("region", { name: "Mistral" });
    fireEvent.change(within(mistral).getByLabelText("API key"), {
      target: { value: "typed-mistral-KEY1234567890wxyz" },
    });
    fireEvent.click(
      within(mistral).getByRole("button", {
        name: "Check and save Mistral key",
      }),
    );
    await waitFor(() =>
      expect(screen.queryByText("Loading the providers…")).toBeNull(),
    );
    expect(screen.getByRole("region", { name: "OpenAI" })).toBeTruthy();
  });
});
