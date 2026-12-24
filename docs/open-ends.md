# Open ends

Everything left undone, in one place. `port-notes.md` explains each item
in the section named after it. When a step finishes, add what it left
undone here, and delete anything it closed.

Last updated 2026-12-24, after images.

## Needs you

- **The Anthropic key is refused.** The key in founder-game-todo's
  `.env.local` gets "invalid x-api-key". It may have been rotated or
  revoked. Real calls use DeepSeek until it's replaced.
- **Four file-watch tests skip on this machine.** This account has used
  up its inotify instances, about 219 against a limit of 128. To run them,
  close some editors, or run
  `sudo sysctl fs.inotify.max_user_instances=512`, then
  `cargo test -p karaka-fs-local --test watch -- --nocapture` and
  `cargo test -p karaka-skill-filesystem --test filesystem the_real_watches -- --nocapture`.
  The skill provider's real-watch case has never run here; its scripted
  watch cases do. For the same reason `karaka chat` shows no skill
  catalog here (tried live: the model answered "none"): its watches
  won't start, so the catalog is incomplete and left out, as dsh leaves
  it. `karaka ask` doesn't watch, and a live `ask` loaded the skill.
  (Skills, step C)
- **Directory listing order.** Karaka sorts names by their bytes, so
  capitals come first. dsh sorts by the machine's locale. Keep bytes, or
  switch to a case-insensitive sort that comes close to dsh. Skill
  discovery follows the same order, where dsh sorts a root's entries with
  `localeCompare`.
