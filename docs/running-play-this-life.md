# Running Play This Life

What it takes for the Rust binary to run Play This Life (PTL) the way
Karaka's TypeScript CLI runs it today: every row of PTL's
`karaka/karaka.cordis.yml` and `karaka/agents/*/agent.cordis.yml`, its
`.mjs` modules, and the TypeScript profile rows it inherits, each with
what the binary can express now (`KARAKA_PLUGINS`, `KARAKA_PRESETS`, the
environment) and what is missing.

Tick an item when the binary can express it. `open-ends.md` holds the
reasons and plans; this list is the checklist. Read from
`aug-finalizations/founder-game-todo` and `aug-finalizations/karaka`
(read only), 2026-11-29.

## How PTL starts

`scripts/karaka-local.mjs` runs `@karaka-ai/cli start` in `karaka/`,
which runs `@karaka-ai/agent`'s binary with `KARAKA_HOME=<project>/.karaka`.
That binary runs dsh's CLI with `--profile karaka --patch karaka.cordis.yml`
and `DSH_HOME` set to `KARAKA_HOME`. So PTL's file patches the profile's
rows by id and inserts its own, and dsh's launcher reads `./.env` and
`$DSH_HOME/.env` first.

## What blocks reading PTL's files as they are

- [ ] **`!!js` values.** `yaml-rust2` reads an unknown `!!` tag as the
  expression's text, so every computed value arrives as a literal string.
  The values PTL computes (variable, default):
  `KARAKA_MAX_OUTPUT_TOKENS` (393216 for DeepSeek, 128000 for Anthropic),
  `KARAKA_MODEL` (`claude-haiku-5-5`), `KARAKA_DATABASE_URL` (as a
  boolean, twice), `KARAKA_APPLICATION_ID` (`play-this-life`),
  `KARAKA_BROWSER_ISSUER` then `SITE_URL` (`http://localhost:3002`),
  `KARAKA_BROWSER_AUDIENCE` (`play-this-life-karaka`),
  `KARAKA_BROWSER_MAX_TOKEN_AGE_SECONDS` (1800), `KARAKA_BROWSER_KEY_ID`
  (`play-this-life-browser-v1`), `KARAKA_BROWSER_PUBLIC_KEY`,
  `KARAKA_BROWSER_FRONTEND_ORIGINS` then `SITE_URL` (split on commas),
  `KARAKA_REASONING_EFFORT` (`medium`), `KARAKA_ADMISSION_ENDPOINT`,
  `KARAKA_DATABASE_SSL_CA_FILE`, `KARAKA_TENANT_ID` then
  `KARAKA_APPLICATION_ID` (`play-this-life`), `KARAKA_TOOL_ENDPOINT`,
  `KARAKA_USAGE_ENDPOINT`, `KARAKA_MAX_STEPS` (100), `KARAKA_MAX_WORK_MS`
  (600000), `process.cwd()` (twice), and the profile's
  `KARAKA_SYSTEM_PROMPT`.
- [x] **The file itself.** `karaka --patch karaka.cordis.yml` reads it as
  dsh's `--patch` does, over built-in rows that are Karaka's profile's:
  id patches, `- insert:`, `disabled`, rows by package name, agent
  presets inline (patch files, step A).
- [ ] **Rows named by path** (`./plugins/…/index.mjs`, `./persona.mjs`):
  refused, naming the row: Karaka runs only the plugins built into it.
  A design question for Play This Life; see the hand-back list in
  port-notes, "Patch files, step A".
- [x] **Rows named after the profile's ids** (`agent-preset-registry`,
  `sessions`, `filesystem`, `working-directory`, `skill`, `tool-skill`,
  `approval`, `user-questions`, `system-prompt`): a patch file patches
  them by id, or inserts them by package name.
- [x] **`cordis:include`** in a preset: read as dsh reads it, the path
  from the profile's directory, `$DSH_HOME/profiles/karaka`, so PTL's
  `../../../agents/<id>/agent.cordis.yml` reaches its agent files
  (patch files, step B).

## `karaka.cordis.yml`, top level

