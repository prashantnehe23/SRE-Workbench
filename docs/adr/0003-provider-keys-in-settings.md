# ADR 0003: Provider keys typed into Settings

Status: accepted (owner decision, 30 Nov 2026)

## Context

R12 and story S0.8 said provider keys come from environment variables only. That kept keys out of
the browser, files and logs, but it meant a person had to set variables and restart the workbench
before they could try a model, and there was no way to choose a model at all (`WORKBENCH_MODEL`
was the only control).

The owner's `fmea-automation` repository solves this with a Settings page: a person types a key,
the server checks it with the provider, and it is stored encrypted with a secret key taken from an
environment variable (Fernet, values written as `enc:v1:<token>`; its ADR-026). The owner asked for
the same here, and chose it over keeping environment-only keys.

## Decision

* A key may come from the environment (as before) or be typed into Settings. A typed key wins.
* A typed key is checked first with a cheap call to the provider's model list. A key the provider
  rejects (401 or 403) is refused and not stored; one that cannot be checked is stored and shown as
  `unverified`.
* It is stored in the operational database (R17), encrypted with Fernet when `WORKBENCH_SECRET_KEY`
  is set. The format is the same as the `fmea-automation` repository's, so each reads the other's
  values (a test decrypts a value made by its Python implementation). Without a secret key a typed
  key is stored as typed, and the API and the screen say so (`key_storage: plaintext`): acceptable
  for a local trial, not for anything shared.
* `cargo run -p server --bin generate-secret-key` makes a new secret key. If it changes, stored
  keys cannot be read; they are shown as `undecryptable`, never guessed.
* R12 still holds in its important half. A key is never returned (only dots and its last four
  characters), never logged, never sent to a model, never put in an error. The only schema field that
  can carry a key is the write-only request field `ProviderKeyBody.api_key`; a contract test allows
  that one field and fails for any other, and fails if that schema appears in any response.
* The model for each stage is chosen per project: a default and optional overrides for the five
  stages that use a model (journey, code, FMEA, SLIs, SLO explanation), from a catalogue of models
  that have a price (a model with no price cannot be held to the cost cap).

## Consequences

* A key typed in the browser passes through it once, on the way in. That is the cost of the
  convenience; the form is a password field and is emptied after saving.
* A database file now holds keys. Encrypted, they are only as safe as `WORKBENCH_SECRET_KEY`; plain,
  they are only as safe as the file. Backups of the database carry them.
* New dependency: the `fernet` crate (RustCrypto backend, no OpenSSL).
* Only OpenAI and Mistral are offered. Anthropic, Azure, Gemini, local endpoints and custom model
  names (all in `fmea-automation`) would each need an adapter profile and are not built.
* Reasoning levels and live price refresh from `fmea-automation` are not built either.