- **Service tokens between the app and Karaka.** Decided: Karaka defines
  the contract and the app will use Karaka's SDK for it; the spec is
  `service-tokens.md`, its choices decided. Nothing in founder-game-todo
  or aug-finalizations/karaka changes until separately approved. Steps A
  and B built the tokens (`karaka-server-auth::token`) and wired them:
  the run policy signs a fresh `usage` token per delivery attempt, and
  `/v1/assessment-work` verifies `assessment-work` tokens, both from the
  `server-auth` row's `karakaId`, signing key and application
  `publicKeys`. The stand-in (`FixedServiceCredential`,
  `usageCredential`, `serviceCredential`) is gone; the old keys are
  refused with a pointer to the new ones. Play This Life's own worker and
  usage route still use its `service-auth.ts` tokens (`app`/`service-api`
  and its own claims), so they and Karaka refuse each other until the app
  uses Karaka's SDK (below). Left:
  - **Step C, delegated access** (`karaka-delegated-access`). Built:
    admission (C1: the `admission` token, the browser credential in
    `X-Karaka-User-Credential`, the answer's `grant`), the grants, the
    `/v1/delegated-access` probe, the admitted `applicationCreate` and
    `applicationPrompt`; `/v1/health` and `chats` tokens on
    application-http's `/v1` (C1b); the browser chat, its `prompt`,
    `attach`, `answer` and `cancel`, with questions and approvals held
    for the browser (C3, C4); and the grant on tool calls (C2:
    a `tools` token per request, carrying the turn's grant; none for a
    worker; the expired-grant message otherwise). An application with
    keys has no `toolCredential` (decided: the C1b per-route rule, on the
    tool endpoint). Left:
    - **Approvals aren't tested live: decided.** dsh's approval row
      only sets the policy; a call asks through a `tools/pre-execute`
      listener answering `ask` or the sandbox's escalation
      (`sandbox/sandbox/src/escalation.ts`), and dsh's other sources are
      the experimental `hooks-claude-code`, `hooks-codex` and
      `auto-review`. None is ported and Play This Life mounts none, so
      the browser chat's approval hold (C4) is tested only in
      `karaka-delegated-access` until a deployment needs a source. When
      one does, porting `hooks-claude-code` (a row running an external
      pre-tool hook whose `ask` asks) is the smallest way in.
    - **Steering checks the log's open turn only.** Play This Life also
      requires the agent's status to be `running`; Karaka's agents
      don't report one. A turn left open in the log by a crash would be
      steered into rather than prompted. (C3)
    - **The probe's and admission's application is a row key.** Play
      This Life reads `KARAKA_APPLICATION_ID`, else `play-this-life`; the
      binary already uses that variable for the one session `ask` opens,
      so the row names it (`applicationId`).
  - **The TypeScript side is built but not released.** `@karaka-ai/sdk`
    has `signServiceToken`, `createServiceTokenVerifier`, `issueGrant`
    and `verifyGrant` on its `service-tokens` branch, which is pushed but
    not merged or published (publishing is your call). It verifies the shared
    vectors, and Rust verifies the tokens it signed (`ts-signed.json`).
    Play This Life is moved onto it, and onto the Rust binary, on its
    `karaka-service-tokens` branch (a worktree at
    `nov-finalizations/play-this-life-tokens`): the app's
    tokens and grants through the SDK, the grant's browser session kept
    on the admission (`chatAdmissions.sessionId`), a config generator in
    place of `!!js`, the launch scripts on `KARAKA_BIN`, and its
    TypeScript plugins removed. The branch is pushed; it vendors the
    SDK's file (byte-identical, verified against the shared vectors)
    until an SDK release, so it runs on the published alpha.7. Its image
    builds the binary from a pinned karaka-unchained commit. Live
    checks with real DeepSeek passed on JSONL and on Postgres (a
    memory worker's turn, `save_memory` through Play This Life's tool
    gate, usage verified, a replay refused, the history back after a
    restart). A full local run of the app passed too, with real
    Anthropic (`claude-haiku-5-5`, the profile's default), on a throwaway
    Supabase Postgres with all 277 migrations: browser sign-in,
    onboarding and Home chat streamed over the browser socket, tool
    calls under the user's grant (admission stored `sessionId`), usage
    accepted, a question answered from the browser, a cancel recorded
    as `turn/end` aborted by the user, and after restarting the whole
    stack the chat's history back from Postgres and a follow-up turn
    that remembered it ("Running it locally" in
    `running-play-this-life.md`). The cutover rehearsal on a restored copy of production
    passed (2026-12-01): every stored session read with no failure and
    no difference, two real multi-turn chats continued with a completed
    turn, and the assessment worker ran queued work (port notes,
    "Reading every stored chat"). **Production runs on the Rust binary
    since 2026-12-01** ("The production cutover" in the port notes).
    The app's `main` is the released commit, so ordinary releases ship
    the binary from now on. Left: an SDK release, when a second
    application needs it.
  - **No key, no warning.** A `serve` with an assessment-events row
    whose application has no `publicKeys` starts, and refuses every
    worker token as `SERVICE_TOKEN_KEY`, as the contract has an
    unconfigured verifier. Only the log says why.
  (Service tokens, steps A and B; Application run policy; Assessment
  events)

## Small fixes in what is built

- **The `.env` parser was checked against Node 24.19 only** (36 cases, `karaka-launch-environment/tests/dotenv.rs`), not 22.19, which dsh also supports. (Credentials, step A)
- **Endpoints settle before presets only by plugin order.** Nothing
  requires an application endpoint, so the kernel doesn't hold the
  presets for it. They start after it only because the list puts them
  later, and nothing an endpoint requires comes later still. Moving the
  JSONL plugins to the end once put the authority, and so the endpoint,
  after the presets, which then broke on an unsettled catalog. A port
  the endpoints provide and the presets require would make it hold
  whatever the order. (HTTP ingress, step 2)
- **Compare agents by `instance()`, not by `Arc`.** The loop gives tool
  calls a different `Arc` from the one `Agents::open` returns.
  `Agent::instance()` gives both the same identity. Nothing is wrong
  today, but it's easy to trip over. (User questions)
- **Unverified: DeepSeek thinking signatures.** It isn't known whether
  DeepSeek signs thinking blocks, or accepts unsigned ones back. Multi-turn
  calls now work, so this can be checked. (Second audit against dsh v4)
- **pi-ai's per-message effort markers** aren't ported. (Second audit)
- **Assistant messages that stopped with an error** stay in the history
  sent to the model. (Second audit)
- **The skill catalog scans the whole log each step.** It looks for the
  newest catalog still on the surface over a copy of every event, as dsh
  does. A long session would want the latest catalog kept as the log
  grows. (Skills, step C)
- **Postgres storage, small differences from the plugin:**
  - a seeded `create` without a count passes, since `CreateOptions`
    can't tell "not given" from 0;
  - snapshots have no `eventCount`;
  - a URL query parameter tokio-postgres doesn't know is refused, where
    postgres.js passes it on;
  - the default roots are the system's, not Node's bundled list;
  - a row Node wrote with a lone surrogate (`\udXXX`) doesn't read.
    Production had none at the rehearsal, nor on a fresh copy read
    just before the cutover.

  (Session storage in Postgres)
- **Background write failures aren't logged.** The `LiveWriter` keeps a
  failed batch for the next drain, silently. dsh warns through its
  logger, and the Postgres plugin logs `Karaka session background drain
  failed; buffered events retained.` (Durable sessions; Session storage
  in Postgres)
- **The run policy's "already answered" check is dormant, as in Play This
  Life.** `toolDecision` looks for a `tool-result` content block with the
  call's `toolCallId` in the turn's `tool/result` events, but a dsh v4
  result names its call on the message (`message.toolCallId`), so the
  check never matches. It is ported as written (a test shows it), and the
  turn's end and the dispatched-once set still stop a replay within one
  runtime. Reading `message.toolCallId` would fix it, in Play This Life's
  plugin too, which needs your approval there. (Application run policy)
- **The run policy reads the log as JSON per call.** Its guard and its
  usage records serialize the events of the types they read, each time,
  to keep the plugin's JavaScript semantics. A long session would want
  typed reads. (Application run policy)
- **`ask` against dsh's headless runner, what isn't ported:**
  - `--json`'s event stream, which is also the only place dsh reports a
    fresh run's id: without it, `ask` prints none, so a fresh run's id is
    found in the store;
  - streaming reasoning to stderr under `dsh: reasoning:`, and printing
    the final text at the end rather than as it is written;
  - waiting for subagents' settlement before the run ends;
  - two of its task rules: a lone `-` mixed with other words is a usage
    error, and a piped task is sent verbatim, where `ask` trims it.

  (`ask`, as dsh's headless runner)
- **Piped answers aren't echoed.** With `printf '2\n' | karaka ask …`,
  the model's reply starts on the question's `> ` prompt line, because
  nothing ends that line. In a terminal, the Enter key does. The terminal
  answerer should end the line itself when stdin isn't a terminal. (The
  ask_user_question tool)

### Tests

- **Two tests fail now and then on a busy machine,** a few times in a
  hundred, and did before images: karaka-cli's
  `the_browser_chat_answers_questions_and_cancels`, where an attach may
  also see the `tool/call` logged as the stream paused, and
  karaka-fs-local's `a_dropped_write_leaves_no_staging`, which looks for
  the staging file before the dropped write has removed it.
- **`serve_listens_until_sigterm` failed once.** In one full workspace
  run during model capacity it failed at the SIGTERM shutdown's checks
  (`karaka/tests/cli.rs`, the child's status or its last stderr line);
  it passed alone, in three runs of the CLI tests, and in every full run
  since, here and in the coordinator's. Likely timing under load; if it
  recurs, capture the child's stderr in the assertion message.
  (Compaction, step C)

## Waiting on missing infrastructure

### The kernel

- **No optional ports.** A plugin either requires a port or can't read
  it. dsh's compaction-basic runs the tool-result pruner when one is
  mounted (`ctx.get('toolResultPruner')`); here whoever mounts both wires
  them (`CompactionBasicPlugin::with_tool_result_pruner`). (Compaction,
  step E)
- **No teardown.** Plugins never unload, and a failed start doesn't roll
  back the plugins that already started. Because of this:
  - `todo_write`, `working_directory` and the other built-in tools stay
    registered for the runtime's life, since no plugin unloads. The
    registry itself can remove a tool now, through its
    `ToolRegistration`, as the MCP bridge does for each generation;
  - `WorkingDirectory::stop()` and `UserQuestions::close()` have to be
    called by hand;
  - session-postgres's drain on dispose is done by hand: `chat` and
    `serve` end with `Storage::close`, which drains every writer, then
    closes the store and lets its lock go. A runtime stopped any other way
    loses what wasn't drained, and holds the lock until its connection
    drops. There is no `session/disposed`, so one session's handle stays
    open until then, and its final drain failure (`Karaka session final
    drain failed.`) isn't logged; (Session storage in Postgres)
  - a broken preset's plugins keep what they registered before failing:
    under its scope, where no chain reaches it, and anything registered
    globally, which stays live. dsh disposes the preset's scope.
    (Presets, step 2)
  - the assessment doorbell's connection and its event streams stop only
    with the process: the plugin's disposer, which ends the connection,
    has no counterpart; (Assessment events)
  - the run policy's 5-second retry and its turns' timers stop only with
    the process, and with no `session/disposed`, a session's budget stays
    until its turn ends. Its guard, step limit, listener and front
    answerers stay registered for the runtime's life; (Application run
    policy)
  - agents never close, so an application endpoint's tools registered for
    a session stay while the endpoint does. Karaka takes them back with
    the agent's scope. (MCP application, step A)
- **Hooks.** Some exist as small registry ports: request errors, inbox
  signals, the pre-step hook, prompt assembly listeners, the
  user-questions and approval answerer chains, and the tool registry's
  `tools/pre-execute` gate and its `tools/execute` waterfall. Still
  missing: `tools/post-execute`, `agent/turn-stopping`. The pre-step decision has
  no `startsRequestSeries`, which only dsh's goal round driver sets
  (compaction starts a new series through the surface's replacement
  count). (Kernel gaps; Compaction, step D2;
  Skills, step C)
- **`presentAs` and `tools/result`** in the tool registry aren't ported.
  (Approvals, step B; Presets, step 1)
- **Per-agent composition.** Every registry files registrations under a
  preset's or a session's scope, and an agent sees them through its
  chain. Presets exist (`karaka-agent-presets`), each agent's chain
  names its session's preset, and the binary reads presets from
  `KARAKA_PRESETS` with `persona`, `tool-policy`, `skill-filesystem`,
  `mcp-client` and `tool-ask-user` rows. What is left:
  - Play This Life's other per-preset plugins, as `PresetPlugin`s, and
    the binary's file accepting them: only those five rows exist;
  - Play This Life's persona `guides` field: dsh's persona has none, so
    it is Play This Life's own wrapper, not ported;
  - main-agent's approval gate, to be scoped to main-agent's preset;
  - `composeFrom`: a child agent joining its parent's preset. It waits on
    child agents.

  `RequestErrorHooks` and `InboxHooks` are still global only. (Kernel
  gaps; Skills, steps A, B and C; Presets, steps 1, 2 and 3)
- **The user's default preset.** dsh's registry config has a
  `selectedDefault`, the user's choice of default, edited through
  Settings, which new sessions use over the deployment's `default`. It
  waits on a settings service. (Presets, step 2)
- **Picking a preset when creating a session.** The application routes
  name a new chat's preset in its header (`DurableSessions::open_with`),
  as dsh's `agents.create` takes `meta.agentPreset`. The loop's own
  `open` still writes the default, so a host opening a session itself
  writes the header first, or selects while the session is blank. The
  rest comes with dsh's session controller. (Presets, step 2; HTTP
  ingress, step 3)
- **No `agent-preset/selected` notice.** dsh emits it when a session logs
  a selection. Karaka has no event bus; a client can watch the
  `agentPreset` projection instead. (Presets, step 2)
- **A logger.** dsh warns on a torn log tail and a failed background
  batch. Karaka writes nothing, or prints to stderr. The skill registry
  keeps its warnings (ignored duplicates, skipped providers, panicking
  change listeners, and what a provider reports through its control's
  `warn`, such as skipped skill files and failed watches) for
  `SkillRegistry::warnings()`, until a logger takes them. dsh also warns
  `agent preset <id>: <reason>` when a preset breaks; Karaka keeps the
  reason in the roster only. The MCP servers' lines (retries, giving up,
  failed syncs and closes) are kept by the `McpClients` port
  (`lines()`), and the binary prints the warnings and errors on stderr.
  An application endpoint's lines, and a registration it skipped while
  attaching an agent, go to its plugin's `on_log`, or nowhere, and so do
  compaction-basic's, which the binary prints on stderr. (Durable
  sessions, parts A and B; Skills, steps A and B; Presets, step 2; MCP
  client, steps A and B; MCP application, step A; Compaction, step D2)

