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
  without a server-auth row. PTL's file keeps the row, with its
  application's `publicKeys`, so the chat API takes `chats` tokens (C1b)
  and its tool endpoint gets `tools` tokens carrying the grant (C2). The
  application then has no `chatCredential` or `toolCredential`.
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
- [ ] **`approval`**: mounted by default; the row, as PTL writes it (no
  config) or with dsh's `policy: ask | never`, is read in
  `KARAKA_PLUGINS` and `--patch` for every command. With the row,
  `--approval-policy` is refused. Missing: scoping it to main-agent's
  preset.
- [x] **`llm-anthropic`** (`dsh-llm-pi-ai`: `apiKeyEnv`, `reasoning`, a
  `models` entry with `contextWindow: 1000000` and `maxTokens`): the row
  as written, registering `anthropic` beside `deepseek-official` (step 2
  of model providers). Its `reasoning` and `maxTokens` are `!!js`, so
  they need literals.
- [ ] **`delegated-access`** (`./plugins/delegated-access/index.mjs`):
  ported as `karaka-delegated-access` (service tokens, steps C1
  to C4): admission on the contract, the grants,
  `/v1/delegated-access`, `/v1/health`,
  `/karaka/browser/applicationCreate` and `applicationPrompt`, and the
  grant on the application's tool calls, and the browser chat
  `/karaka/browser/chat` (C3, C4). Missing: literal values, and
  `applicationId` in the row.
- [x] **`tool-todo`** (`allowParallelInProgress: false`): a `tool-todo`
  row in `KARAKA_PLUGINS`, as written. Without a row the binary mounts it
  as dsh's base bundle does, `allowParallelInProgress: true`.
- [ ] **`session-persistence-postgres`** (path-named): ported as the
  `session-postgres` row; keys match. Missing: the path name, a literal
  `caFile`, and "only when a database URL is set" becomes "include the row
  or not".
- [ ] **`assessment-events`** (path-named): ported; all nine keys match.
  Missing: the path name, literal values. The worker route takes an
  `assessment-work` service token checked with the application's
  `publicKeys` in server-auth (service tokens, step B).
- [ ] **`play-this-life-tools`** (`@karaka-ai/mcp-application`):
  expressible with literals. Each call gets a `tools` token carrying its
  request's grant (C2), as PTL signs one per call; the application has
  `publicKeys` in server-auth and no `toolCredential`.
- [ ] **`application-run-policy`** (path-named): ported; keys match.
  Missing: the path name, literal numbers and URL. Each delivery attempt
  signs a fresh `usage` token with server-auth's signing key (service
  tokens, step B), so the binary needs server-auth's `karakaId`,
  `signingKeyId` and `signingKeyCredential`.

## Profile rows PTL inherits unpatched

- [x] `karaka-startup`, `llm`, `llm-retry`, `session`,
  `session-projection`, `session-query` (`:memory:`, `never`), `tools`,
  `agent`, `agent-loop`, `identity`, `deepseek-extensions`: ported and
  mounted.
- [x] `webserver`: `KARAKA_HOST` and `KARAKA_PORT`, same defaults.
- [x] `application-mcp`: off without `KARAKA_MCP_URL`.
- [x] `credentials` (`dsh-credentials-local`): the store and the `.env`
  layers are read; writes and the watcher are step C.
- [x] `session-log-deepseek` (`enabled: false`) and no compaction: with
  `--patch`, the built-in `session-log-deepseek` row already has
  `enabled: false`, and inserting a second row is refused as a duplicate.
  Matching the profile takes only `disabled: true` rows for
  `compaction-basic` and `tool-result-pruner`, which Play This Life's
  `karaka-service-tokens` branch has.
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
- [x] `plugins/delegated-access/index.mjs`: `karaka-delegated-access`;
  see above.
- [x] `plugins/application-run-policy/{index,usage-outbox}.mjs`:
  `karaka-application-run-policy` (usage signed with service tokens).