- [x] **`llm-deepseek`** (`thinking: enabled`, `reasoningEffort: max`,
  `maxTokens`): an `llm-deepseek` row, as written, registering
  `deepseek-official` (step 1 of model providers). Its `maxTokens` is
  `!!js`, so it needs a literal.
- [x] **`agent-default-model`** (`anthropic`, `KARAKA_MODEL` or
  `claude-haiku-5-5`, `medium`): the row, as written (step 3 of model
  providers), its route checked against the rows' at start. Its `model`
  is `!!js`, so it needs a literal.
- [ ] **`sessions`** (`disabled` when `KARAKA_DATABASE_URL` is set):
  `KARAKA_SESSIONS` or a `session-postgres` row, not both. Missing: a
  computed `disabled`.
- [ ] **`server-auth`** (`disabled: true`; `delegated-access` supplies
  auth): the binary then refuses `mcp-application` and `application-http`
  without a server-auth row. Missing: delegated auth.
- [x] **`agent-preset-registry`** (`default: main-agent`): `KARAKA_PRESET`.
- [x] **`preset-application`** (`disabled: true`): the binary has no
  built-in application preset.
- [x] **`application-catalog`** (`servers: [play_this_life]`): as written.
- [ ] **`browser-auth`** (`applicationId`, `issuer`, `audience`,
  `maxTokenAgeSeconds`, ES256 `keys`): every key is accepted. Missing:
  literal values for the `!!js` ones.
- [ ] **`application-http`** (`path: /v1`, `handleQuestions: false`,
  `browserPath`, `browserAgentIds`, `browserMethods`, `browserOrigins`):
  every key is accepted. Missing: a literal `browserOrigins`; the row also
  needs server-auth and storage.

## `karaka.cordis.yml`, inside `insert`

- [x] **Three `dsh-agent-preset` rows** (`main-agent`,
  `completion-assessment`, `ginger-memory`): read from the patch file,
  each including its agent file. The agent files' own rows are below.
- [x] **`filesystem`**, **`skill`**, **`tool-skill`**, **`user-questions`**:
  mounted by default.
- [x] **`working-directory`** (`defaultDirectory: process.cwd()`): the
  binary's default is the process's directory.
- [ ] **`approval`**: mounted by default, policy from `--approval-policy`.
  Missing: scoping it to main-agent's preset.
- [x] **`llm-anthropic`** (`dsh-llm-pi-ai`: `apiKeyEnv`, `reasoning`, a
  `models` entry with `contextWindow: 1000000` and `maxTokens`): the row
  as written, registering `anthropic` beside `deepseek-official` (step 2
  of model providers). Its `reasoning` and `maxTokens` are `!!js`, so
  they need literals.
- [ ] **`delegated-access`** (`./plugins/delegated-access/index.mjs`):
  **not ported.** Per-call tool credentials from the app's admission
  grant; the `/v1/delegated-access`, `/karaka/browser/applicationCreate`
  and `applicationPrompt` routes; the SSE browser chat (prompt, answer,
  attach, cancel); `/v1/health`.
- [x] **`tool-todo`** (`allowParallelInProgress: false`): a `tool-todo`
  row in `KARAKA_PLUGINS`, as written. Without a row the binary mounts it
  as dsh's base bundle does, `allowParallelInProgress: true`.
- [ ] **`session-persistence-postgres`** (path-named): ported as the
  `session-postgres` row; keys match. Missing: the path name, a literal
  `caFile`, and "only when a database URL is set" becomes "include the row
  or not".
- [ ] **`assessment-events`** (path-named): ported; all nine keys match.
  Missing: the path name, literal values; `serviceCredential` is a
  stand-in for PTL's service token.
- [ ] **`play-this-life-tools`** (`@karaka-ai/mcp-application`):
  expressible with literals. Missing: PTL signs a token per call from the
  chat's grant; the binary sends server-auth's fixed `toolCredential`.
- [ ] **`application-run-policy`** (path-named): ported; keys match.
  Missing: the path name, literal numbers and URL; the binary also needs
  `usageCredential` (a stand-in), which PTL's row lacks.

## Profile rows PTL inherits unpatched

- [x] `karaka-startup`, `llm`, `llm-retry`, `session`,
  `session-projection`, `session-query` (`:memory:`, `never`), `tools`,
  `agent`, `agent-loop`, `identity`, `deepseek-extensions`: ported and
  mounted.