### The agent loop

- **Parallel tool calls and exclusive barriers.** Calls run one after
  another. (Agent loop, step one)
- **`concludesTurn`**, which lets a tool end the turn. (Agent loop, step
  one)
- **Tool calls have no cancel signal.** A cancelled call's future is
  dropped. Questions and approvals both take a `karaka-fs` `AbortSignal`,
  but a tool has none to pass on. So `ask_user_question`'s request carries
  no signal, and an answerer sees a cancel only as its own future being
  dropped. An approval asked from a tool call is the same: it can't log
  `cancelled`, since the dropped future logs no `approval/decided`. The
  gate has no signal checks either, so dsh's "cancellation overtakes the
  approval" result can't arise; a dropped call simply never runs. The
  `skill` tool's lookups, and the pre-step's catalog and invocation
  lookups, get no signal either: the loop drops the pre-step chain on a
  cancel. (The ask_user_question tool; User approval; Approvals, step B;
  Skills, step C)
- **Tool results carry text only.** dsh's also carry images, a
  structured error `{ name, code, reason }` (a gate denial's `info`
  included), presentation data and extra context for the next step. Play This Life shows its upgrade prompt on
  the `pro_required` code. An MCP tool's result is the text projection
  dsh's model sees: images refused as text (no attachment store),
  audio and embedded resources as placeholders, and `structuredContent`
  checked and then not shown; the canonical value dsh keeps for
  programmatic callers is gone. (Audit: what Play This Life reads; MCP
  client, step B)