- [x] `plugins/assessment-events/index.mjs`: `karaka-assessment-events`
  (the worker's `assessment-work` service token).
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

## The rewrite Play This Life will make

**Decided, to be done in Play This Life later, not now.** The binary keeps
refusing `!!js` (it has no JavaScript evaluator) and rows named by a file
path (it has no alias table and reads no `.mjs`). Play This Life will
change its files instead: each computed value becomes a literal, written
per deployment, or is left to a variable the binary itself reads; each
path-named row is named by its package. Every package name below is one
a patch file may name (`patch.rs`,
`the_package_names_play_this_lifes_rewrite_uses_are_known`).

### `karaka.cordis.yml`

- **`llm-deepseek.maxTokens`** (`KARAKA_MAX_OUTPUT_TOKENS ?? 393216`):
  `maxTokens: 393216`.
- **`agent-default-model.model`** (`KARAKA_MODEL ?? 'claude-haiku-5-5'`):
  `model: claude-haiku-5-5`.
- **`sessions.disabled`** (`Boolean(KARAKA_DATABASE_URL)`): in the
  Postgres deployment's file, `disabled: true`; in the local one, no
  patch (the JSONL row stays).
- **`browser-auth`**: `applicationId: play-this-life`, `issuer`,
  `audience: play-this-life-karaka`, `maxTokenAgeSeconds: 1800`, and
  `keys: [{ id: play-this-life-browser-v1, algorithm: ES256, publicKey:
  <the PEM> }]`, each written per deployment (`issuer` is the site's URL,
  `http://localhost:3002` locally). The binary reads no variable for
  these.
- **`application-http.browserOrigins`**: the list written out, such as
  `[http://localhost:3002]`.
- **`working-directory.defaultDirectory`** (`process.cwd()`): drop the
  config; the binary's default is the process's directory.
- **`llm-anthropic`** (`@deepseek-ai/dsh-llm-pi-ai`): `reasoning: medium`
  and the model's `maxTokens: 128000`.
- **`delegated-access`** (`./plugins/delegated-access/index.mjs`, with
  `admissionUrl` and `origins` computed): `name:
  '@play-this-life/delegated-access'`, with `admissionUrl` and `origins`
  written out, and `applicationId: play-this-life` added (the plugin read
  `KARAKA_APPLICATION_ID`). It needs the browser-auth and application-http
  rows and server-auth's signing key. Its tools carry the grant through
  the `play-this-life-tools` row's `serverName`.
- **`session-persistence-postgres`** (`./plugins/session-postgres/
  index.mjs`): `name: '@play-this-life/session-postgres'`. Its `disabled`
  becomes including the row or not (only the Postgres deployment's file
  has it); `caFile` is written out, or dropped for the
  `KARAKA_DATABASE_SSL_CA` variable the row reads by default
  (`caEnvironment`).
- **`assessment-events`** (`./plugins/assessment-events/index.mjs`):
  `name: '@play-this-life/assessment-events'`, with `applicationId`,
  `tenantId`, `issuer`, `audience`, `keyId` and `origins` written out,
  `caFile` as above. It reads `KARAKA_BROWSER_PUBLIC_KEY` itself. The
  worker's key goes in server-auth's `publicKeys` for the application
  (`docs/service-tokens.md`).
- **`play-this-life-tools`** (`@karaka-ai/mcp-application`):
  `applicationId: play-this-life`, `url` written out
  (`http://127.0.0.1:3002/api/karaka/tools` locally).
- **`application-run-policy`** (`./plugins/application-run-policy/
  index.mjs`): `name: '@play-this-life/application-run-policy'`, with
  `applicationId`, `usageUrl`, `maxSteps: 100` and `maxDurationMs:
  600000` written out. Its tokens are signed with the server-auth row's
  `karakaId`, `signingKeyId` and `signingKeyCredential`
  (`docs/service-tokens.md`).

### `agents/*/agent.cordis.yml`

- **`persona`** (`./persona.mjs`, `../persona.mjs`, three agents):
  `name: '@deepseek-ai/dsh-persona'`, `prefix`, `complete` and
  `includeRuntimeContext` as written.
  - **main-agent's `guides`** (`[./skills/task-management/SKILL.md]`):
    Play This Life's own wrapper, not dsh's, and not ported. Chosen:
    Play This Life's config generator (`scripts/karaka-config.mjs` on its
    `karaka-service-tokens` branch) appends the guide's text, without its
    frontmatter, to `prefix`, as its `persona.mjs` did. The binary needs
    nothing new.
- **`skill-filesystem`** (`../skill-filesystem.mjs`, main-agent and
  completion-assessment): `name: '@deepseek-ai/dsh-skill-filesystem'`;
  completion-assessment's `customSkillDirs` (`process.cwd() + …`)
  becomes a literal directory, written per deployment.
- **`main-agent-tools`** (`./tools.mjs`, main-agent): a row
  `name: '@deepseek-ai/dsh-tool-ask-user'` in main-agent's file; its
  allow list needn't name the tool.

## Running it locally

How the full local run of 2026-12-01 was set up, on Play This Life's
`karaka-service-tokens` branch. Everything was throwaway and removed
afterwards; nothing touched a real database or `.env`.

- **Database.** Supabase's own Postgres image
  (`public.ecr.aws/supabase/postgres`), which has the `anon`,
  `authenticated` and `service_role` roles and the `auth` schema the
  migrations need. Apply `supabase/migrations/*` in file order, except
  `20261010082430_native_database_responses.sql`, which goes where
  `20261018007100` would sort (`scripts/database-schema.mjs` does the
  same). The app and Karaka both require TLS: give the server a
  certificate from a throwaway CA and point `DATABASE_SSL_CA_FILE` and
  `KARAKA_DATABASE_SSL_CA_FILE` at the CA.
- **Karaka's login.** `karaka provision-postgres <file>` with
  `DATABASE_URL` and the CA; the `KARAKA_DATABASE_URL` line it writes
  goes into `.env.local`.
- **`.env.local`.** `.env.example`'s keys, with three fresh ES256 key
  pairs (app service, Karaka service, browser; the private ones by
  `_FILE`), a random `BETTER_AUTH_SECRET`, placeholders for
  `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET`, and `KARAKA_BIN` at a
  release build. The model key goes in the launch command's
  environment, not the file.
- **A user.** Sign-up is closed and Google can't sign in locally, so:
  an `auth_user` row with `emailVerified`, an `appAdmins` row (billing
  isn't configured, and an admin skips it), and a password from
  `server/auth/reviewer-password.ts`'s `setReviewerPassword`. Sign in at
  `/reviewer`.
- **`npm run dev`.** If the machine's inotify instances run out (other
  dev servers hold them), Next.js loops on ".next/dev was deleted";
  `WATCHPACK_POLLING=true` fixes it. Once, after its Fast Refresh
  rebuilt, every app page stayed on "Loading…" with no errors until the
  stack was restarted; Karaka wasn't involved.
- **Expected in the log.** One `POST /api/karaka/tools 400` at start:
  Karaka's MCP client tries the newer handshake first, the app's tool
  server refuses it, and the client falls back, as dsh's SDK does.