- [x] `webserver`: `KARAKA_HOST` and `KARAKA_PORT`, same defaults.
- [x] `application-mcp`: off without `KARAKA_MCP_URL`.
- [x] `credentials` (`dsh-credentials-local`): the store and the `.env`
  layers are read; writes and the watcher are step C.
- [ ] `session-log-deepseek` (`enabled: false`) and no compaction: the
  binary mounts both by default; matching the profile takes a
  `session-log-deepseek` row with `enabled: false` and `disabled: true`
  rows for `compaction-basic` and `tool-result-pruner`.
- [ ] `system-prompt` (`includeHarnessIdentity: false`,
  `includeRuntimeContext: false`, `personaPrefix` from
  `KARAKA_SYSTEM_PROMPT`): `KARAKA_SYSTEM` only. No effect for PTL, whose
  three personas set `complete: true`.
- [ ] `timer`: not ported.
- [ ] `storage`: the hub alone, inert; waits for its first consumer.
- [ ] `server-auth`'s `KARAKA_APPLICATIONS` (JSON in a variable): the
  binary takes server-auth rows instead.

## `agents/*/agent.cordis.yml`

- [ ] **`persona`** (`./persona.mjs` or `../persona.mjs`, three agents):
  `prefix`, `complete` and `includeRuntimeContext` are accepted. Missing:
  the path name, and main-agent's `guides` (its `main-agent/persona.mjs`
  appends each guide file without its frontmatter).
- [ ] **`skill-filesystem`** (`../skill-filesystem.mjs`, main-agent and
  completion-assessment): keys accepted. Missing: the path name;
  completion-assessment's `customSkillDirs` is `process.cwd()` plus a
  path.
- [x] **`main-agent-tools`** (`./tools.mjs`: ask-user for main-agent's
  agents only): a `tool-ask-user` row in main-agent's preset. With a
  presets file only such a row mounts the tool, and the preset's tool
  policy doesn't need to name it, as main-agent's allow list doesn't.
- [x] **`tools`** (`@karaka-ai/agent/tool-policy`, `mode: native`,
  `allow`), all three agents.
- [x] ginger-memory has no skill row, so no skills, as in PTL.

## `.mjs` modules

- [x] `agents/persona.mjs`: re-exports `dsh-persona` (`karaka-persona`).
- [ ] `agents/main-agent/persona.mjs`: the `guides` wrapper; not ported.
- [x] `agents/skill-filesystem.mjs`: re-exports `dsh-skill-filesystem`
  (`karaka-skill-filesystem`).
- [x] `agents/main-agent/tools.mjs`: ask-user per preset; see above.
- [ ] `plugins/delegated-access/index.mjs`: not ported; see above.
- [x] `plugins/application-run-policy/{index,usage-outbox}.mjs`:
  `karaka-application-run-policy` (signer is a stand-in).
- [x] `plugins/assessment-events/index.mjs`: `karaka-assessment-events`
  (service token is a stand-in).
- [x] `plugins/session-postgres/{index,store,runtime,provision}.mjs`:
  `karaka-session-postgres` and `karaka provision-postgres`.

## The environment

- [ ] **Variable names.** PTL reads `KARAKA_REASONING_EFFORT`,
  `KARAKA_MAX_OUTPUT_TOKENS` and `KARAKA_SYSTEM_PROMPT`; the binary reads
  `KARAKA_EFFORT`, one `KARAKA_MAX_TOKENS` and `KARAKA_SYSTEM`.
- [x] **The owner variables.** `KARAKA_APPLICATION_ID` and
  `KARAKA_TENANT_ID` alone no longer stop the start: only
  `KARAKA_USER_ID`, which only the binary reads, asks for a CLI owner,
  and needs the other two. Karaka's TypeScript identity reads none of
  them.
- [x] **The harness home.** With `--patch`, the binary takes it as
  Karaka's launcher gives it to dsh: `KARAKA_HOME`, else `DSH_HOME`, else
  `./.karaka`.
- [x] **`.env` files**: `./.env` and `$DSH_HOME/.env`, layered under the
  environment, as dsh's launcher reads them.