- **Developer messages for tool additions and removals.** Only the
  request header records a change of tools. (Agent loop, step one)
- **Inbox:** the `inserted` signal and the inbox's `replace` and `remove`
  aren't ported. (Agent inbox)
- **Child agents.** There are none, so `DELEGATED_CALLER` in user
  questions isn't checked, and no `approval/policy` with `source:
  "delegation"` is seeded into a child. (User questions; User approval)
- **`Agents::open` is synchronous.** (Durable sessions, part B)

### Sessions

- **v4's cross-row checks** (`assertReleasedV4Relationships`): turn, step
  and tool-call lifecycles, retries, compaction and the rest. The
  compaction events are typed in `karaka-compaction`, but nothing checks
  how they relate to each other or to the replacement they price
  (`session-format-v3-to-v4/src/relationships.ts`). (Part C; Compaction,
  step B)
- **Full payload adoption.** The typed reader checks the shapes it
  models, in its own words. (Part C)
- **Forks and seeded sessions.** (Part C)
- **Message projections** other than `image/offload`'s.
  (Part C)
- **The projection cache:** `hydrate` and `cachedSnapshot`, which come
  with the cache plugin. (Session projections)
- **The checkpoint policy's per-request barrier.** `chat` flushes once per
  turn instead. (Part A)
- **Smaller ones:** the cold-log memo, list concurrency, and
  frame-by-frame cancellation of zstd decoding. (Parts A and B)

### Clients

- **No wire to UI clients.** dsh's typert `@Remote` methods aren't
  ported. The user-questions "time remaining" stream is a plain Rust
  stream for now. The preset registry's `list` and `select` remotes are
  Rust methods (`roster`, `select`), with dsh's error codes and details.
  This comes with the HTTP ingress, whose webserver is built. (User
  questions; Presets, step 2)
- **Late replies from the terminal.** The binary mounts the legacy
  `ask_user_question`, as dsh's bundles do, so its questions block and
  never go pending. With the timed tool, a pending question would need a
  way to answer it later from `chat` (`UserQuestions::answer`), which
  isn't built. (The ask_user_question tool)
- **No presentation layer.** `presentCall` and other card data for UIs
  aren't ported, `skill`'s `Load skill <name>` among them. (The
  todo_write tool; Skills, step C)

### MCP

- **The modern era is partly ported.** A `2026-07-28` verdict works:
  the envelope on every message, the HTTP headers it implies, the
  `subscriptions/listen` change subscription, and the era's method set.
  Its `input_required` results, `Mcp-Param-*` headers, the `tools/list`
  response cache, and resuming `subscriptions/listen` aren't ported.
  (MCP client, step A)
- **The probe's corrective retry.** On an `UnsupportedProtocolVersion`
  (-32022) naming a mutual modern revision, the SDK retries the probe
  once. Karaka treats every JSON-RPC error as a 2025-era server; with one
  modern revision there is nothing else to retry with yet. (MCP client,
  step A)
- **Streamable HTTP extras.** Resuming a POST's SSE stream with
  `last-event-id` (the GET stream's resumption is ported),
  `terminateSession` (DELETE), and the SDK's OAuth, DPoP and 401 re-auth
  aren't ported. Per-request headers and refusing redirects are
  `HttpOptions`. (MCP client, step A; MCP application, step A)
- **MCP resources.** dsh's `mcp-resources` package, with its
  `list_mcp_resources`, `list_mcp_resource_templates` and
  `read_mcp_resource` tools over every server's resources, isn't ported.
  (MCP client, step B)
- **Images from MCP tools** are refused as text, as dsh refuses them
  without an attachment store. There is one now; admitting them waits on
  tool results that carry images. (MCP client, step B; Images)
- **Not covered by a real-process test:** reconnecting after a stdio
  server crashes, and the official reference servers
  (`server-everything`, `server-filesystem`) of dsh's e2e suite. The
  supervisor's cases run against scripted servers. (MCP client, step B)
- **The PTC mode SDK schemas** and `presentCall` for MCP tools aren't
  ported, with the rest of PTC and presentation. (MCP client, step B)

### Applications

- **Owner-aware session references.** Karaka's
  `KarakaSessionReferenceResolver` (`identity/src/session-reference.ts`)
  filters dsh's session-reference candidates and refuses a reference to
  another owner's chat (`Referenced chat is not owned by this caller`).
  It extends dsh's `session-reference` resolver, which isn't ported, so
  it waits on that. Neither Karaka's TypeScript profile nor Play This
  Life's file mounts either resolver; only dsh's web-app bundle mounts
  `session-reference` (`bundle/web-app/cordis.patch.yml:94-95`). (HTTP
  ingress, step 2; Session query, step B)
- **The CLI restores a stored chat to the operator's owner.** With
  `KARAKA_SESSIONS`, a chat already stored is restored to the owner the
  three variables name, as the ingress restores one once the application
  has verified access. There is no application to ask on the command
  line, so whoever runs it is trusted. (HTTP ingress, step 2)
- **Inbound server auth is unused.** `server-auth` rows are read, and
  their `chatCredential` references checked, but nothing calls
  `authenticate` until there is an ingress to authenticate. (MCP
  application, step B)
- **Plugin rows take literal values.** Play This Life's profile reads
  settings from the environment inside its rows (`!!js
  process.env.KARAKA_TOOL_ENDPOINT ?? '…'`). `KARAKA_PLUGINS` rows take
  literal values; only credentials are read from the environment, by
  reference. (MCP application, step B)
- **A delegated header needs the call.** If Play This Life's
  delegated-access tokens must carry the user in the `tools` header,
  the transport's `HeaderSource` will need the request's metadata. It
  takes none, as Karaka's `headers(signal)` takes none. (MCP
  application, step A)

### HTTP ingress

- **The browser's `ready` frame names the server's home directory.**
  `{"type":"ready",…,"host":{"home":"/home/…"}}` goes to every
  authenticated browser, as Karaka's `browser-routes.ts` sends
  `homedir()`. Ported as is; a browser likely needs no server path, so
  dropping or blanking it needs your call, and Play This Life's frontend
  should be checked for a reader first. (HTTP ingress, step 4)
- **Ed448 browser keys.** jose's `EdDSA` takes Ed25519 and Ed448 keys;
  ring verifies Ed25519 only, so an Ed448 key fails the start. (HTTP
  ingress, step 4)
- **A browser operation outlives its credential.** Karaka aborts a
  browser request and destroys its response when the credential
  expires. Here a browser SSE stream, the `events` channel and a follow,
  ends at expiry, and the socket closes with 4401; a JSON operation,
  which is short, runs to its end. (HTTP ingress, step 4)
- **The browser snapshot's header key order.** A browser follow's
  snapshot carries dsh's in-memory `SessionHeader`, written here in the
  stored header's key order (`version`, `id`, `createdAt`, …), which dsh's
  in-memory object is assumed to share. (HTTP ingress, step 4)
- **Old images aren't offloaded.** `ImageLimits` caps a chat at 20 images
  and 15 MiB, where dsh takes old images out as the chat grows
  (`compaction-image-offload`), so a chat at the cap takes no more photos
  until a compaction condenses the messages holding them. Karaka reads an
  `image/offload` mark but never writes one. (Images)
- **A photo damaged inside is still accepted.** Karaka checks that a file is
  whole, but decodes no pixels. A provider may refuse such a photo, and with
  it every later request of the chat. (Images)
- **A photo is only on this machine until it is copied.** A machine lost
  before then takes it along, and the chat goes on with a note in its place.
  Shutting down doesn't wait for copies; the next runtime on the same folder
  makes them. (Images)
- **Photos keep their hidden data,** the place they were taken among it. They
  are kept, copied and sent to the model provider as they came. Removing it
  means rewriting each file, or asking applications to. (Images)
- **Nothing shows a photo to a browser.** The history has the reference, and
  no route serves the bytes. An application shows them from the lasting store,
  so without one its users don't see their photos again. (Images)
- **A deleted chat keeps its photos.** Karaka deletes no chats, so whoever
  does has to delete the chat's folder here and in the lasting store. A photo
  saved for a message that then failed to queue stays too. (Images)
- **A new lasting store starts without the old photos.** The `.saved` markers
  don't say which store has a photo, so after pointing Karaka at another one
  they have to be deleted, and photos already cleared copied across. (Images)
- **Model selection doesn't check efforts per model.** `selectModel`'s
  `resolveCallConfig` checks the route, the exact model, and that the
  effort is one Karaka sends. dsh also rejects an effort that model
  lacks, and fills in its default effort; Karaka's routes state no
  reasoning levels. (HTTP ingress, step 3; Compaction, step C)
- **A chat's last-used model is matched by provider name.** Karaka's
  loop writes the provider's name in `request/header`, where dsh writes
  the route, so a chat's restored `lastUsed` selection is used only when
  its provider is also a registered route; otherwise the default is.
  (HTTP ingress, step 3)
- **A request's operation outlives its client.** Karaka aborts an
  admitted operation when its HTTP peer leaves. Here a stream ends when
  its peer leaves, but other operations, which are short (a lock, a
  flush), run to their end. (HTTP ingress, step 3)
- **The application state is folded each time it's read.** Karaka keeps
  `karakaApplication` as a session projection with checkpoints; here a
  prompt and an activation fold the chat's events. A long chat would
  want the projection. (HTTP ingress, step 3)
- **The default model is fixed at start.** dsh's `agent-default-model`
  is settings-backed: it changes while the runtime runs, and
  `saveSelection` writes it back through the config editor. Both wait on
  dsh's settings service. (HTTP ingress, step 3)
- **Transport disposal.** Karaka rejects pending questions with `Karaka
  HTTP transport was disposed` (`Browser transport disposed` for the
  browser's), and closes their streams and sockets, when the plugin
  unloads. The kernel unloads nothing; `serve` closes every connection
  on shutdown, and an interaction still pending is cut with its process.
  (HTTP ingress, steps 3 and 4)
- **The webserver's TLS listener.** dsh's `tls` (`certFile`, `keyFile`),
  read once before binding, and `protocol` `https:`, aren't ported.
  Karaka's own profile sets no `tls`, and a deployment terminates TLS in
  front of it. `tokio-rustls` is in the tree already if it's wanted.
  (HTTP ingress, step 1)
- **The webserver's gzip.** dsh's `compression: gzip`, its level and
  threshold, and its eligibility rules (no SSE, ranges, `no-transform`)
  aren't ported. dsh's default is none, and Karaka's profile keeps it.
  (HTTP ingress, step 1)
- **Index injections and taps.** dsh's `tapIndex`, `applyIndexTaps`,
  `collectIndexInjections`, `renderIndex` and the
  `webserver/index-inject` event serve the web shell's SPA, which Karaka
  has none of. The fallback seat is ported. (HTTP ingress, step 1)
- **Node's other timeouts.** The 60-second header timeout is
  `node:http`'s `headersTimeout`. Its 5-second idle keep-alive timeout
  and 300-second `requestTimeout` for a whole request aren't set: hyper
  has no setting of either kind. (HTTP ingress, step 1)

### Platform

- **Windows.** `karaka-fs-local` and the JSONL session backend build on
  Unix only. (Filesystem; Durable sessions, part A)

## Waiting on a plugin not yet ported

- **Storage's backend and data form.** Karaka's TypeScript profile mounts
  the `storage` hub alone, which does nothing without a backend; dsh's
  base bundle also mounts `storage-json`, `storage-domain` and
  `session-projection-cache` (`bundle/base/cordis.patch.yml:175-200`).
  Their consumers, schedule, workspace and the projection cache, aren't
  ported; the hub, a backend and the form come with the first of them.
  (Session query, step A)
- **Full-text session search.** `session-query-sqlite` starts only with
  `openAt: never`, as dsh's base bundle and Karaka's profile mount it;
  `startup` and `first-search`, and with them `searchSessions`,
  `searchEvents`, their cursors and the index, wait on a deployment that
  wants content search. It would add one dependency, `rusqlite` with
  `bundled`. (Session query, step A)
- **The session query's cache and cancellation.** The cache of cold
  preparations (`preparedSessionCacheSize`) and abort signals aren't
  ported: each read reads the stored log again, and a read can't be
  cancelled. (Session query, steps A and B)
- **Titles are read, never written.** The session query folds
  `session/title` events, but dsh's `session-title` service, which
  writes them (the fallback title, providers, renames), isn't ported, so
  only a log written by dsh has one. (Session query, step B)
- **The tool policy's `ptc` mode.** Karaka's `tool-policy` presents
  tools natively only; its `ptc` mode waits on dsh's
  `agent-tool-presentation`. (Presets, step 3)
- **Sandbox policy.** File-write sandboxing, and the policy line in the
  runtime context. (Filesystem; Working directory)
- **The filesystem observation policy:** the `fs/write-intent`,
  `fs/edit-intent` and `fs/observed` events. Until then nothing calls
  the skill provider's `observe_host_mutation`, which dsh calls on
  `fs/observed` after a model's write or edit. (Filesystem; Skills, step B)
- **`/compact` and manual compaction.** `/compact` (`command-compact`) waits on a commands layer and an agent's
  `runMaintenance`, and so does the engine's `compactNow`, which the seam
  leaves out, and with it compaction-basic's manual transaction: a
  bracket of its own outside any turn, a selected-span stability check,
  and the durability flush. The pruner prunes the stored message, where
  dsh's prunes the derived one so that an offloaded mark survives; that
  matters once a tool result can hold an image. (Compaction, steps A, B,
  D1 and E)
- **Compaction is mounted for the process, not per preset.** dsh's web-app
  bundle turns the host's `compaction-basic` and `tool-result-pruner`
  rows off and mounts both per preset (`bundle/web-app/presets/*.patch.yml`,
  the `compaction` group). Karaka mounts them for every command,
  configured by their `KARAKA_PLUGINS` rows; a preset can't carry or
  configure its own yet. (Compaction, steps D2 and E)
- **Karaka's TypeScript profile mounts no compaction.** Its
  `agent/cordis.patch.yml` (aug-finalizations, the base Play This Life
  runs on) has no `compaction-basic` or `tool-result-pruner` row, while
  the Rust binary mounts both by default, as dsh's base bundle does. An
  application that wants the TypeScript profile's behaviour turns them
  off with `disabled: true` rows in `KARAKA_PLUGINS`:
  `- { id: compaction-basic, disabled: true }` and
  `- { id: tool-result-pruner, disabled: true }`. (Compaction, steps D2
  and E)
- **Karaka's TypeScript profile turns the session-log upload off.** It
  mounts `session-log-deepseek` with `enabled: false`. The Rust binary
  follows dsh, whose plugin defaults `enabled` to true
  (`session-log-deepseek/src/index.ts:52`) and whose base bundle mounts it
  without config, so every DeepSeek request carries the session's
  canonical log (`dsh_session_log`). An application that wants the
  TypeScript profile's behaviour writes
  `- { id: session-log-deepseek, config: { enabled: false } }`.
  (DeepSeek request extensions)
- **Compaction prices where the agent routes, not the latest header.**
  dsh takes the compaction target, the one its policy and window are
  looked up for, from the latest `request/header`, which names the route.
  Karaka's header names the provider, so compaction asks the agent
  (`Agent::request_target`). The two differ only when the selection
  changed since the last request. The summary call now carries dsh's
  `sessionId` and `purpose: compaction`, but not its `toolHistory`, which
  Karaka's `Request` has no field for. The overflow cap is looked up for
  the same target. (Compaction, steps D1 and D2; DeepSeek request
  extensions)
- **DeepSeek's request extensions are synchronous.** dsh prepares each
  field asynchronously, with the request's cancel signal, and stops
  waiting for a provider that ignores it; Karaka's DeepSeek profile
  prepares them as it writes the body, which every provider so far can.
  The session-log watermarks are folded afresh for each request, where
  dsh caches its scan per session. dsh's `x-deepseek-harness-*` headers,
  the session id's among them, stay unsent, as before: they name dsh.
  (DeepSeek request extensions)
- **Model info is three facts.** A route states a model's context window,
  its default output limit and whether it reads images. dsh's model info
  also names the model and carries its reasoning levels and default effort,
  and its `systemPromptUpdate` and `toolUpdate` modes. So the header
  never records a default effort (DeepSeek's profile sends `high`
  unrecorded, where dsh marks `adapterDefaults.reasoningEffort`), and
  `request/context` says `in-history` for every model, where dsh says it
  only for a model that declares it. (Compaction, step C)
- **Three of pi-ai's catalogs.** Only the `anthropic`, `openai` and
  `deepseek` routes' chat models from pi-ai 1.1.0 are copied, with their
  windows and whether they read images. A route named after another pi-ai
  provider has to list its models, and a listed model reads only `id`,
  `context_window`, `max_tokens` and `input`: not pi-ai's `name`, `api`,
  `baseURL`, reasoning, `compat` or `modelOverrides`, nor a route's
  `defaultInput`. DeepSeek's catalog entries likewise read none of dsh's
  names, image limits or update modes. (Compaction, step C; Images)
- **The env setup can't list models.** `KARAKA_PROVIDER=openai` serves
  `KARAKA_MODEL` alone, sized by pi-ai's catalog or its 262,144 guess, and
  no variable sets a window; an `anthropic` setup whose model is outside
  pi-ai 1.1.0's catalog is refused (`UNKNOWN_MODEL`). The provider
  configs' `models` and `default_context_window` wait on the YAML
  config. (Compaction, step C)
- **The token meter prices with the heuristic alone.** dsh prices a
  route's images at its declared visual tokens and files as their handle
  text, through `llm.imageRequestPricing` and `fileRequestText`. Karaka
  prices an image by its reference's JSON, a few dozen tokens, where a
  model may count over a thousand. Until a provider's own usage anchors the
  count, a chat full of photos is measured too small, and compacts late.
  `deriveTurnTokenUsage`, the browser's per-turn fold, isn't ported
  either. (Compaction, step A)
- **Projections aren't served to clients.** The browser follow's snapshot
  sends `projections` with no values, so the meter's `tokenUsage`,
  `contextPressure` and `contextBreakdown`, and every other unit, are
  folded but never shown. (Compaction, step A; HTTP ingress, step 4)
- **System-prompt sections** from other plugins: plan mode, per-tool
  guidance, MCP servers and the rest. (System prompt)

## Still to port, toward Play This Life

`running-play-this-life.md` checks Play This Life's files off row by
row; the items here are the ones with a plan.

From Play This Life's plugin list:

- **`credentials-local`, step C, when something writes credentials:**
  `set`, `unset` and the records' `modifyRecord` and `deleteRecord`,
  which patch the YAML keeping comments, under a cross-process lock, with
  an atomic `0600` write; and the watcher that reloads external edits.
  dsh's writer is its Models page and settings controller, neither
  ported. Until then `describe` says `writable: false`, where dsh's
  provider says true. (Credentials, steps A and B)
- **Model keys are resolved once, at start.** dsh's adapters resolve
  their `apiKeyEnv` through the credentials on each request, so a key
  stored or rotated while the process runs takes effect on the next
  call. The binary reads the three keys through the store when it
  starts; without writes or the watcher (step C) nothing they read can
  change during a run, so this waits with step C. (Credentials, step B)
- **The `credentials-local` row can't be named.** The binary always
  mounts it with dsh's defaults, as Karaka's profile does; a
  `KARAKA_PLUGINS` row with `path`, `dshHome`, `watch` or `debounceMs`
  is refused as an unknown plugin. (Credentials, step B)
- **dsh's pre-release flat layout isn't upgraded.** dsh rewrites a store
  that is a flat mapping of references into the version-1 layout once,
  in place; Karaka refuses it with dsh's message for a layout it doesn't
  recognize. Nothing Karaka writes is flat. (Credentials, step B)
- **Karaka's TypeScript CLI moves the harness home.** It runs dsh with
  `DSH_HOME` set to `KARAKA_HOME`, else `DSH_HOME`, else `./.karaka`
  (`packages/karaka/agent/src/bin.ts:23-28`). With `--patch`, where the
  binary runs as that profile, it does the same; without, it reads
  `DSH_HOME` as dsh does, `~/.dsh` by default. (Credentials, step A;
  Patch files, step B)
- **Play This Life's variables the binary names differently, or reads
  together.** Its file reads `KARAKA_REASONING_EFFORT`,
  `KARAKA_MAX_OUTPUT_TOKENS` (393216 for DeepSeek, 128000 for Anthropic)
  and the profile's `KARAKA_SYSTEM_PROMPT`; the binary reads
  `KARAKA_EFFORT`, one `KARAKA_MAX_TOKENS` and `KARAKA_SYSTEM`.
  (Credentials, step A: the gap list)
- **The default model's model isn't checked at start.** The
  `agent-default-model` row's route must be one the rows register; its
  model is checked by the route when the first request names it, as
  dsh's route refuses a model it doesn't serve. (Model providers, step 3)
- **pi-ai routes Karaka can't serve.** pi-ai's `openai-responses` and its
  other APIs (Bedrock, Vertex, Azure, the Codex and Copilot
  subscriptions) have no Karaka adapter, so a profile using one is
  refused; so are `compat`, `modelOverrides`, `headers`,
  `thinkingBudgets`, the transport and image limits and `retryPolicy`,
  and the `off` and `minimal` reasoning levels, until a deployment needs
  them. Karaka knows pi-ai's catalog API and endpoint only for
  `anthropic`, `deepseek` and `openai`; any other route names its `api`
  and `baseURL`. (Model providers, step 2)
- **The DeepSeek row's retry policy.** dsh's `retryPolicy` is camelCase
  (`maxRetries`); Karaka's `RetryPolicyConfig` reads snake_case, so the
  row refuses `retryPolicy` for now, with the image and file limits its
  adapter can't honour. (Model providers, step 1)
- **Patch files: includes and groups outside presets, and `initial`.**
  `cordis:include` is read inside an agent preset's plugins; one at the
  patch file's root, and `cordis:group` rows, which nothing Karaka reads
  uses, aren't. An include's `initial`, which dsh writes when the file is
  missing, is refused. (Patch files, step B)
- **Play This Life's `!!js` values and path-named rows: decided.** The
  binary keeps refusing both (no evaluator, no alias table, no `.mjs`);
  Play This Life will rewrite its files later, each row as listed in
  `running-play-this-life.md`, "The rewrite Play This Life will make".
  Still open within it: main-agent's persona `guides` (inline the text,
  or port a `guides` option), and `delegated-access`, which waits on the
  service tokens. (Patch files, step A)
- **Patch files read YAML's core schema.** dsh parses them with js-yaml's
  JSON schema, where `yes`, `0x10` or `1_000` are strings; `yaml-rust2`
  reads them as YAML 1.2's core schema does. (Patch files, step A)
- **Play This Life's own global rows** that `KARAKA_PLUGINS` can't name
  yet, such as `delegated-access`; it knows `mcp-client`,
  `application-catalog`, `server-auth`, `mcp-application`,
  `application-http`, `browser-auth`, `application-run-policy`,
  `assessment-events`, `attachment-local`, `attachment-s3`, `session-postgres`,
  `compaction-basic`,
  `tool-result-pruner`, `deepseek-llm-api-extensions`,
  `session-log-deepseek`, `session-query-sqlite` and `tool-todo`. Play This
  Life's own file can't be read as it is: it names its plugins by path
  and computes values with `!!js` tags.

Karaka's own: `session-checkpoint-policy`, `timeout-policy`.

## In dsh's bundles, not in Karaka's profile

Neither Karaka's TypeScript profile nor Play This Life's
`karaka.cordis.yml` or `agents/` mounts these, so they wait on a
deployment that wants them:

- **`session-reference`**, and Karaka's owner-aware resolver over it
  (see "Owner-aware session references"); only dsh's web-app bundle
  mounts it. (Session query, step B)
- **`mcp-resources`.** (MCP client)
- **`agent-tool-presentation`**, which the tool policy's `ptc` mode
  needs (see "The tool policy's `ptc` mode"). (Presets, step 3)

## Decided, not to do

- **Preset revisions.** dsh's presets are rows a running process can add,
  replace and remove, each change a new revision that live agents keep
  until they let go. Karaka's presets are compiled in and set up once, so
  there is one revision each, for the runtime's life: no generations,
  retiring, leases (`acquireScope`) or rebinding of a live tree, and no
  `readDocument`, `compositionInventory`, `inspectCompositions` or
  `serviceFor`, which read a Cordis tree. (Presets, step 2)
- **No migration of older session formats.** Karaka reads and writes v4
  only, and refuses anything older. (Durable sessions, part C)
- **Cases Rust rules out**, such as non-integer versions and Promise
  views. They are listed in each section and need no work.
