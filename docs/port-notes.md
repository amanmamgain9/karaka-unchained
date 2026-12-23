# Port notes

Things to remember while moving Karaka and Play This Life off dsh. Each entry
says where it came from and whether it has been checked here.

Everything still undone is collected in `open-ends.md`, which names the
section here that explains each item.

## Service tokens between the app and Karaka

*Source: a review in another session, 2026-11-17. Not re-checked here.*

### What exists today

`founder-game-todo/server/agents/access/service-auth.ts` defines the tokens the
app (on Vercel) and the Karaka runtime (on Lightsail) use to prove who is
calling. Each request carries a short-lived ES256 token. It is the only place
the `karaka-service+jwt` token type is written; there is no Rust copy anywhere.

Three Play This Life plugins use it, not two:

| Caller | Signs | Verifies |
| --- | --- | --- |
| App: `karakaServiceToken()` | app → `service-api` | — |
| `delegated-access` | karaka → `tools`, `approvals`, `admission` (`tools` and `approvals` can carry a user's delegation) | the app's `service-api` token |
| `assessment-events` | — | the app's `service-api` token |
| `usage-outbox` (in `application-run-policy`) | karaka → `usage` | — |
| App routes: tool-access, admission, approvals, usage | — | Karaka's tokens |

The plugins reach it with a relative import,
`../../../server/agents/access/service-auth.ts`, added in `23c99b875`
(2026-09-30, "scope Karaka access with signed service and user grants").

### The contract both sides must agree on exactly

- **Issuer:** `play-this-life:app` or `play-this-life:karaka`.
- **Audience:** `play-this-life:karaka:service-api`, or
  `play-this-life:app:<purpose>` for Karaka's tokens.
- **Header:** `typ` and `kid`.
- **Lifetime:** 60 seconds, and every token has a `jti`.
- **Delegation:** only the `tools` and `approvals` purposes may carry a user's
  delegation.
- **Size:** tokens over 12,000 characters are rejected.

If any of these drift, auth fails closed at best. At worst a token is accepted
for the wrong purpose.

### Why it was built this way, and what's wrong with it

Karaka's stock `@karaka-ai/server-auth` only compares a fixed secret per
application. That can't express per-purpose scoping, a 60-second lifetime, or
a user's delegation inside a `tools` or `approvals` call. So the plugins
borrowed the app's code.

Keeping one implementation was right; it lives on the wrong side. The platform
depends on the application:

- The plugins import `jose` without declaring it. It resolves only because the
  app's `node_modules` sits higher up the tree.
- The plugins only run inside this repo, so they can't be reused, published or
  moved.

### Better design

The platform defines the token; the application only uses it, the way an app
uses Supabase or Stripe without them importing its code.

1. Add short-lived, purpose-scoped ES256 tokens with an optional delegation to
   Karaka's server auth, next to the fixed secrets.
2. Expose sign and verify in Karaka's SDK. `service-auth.ts` shrinks to
   choosing keys and purposes.
3. Plugins become thin: auth is configuration, and nothing imports from the
   app's `server/` folder.

A cheaper halfway step is moving the file into its own package that declares
`jose`. That makes the dependency honest but still points the wrong way.

### What this means for the Rust port

- Token auth belongs in the runtime itself, not in an application plugin.
  Purpose scoping, short lifetimes and delegation are needed by any app that
  delegates tool access, not just Play This Life.
- Write the token down as a spec first, then implement it on a standard JWT
  library.
- Agreement between the TypeScript and Rust sides only holds if tests enforce
  it. Use shared test tokens from the spec, and run both directions: TypeScript
  signs and Rust verifies, and the reverse. Include rejection cases for:
  - wrong audience or purpose
  - delegation on a purpose that can't carry one
  - expired token
  - `kid` mismatch
  - token over 12,000 characters
- This is the one place where two copies diverging is a security bug, not just
  a functional one.

### Not done

The review proposed changing `@karaka-ai/server-auth`, the SDK and
`delegated-access`. Under founder-game-todo's `AGENTS.md`, each of those needs
explicit approval first. Nothing has been changed.

## Audit against dsh, 2026-11-21

Three read-only audits compared the kernel, the binary, the model seam,
both providers and the session log with dsh and with what Play This Life
actually runs. The overall verdict was that nothing is wildly off, but
several gaps must close before Play This Life can run on the port.

### The reference was the wrong dsh version

The local `aug-finalizations/deepseek-harness` checkout is dsh
**0.1.2-alpha.2** (commit `0a53fb55be`, 2026-08-30), and its session
format is version 0. Play This Life runs the copy bundled in
`founder-game-todo/karaka/node_modules/@karaka-ai/agent/node_modules/@deepseek-ai/`,
which is dsh-session **0.2.1-rc.2**, with session format **v4**.
`session-postgres` stores v4 events verbatim as JSON. From now on, check
the bundled v4 code, or a fetched newer dsh, before porting anything that
touches stored data.

What changes in v4:

- **Surface events:** there are five (system, developer, user,
  assistant, tool result), not three.
- **System prompt:** it is logged as surface node 0.
- **Tool results:** they have role `tool`, with `toolCallId`, `isError`
  and `content` at the top level.
- **Assistant messages:** failed attempts are `assistant/attempt` events,
  and `assistant/message` embeds the stream.

### What Play This Life reads that Karaka doesn't keep yet

- **Original seqs.** `agentUsage` is unique on `(playerKey, chatId,
  eventSequence)`, and follow rejects gaps in seq. Migration needs a
  passthrough event that keeps every original seq, so other event types
  can't be dropped.
- **User message `source`** (`kind`, `rpcId`). The chat client shows
  only `kind: user`, prompt idempotency uses `rpcId`, and the tool guard
  allows write tools only when `batchId == rpcId`.
- **Turn, step and `tool/call` events.** The tool guard, run limits
  (`maxSteps`, the time budget), approvals, questions, usage records, and
  the client's `assistant:${turn}:${step}` bubble ids all depend on them.
- **Tool result `error { name, code, reason }`.** The client shows its
  upgrade prompt on `pro_required`.

### Model seam gaps

- **No thinking or effort settings on the Anthropic request.** Play
  This Life's `pi-ai` sends `thinking: { type: adaptive, display:
  summarized, block_binding: { prefix_mismatch_behavior: drop_block } }`
  and the configured effort (`medium`).
- **No prompt-cache markers.** `pi-ai` marks the system prompt, the last
  tool and the last user block `ephemeral`.
- **Empty blocks are not filtered** on the Anthropic request. Unsigned
  reasoning should become text, not be dropped.
- **Refusals and content filters count as a normal stop.** dsh treats
  `refusal`, `sensitive` and `content_filter` as errors, and turns a stop
  with no content into `EMPTY_RESPONSE`, which it retries.
- **No error kind for context-window overflow.** Compaction will need it.

### Kernel gaps

- **Hooks.** Every Play This Life plugin wraps an ordered hook with
  `ctx.on(event, (payload, next) => …)`: `tools/execute`,
  `approval/request`, `agent/pre-step`, and others. They can be built as
  typed hook-registry ports beside the kernel.
- **Per-agent composition.** The three agent presets each get their own
  tools, prompt and skills. main-agent's approval gate must fire only for
  main-agent.
- **Cleanup.** There is no `stop()`, and a failed start doesn't roll back
  the plugins that already started. session-postgres drains its buffer on
  dispose.
- **A model registry.** Play This Life loads two providers at once, but
  `dyn Model` takes only one.

### Fixed since the audit

- Fixed in `f4afc9e`:
  - **Effort, thinking and prompt caching.** Effort is a neutral
    `Request.effort`. Anthropic sends adaptive thinking with `display` and
    `block_binding` (behind the `thinking-binding-controls-2026-08-01`
    beta header) and cache markers where pi-ai puts them.
  - **Empty blocks.** They are filtered on the Anthropic request.
- **Several providers at once.** Fixed in `71f4977`: the `ModelRegistry`
  port holds one model per route, so two providers, or two
  OpenAI-compatible servers, can run side by side. Two plugins with the
  same route are caught by the kernel's duplicate-name check before
  either starts.
- **Real calls work.** Made 2026-11-21: Anthropic `claude-opus-5-5` with
  every new setting on; DeepSeek `deepseek-chat` and `deepseek-reasoner`
  through the OpenAI-compatible provider.

Still open from the audit:

- **Errors that look like success.** Refusals, content filters and
  empty responses still count as a normal stop.
- **Context-window overflow.** It has no error kind of its own.
- **Kernel gaps.** Hooks, per-agent composition and cleanup.
- **The session v4 work.** Everything listed above under session
  format v4.

## Session events at v4, 2026-11-21

`karaka-session` now follows dsh tag `dsh-v0.2.1-rc.2`, the release Play
This Life runs, with session format v4:

- **Events and their JSON.** The five surface events, turn and step
  boundaries, `tool/call`, and a passthrough for every other event type.
  The JSON is v4's envelope, and each original seq is kept.
- **Derivation.** It returns the system prompt beside the messages, and
  never makes up a tool result.
- **Repair.** It follows v4: on load, it computes closer events to append,
  scoped to the open last turn.

What doesn't round-trip exactly (value-equal, not byte-identical):

- **Key order.** Known fields come out in struct order.
- **Number text.** `1e21` is written `1e+21`.
- **`null`.** It is dropped from typed optional fields.
- **Lone UTF-16 surrogates** (`"\ud800"`). serde_json refuses them, so a
  stored log containing one would fail to load. This is a real risk:
  Play This Life's `json` column keeps them. It needs a fix before
  migrating stored chats.

Also still open:

- **Orphaned calls in closed steps.** Nothing patches them at request
  time, as pi-ai's "No result provided" does. That belongs in the loop
  or the providers.
- **Unknown event types.** They pass through even when not marked
  `ignorable`, where dsh refuses them.

## Second audit against dsh v4, 2026-11-21

Two fresh read-only audits compared the code with dsh tag
`dsh-v0.2.1-rc.2` and with pi-ai 1.1.0, the version Play This Life has
installed.

### Sessions: they follow v4 on real data

All 485 events in Play This Life's captured logs load and write back
value-equal. They also derive the same history v4 does. Repair matches
v4 on every prefix of every log. The remaining gaps, most important
first:

1. **System messages later in the history.** v4 folds only the
   *leading* system messages into the system prompt (`llm-pi-ai`
   `context.ts`, `splitSystemPrompt`, checked). A later system message
   stays where it is. Play This Life's route is `in-history`, so a
   changed prompt is appended as a new system node. Karaka joins every
   system node into one prompt, so the stale and new instructions both
   reach the model.
2. **Reasoning signatures don't record their model.** v4 and pi-ai
   replay a signature only to the provider, API and model that made it,
   and turn it into text otherwise. Karaka's `Block::Reasoning.replay`
   has no record of where it came from. It also writes `replayState`
   with no `response` half, which v4 would treat as foreign.
3. **Karaka accepts events v4 refuses.** One case: a `tool/result`
   whose `toolCallId` differs from `source.callId`. Repair and
   derivation then disagree about that call.
4. **Restore writes no `session/end-seed`**, so seqs after a resume end
   up one lower than v4's.
5. **Developer messages.** Their tool additions and removals are
   dropped, where v4 sends them.

### Providers: Anthropic close, DeepSeek wrong protocol

- **DeepSeek uses the wrong API format.** dsh v4's `llm-deepseek` speaks
  Anthropic's Messages format at `https://api.deepseek.com/anthropic`,
  checked in `config.ts:115` and `adapter.ts:144`. It sends signed
  thinking blocks, `output_config.effort` (low, high or max), `tool_result`
  blocks, and always a `max_tokens` (Play This Life: 393,216). Karaka's
  DeepSeek route uses Chat Completions. The real calls worked, but they
  don't match what dsh sends. The Messages-format crate could serve
  DeepSeek with a DeepSeek profile: `thinking: enabled|disabled`, no
  cache markers, unsigned thinking kept as thinking, and a `max_tokens`
  default.
- **Failures that look like success**, on both providers:
  - refusal, `sensitive`, `content_filter` and unknown stop reasons
    finish as a normal stop;
  - a reply with no content isn't `EMPTY_RESPONSE`;
  - there's no error kind for context-window overflow, which compaction
    needs before it can recover a full context;
  - tool calls cut off by `max_tokens` are kept.
- **Unsafe default.** Thinking display and `block_binding` are off
  unless configured. pi-ai always sends them for Haiku 5.5.
- **Effort wire.** pi-ai also sends per-message effort markers behind a
  beta header. The effective level is the same, but changing effort
  mid-session breaks Karaka's cache.
- **Tools.** pi-ai sends a trimmed tool schema and
  `eager_input_streaming`. It also adds synthetic results for orphaned
  tool calls.

### Fixed after the second audit

- Fixed in `4b619b2`:
  - **Failures that looked like success.** Refusals, content filters,
    empty replies, context overflow and unknown stop reasons are now
    errors.
  - **Cut-off tool calls.** Tool calls from a `max_tokens` finish never
    reach a consumer.
  - **New error kinds** follow dsh's codes and its retry policy.
- **DeepSeek's API format.** `karaka-anthropic` has a DeepSeek profile
  that reproduces dsh v4's `llm-deepseek`:
  - the `https://api.deepseek.com/anthropic` endpoint, with
    `anthropic-version` 2023-06-01;
  - `thinking: enabled|disabled`, and effort limited to low, high or max;
  - no cache markers, and `max_tokens` always sent;
  - tool history checked before sending;
  - strict decoding.

  A real call to `deepseek-flash` worked on 2026-11-21 without dsh's
  `x-deepseek-harness-*` headers.

  Still unverified: whether DeepSeek signs thinking blocks, and whether
  it accepts unsigned thinking back. That needs a multi-turn call, so
  it waits for the loop.

  DeepSeek signatures are stored as a small envelope that names the
  model, so they go back only to the model that made them. That isn't
  v4's on-disk `replayState` shape yet, and the gap stays open with the
  signature-origin work.

### Fixed: in-history system messages and signature origin

- **System messages later in the history.** They now stay in place, as
  in dsh v4's `splitSystemPrompt`. Only the leading run becomes the
  request's system prompt. `Role` gains `System` and `Developer`.
  - Anthropic sends them in place on models that accept mid-conversation
    system messages, and folds them into `system` on the others.
  - The DeepSeek profile follows `llm-deepseek`.
  - OpenAI-compatible servers send them in place only with
    `system_messages_in_history`.
  - Developer tool additions and removals are still left out.
    `Request.tools` already carries the current tool set.
- **Reasoning signatures.** They carry a typed `Origin` (api, provider,
  model). A signature goes back only to the origin that made it, and is
  otherwise degraded as pi-ai and `llm-deepseek` do. Sessions write a
  complete v4 `replayState`, including the `response` half, and read it
  back with v4's own checks. The DeepSeek envelope string is gone.
- **Still open:**
  - ~~The loop must pass the real provider name (`anthropic`, `deepseek`)
    as `source.provider`.~~ Done in the agent loop, step one, through
    `Model::provider`.
  - pi-ai's per-message effort markers aren't ported.
  - Assistant messages that stopped with an error aren't dropped from the
    history.

## Agent loop, step one

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-21.*

Four pieces, one crate each where they are seams:

- **`Model::provider`** in `karaka-model`. Each answer's `source.provider`
  is the provider's own name (`anthropic`, `deepseek`), the one its
  signatures' `Origin` names, not the route. `karaka-openai` writes no
  `Origin` and answers `openai`.
- **`karaka-tools`** (dsh `packages/core/tools`): the `Tool` trait, the
  `ToolRegistry` port and `ToolsPlugin`.
- **`karaka-agent`** (dsh `packages/core/agent`): the `Agent` trait and the
  `Agents` port, which opens one agent per session.
- **`karaka-agent-loop`** (dsh `packages/core/agent-loop`): a port of
  `ReactLoopAgent`, and `AgentLoopPlugin`, which provides `Agents`.

`karaka chat` drives it from stdin, with one tool, `current_time`.

### Left out of step one

Each lives in dsh at the path given, under `packages/`.

- **Parallel tool calls and exclusive barriers.** `runGroup`,
  `core/agent-loop/src/tool-calls.ts`. Calls run one after another.
- **Steering, `inject` and the next-step inbox.** `send`, `steer` and
  `inject` in `core/agent-loop/src/agent.ts:154-173`, and
  `core/agent-loop/src/inbox.ts`. Also the `agent/turn-stopping` and
  `agent/pre-step` hooks that feed it (`core/agent/src/runtime-types.ts`).
  (Ported since, without the hooks: see "Agent inbox".)
- **Tool policies and approvals.** `tools/pre-execute` and
  `tools/post-execute` in `core/tools/src/index.ts`, and
  `interaction/user-approval`.
- **Runtime context.** `RuntimeContextProjection`,
  `core/agent-loop/src/runtime-context.ts:113-164`.
- **The system-prompt plugin.** `core/system-prompt`. The prompt is plain
  loop config, `LoopConfig::system`.
- **`concludesTurn`.** `ToolRunContext.concludeTurn` in
  `core/tools/src/index.ts`, read in `core/agent-loop/src/tool-calls.ts:158`.
- **Developer messages with `tool-addition` and `tool-removal` blocks.**
  `buildRequest`, `core/agent-loop/src/agent.ts:652-666`. dsh writes one
  after a `request/header` whose tools differ from the one before, such as
  after a restart with other tools, or a tool registered between turns.
  Karaka's model seam has no block for them, so only the header records the
  change (see step two).
- **Compaction.** `compaction/compaction` and its siblings.

### A failed turn stops the driver

As in dsh, a turn that ends with an error stops the driver and leaves any
queued messages where they are (`kick`, `core/agent-loop/src/agent.ts:252-265`).
The next followup starts a driver that runs them first, oldest first. So
`when_idle` means no driver is running, as dsh's `whenIdle` does, not that
the queue is empty.

### Where step one differs from dsh

- **The inbox was in memory** at this step. It is durable since, as dsh's
  is: see "Agent inbox".
- **Cancelling drops the running work.** dsh aborts an `AbortSignal` and
  waits for the tool to settle, then logs `Error: tool call aborted`
  (`ABORTED`), and for calls it never started, a `tool/call` plus `Error:
  tool call aborted before dispatch` (`ABORTED_BEFORE_DISPATCH`)
  (`core/agent-loop/src/tool-calls.ts:238-260`). Karaka drops the tool's
  future, and `ToolCallRecovery` answers every call left without a result:
  "outcome unknown" (`TOOL_OUTCOME_UNKNOWN`) for the one that started,
  "not started" (`TOOL_NOT_STARTED`) for the rest, with no `tool/call` for
  those. The wording is v4's for an interrupted turn.
- **Message ids name their seq**, such as `assistant-7`. dsh uses random
  ids. Karaka has no id generator yet, and only the agent writes to its
  session, so the next seq is known.
- **The system prompt.** dsh appends a changed prompt in place on routes
  that declare `in-history`, and replaces node 0 on the rest
  (`SystemPromptProjection.project`,
  `core/agent-loop/src/runtime-context.ts:88-103`). Karaka's models
  declare nothing, so it always takes the `in-history` path, which dsh's
  DeepSeek and pi-ai adapters both declare, and lets each provider decide
  how to send it. Clearing the prompt uses dsh's replacement path, as dsh
  does.
- **Interrupted reasoning has no signature.** dsh's replay state comes
  only with the stream's last chunk, so an interrupted message never has
  one. Karaka gets each signature with its block, and drops it the same.
- **`Paused` ends the turn as `max-tokens`.** pi-ai calls a paused turn a
  stop. `karaka-model` asks callers to treat it as unfinished until
  server-side tools can resume.
- **Error codes.** A `ModelError`'s kind becomes dsh's code (`AUTH`,
  `RATE_LIMIT`, `SERVER`, `TRANSPORT`, ...). A refusal becomes
  `REFUSED`; dsh would file it as `PI_AI_ERROR`. A route with no model is
  `NO_ADAPTER`, in Karaka's words. No status or request id is kept:
  `ModelError` doesn't carry them.
- **Tool results carry no `error` code.** dsh writes `{ name, code }` for an
  unknown tool (`ToolNotFoundError`, `UNKNOWN_TOOL`) and for bad arguments
  (`ToolArgsError`, `INVALID_ARGS`). Karaka writes the same text for the
  model, but `ToolOutput` holds only text and the error flag.
- **Arguments are checked only for being a JSON object.** dsh's typed tools
  check them against their schema. Karaka's registry rejects anything that
  isn't an object, with the text dsh's schema check gives for that case.
- **One loop config for every session.** dsh gives each agent its own
  options and lets the `agent/request` hook change the request per step.

## Agent loop, step two: what the loop logs around each model call

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-21.*

`karaka-session` now models `request/header`, `request/context` and
`assistant/attempt` as typed events, where they were passthrough (`request.rs`):

- Their JSON is v4's both ways, and unknown fields stay in `extra`.
- A header's tools are kept as raw JSON, so each keeps its key order: dsh
  compares tools by their JSON text.
- `canonical_header`, `header_equals` and `call_config_equals` follow
  `request-header.ts` and `call-config.ts`.
- `Session::request_header` and `Session::request_context` give the latest
  of each, as v4's session folds them.
- A header is checked as v4 checks it on append and on load: no `system`, no
  empty `tools` or `adapterDefaults`, adapter-default markers only for fields
  the config has, and only v4's four reasons.
- `Session::surface_generation` counts replacements, as v4's surface counts
  `contentGeneration`.
- The fixture's header and attempt write back byte for byte. The rest of the
  fixture still round-trips as equal values, not bytes: the other typed
  events write their keys in struct order, as before.

The loop logs them where dsh's `buildRequest` and `step` do: after the
system and user messages, before the stream.

- **`request/header`.** The loop's first request logs `initial`, or `resume`
  over a log that already has a header. Later requests log `change` when the
  header differs from the one in force. When nothing changed but part of the
  history was replaced since the last request, they log `series`. A `resume`
  or `change` that starts a new series carries `startsSeries`. In Karaka
  today only clearing the system prompt replaces history, and only a tool
  registered between turns can cause a `change`, since the config is fixed.
- **`request/context`.** Logged when the provider, model, context window or
  system prompt update mode differs from the last one.
- **`assistant/attempt`.** `{ turn, step, stream: [] }` for a model call that
  failed, and for one cancelled before anything worth keeping arrived. A
  cancel after content still logs the interrupted message instead.
- **Effort on resume.** With no effort configured, the loop takes the header
  in force's `reasoningEffort`, if that header is for the same provider and
  model and doesn't mark effort as a provider default (`prepareRequest`,
  `agent.ts:569-582`).

### Where step two differs from dsh

- **The provider is the provider's name, not the route**, in the header's
  config and in the context, as in `source.provider`. dsh writes the route
  in all three. So a provider routed under a new name over an old log
  resumes with the same header.
- **No `adapterDefaults`.** Karaka's providers fill in their defaults, such
  as DeepSeek's `max_tokens` or Anthropic's effort, inside the request, and
  the loop never learns the values. A header names only what the loop
  asked for. So an effort the provider chose is never restored, and nothing
  marks a field as a provider default.
- **No context window.** Karaka's models advertise none.
- **`systemPromptUpdate` is always `in-history`**, matching how the loop
  updates a changed prompt (step one's system prompt deviation): it appends
  a changed prompt where it changed.
- **A route with no model logs no header or context.** dsh still logs both,
  naming the route, and then fails with `NO_ADAPTER`. Karaka can't name the
  provider without the model. Both log no attempt: the call never started.
- **An effort Karaka has no level for doesn't carry on.** dsh's effort is
  the adapter's own string, such as DeepSeek's `off`. Karaka maps only
  `low`, `medium`, `high`, `xhigh` and `max`, so another string is dropped
  on resume, and the resumed header leaves it out.
- **No `developer/message` for tool changes**, as above: only the `change`
  header records them.
- **Attempt streams were empty** until step five, part B, which embeds the
  exact stream, as dsh does.
- **The `agent/request` hook and `startsRequestSeries` aren't ported**, so a
  plugin can't change the config per step or start a series itself.

## Agent loop, step three: retries

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-21.*

### What is done

- **The policy belongs to the provider** (`karaka-model`, `retry.rs`; dsh
  `llm/src/retry-policy.ts`).
  - `RetryPolicy` is either normal (a retry limit, retryable codes and a
    backoff) or always (a backoff only). It has dsh's defaults: 5 retries,
    500 ms initial delay, 10 s longest wait, 0.1 jitter, and
    `DEFAULT_RETRYABLE_CODES`.
  - `RetryPolicyConfig::resolve` checks a config as `resolveRetryPolicy`
    does.
  - `Model::retry_policy` returns the policy, with dsh's default unless a
    provider overrides it. `AnthropicConfig` and `OpenAiConfig` take an
    optional `retry_policy`, and their models return it.
  - `ErrorKind::code` moved from the loop into `karaka-model`, so the
    policy's codes and the codes the loop writes come from one table. A test
    checks that the default policy retries exactly the kinds that
    `is_retryable` says.
- **The request-error hook** (`karaka-agent`, `request_error.rs`; dsh's
  `agent/request-error` waterfall).
  - It is the first hook, and is built as a registry port, not a kernel
    change. Plugins register a `RequestErrorHandler` in
    `RequestErrorHooks`. Each handler gets the failed request and a `Next`
    for the rest of the chain, and returns `Retry` or nothing. Handlers run
    in the order they were registered.
  - The payload holds the session, turn, step, provider, the `Failure` (with
    `providerRetryAfterMs`), the policy and the turn's `Cancellation`.
  - The loop's plugin provides the port, so a plugin that registers into it
    starts after the loop.
  - It lives in `karaka-agent` because it is the agent's extension point,
    as dsh declares it beside `Agent`. The turn's cancel switch moved there
    too, as `CancelSwitch` and `Cancellation`, so a handler can wait on it.
  - A general hook mechanism in the kernel could replace this port later.
- **The loop runs it.** It runs after a failed attempt's `assistant/attempt`.
  On retry it goes round again, as dsh's `continue` does: the system prompt,
  model lookup, header and context run again, and the queued message is
  logged only once. A cancel during the chain, or after it, wins and the
  turn ends aborted. A handler that fails, or panics, means no retry: the
  turn ends with that error, as when a dsh listener rejects.
- **`karaka-retry`** (dsh `llm/llm-retry`). `RetryPlugin` registers
  `RetryHandler`:
  - Normal mode retries the listed codes, up to the limit, then calls
    `next`. Always mode calls `next` first, then retries anyway.
  - A provider's `Retry-After` is used when it is positive and no more than
    the longest wait. Past it, normal mode calls `next` and always mode backs
    off. Otherwise the wait is dsh's jittered exponential backoff
    (`localDelay`).
  - `llm/retry` is logged before the wait and `llm/retry-started` after it,
    with dsh's data and key order, `policyKey` included, as passthrough
    events. A cancel during the wait means no `llm/retry-started`.
  - The count is read from the log, as dsh's `llmRetry` projection reads
    it: the latest `llm/retry` for the provider and policy key since the
    last `step/start` or `turn/end`.
  - The jitter's random source can be injected (`RetryPlugin::with_random`,
    dsh's `RetryInternals.random`). Waits use Tokio's timers, so the tests
    run on paused time.
- **The binary.** `karaka chat` runs `RetryPlugin`, and `KARAKA_MAX_RETRIES`
  sets the provider's retry limit, with 0 turning retries off.

### Where step three differs from dsh

- **The provider in the payload and in `llm/retry` is the provider's name**,
  as in the header (step two), where dsh gives the route. The count is
  keyed by it.
- **Retry ids name a seq**, `retry-{seq}` after the chain's first
  `llm/retry`, in the style of the loop's message ids. dsh uses a random
  UUID. Both are unique in the session.
- **The default random source** hashes the time with `std`'s randomly
  keyed hasher, so no new crate is needed. Jitter needs no strong
  randomness.
- **A failure further down the chain is dropped silently in always mode.**
  dsh logs a warning first; Karaka has no logger yet.
- **A handler that panics** ends the turn with `UNKNOWN`, "a request-error
  handler panicked". dsh has no panics; a thrown error ends the turn with
  its text under `UNKNOWN`, as here.
- **The policy is always there.** dsh's payload has none when no adapter
  served the request. In Karaka a route with no model never reaches the
  hook (step two).
- **No plugin disposal.** dsh aborts and drains running waits when the
  plugin unloads. Karaka's kernel can't stop plugins yet.
- **The retry config is snake_case** (`max_retries`, `retryable_codes`,
  `backoff.initial_delay_ms`, ...), like the rest of a Karaka provider
  config. dsh's is camelCase. The logged events keep dsh's names.
- **`TIMEOUT` is in the default codes but never written.** Karaka files a
  timeout under `TRANSPORT`, which is in them too.
- **Counting across a restart.** The count is never held in memory, so
  whatever reads the log mid-step carries on counting. But opening a
  session closes a turn that a crash left open, as dsh's resume does, and
  that `turn/end` resets the count, so a restarted agent starts its next
  turn from zero, as dsh's does.
- **`karaka ask` didn't retry** at first, since it ran outside the loop.
  Step four moved it into the loop, so it retries now.
- **The retry tests use the real loop**, so `karaka-retry` has
  `karaka-agent-loop` as a dev-dependency. Its library depends only on
  seams.

## Agent loop, step four: live stream frames

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-22.*

### What is done

- **The frame type** (`karaka-agent`, `stream.rs`; dsh `AssistantStreamFrame`,
  `core/agent/src/runtime-types.ts:128-167`): `Start`, `Chunk` and `End`, each
  with an attempt id `{session}:{n}`, where `n` counts the agent's attempts,
  and a revision that counts up across all of the agent's frames.
  `End.outcome` is `Committed { event_type, seq }` or `Abandoned`.
- **Subscribing** (dsh: the agent-scoped `agent/assistant-stream` emit,
  `runtime-types.ts:355`). `Agent::subscribe(listener)` returns a
  `FrameSubscription` that unsubscribes when dropped. A listener is a plain
  function, called in order on the turn's task, as dsh's emit is synchronous.
  `FrameListeners` keeps the list, so every loop subscribes and catches
  panics the same way. A listener that panics is caught and dropped, and the
  turn and the other listeners carry on.
- **The loop emits them** (`karaka-agent-loop`, `live.rs`; dsh
  `AssistantStreamAttempt`, `core/agent-loop/src/assistant-stream.ts`), in
  dsh's order (`agent.ts:440-560`):
  - `start` only once the stream is open; a call that never starts sends
    nothing;
  - a `chunk` for each event, before the loop acts on it;
  - `end` committed only after the `assistant/message` or
    `assistant/attempt` append has returned its seq;
  - `abandoned` when that append fails, or when an attempt that started is
    dropped without settling, as dsh's `if (!live.ended) live.abandon()` does.
  - A retried call is a new attempt, with a new id.

### Left out

- **The durable compact `stream` records** that dsh's `assistant/message`
  and `assistant/attempt` embed (`AssistantStreamAccumulator`). Done in step
  five.

### Where step four differs from dsh

- **A chunk is a `karaka_model::Event`.** Since step five, part A, that is
  dsh's `StreamChunk` vocabulary, so the frames carry dsh's chunks.
- **The failure chunk carries the model's own error.** dsh's failed stream
  ends with a `finish` chunk of kind `error`, carrying its `LlmFailure`.
  Karaka's chunk is `StreamChunk::Event(Event)` or `StreamChunk::Failed(ModelError)`,
  and a failed attempt's last chunk is the `ModelError` itself, refusal details
  included, which the logged `Failure` can't hold.
- **A stream that ends with neither its last event nor an error** fails as
  `Network`, "the stream ended before the model finished": the error
  Karaka's providers give for a body that breaks off. dsh's adapters call
  that `STREAM_CLOSED`, in their own words ("DeepSeek Messages stream ended
  before message_stop"), and don't retry it; Karaka retries it, as
  `karaka-model` already decided. For `karaka ask`, the only change in
  wording is for a model that breaks the stream contract this way: it used
  to print the bare sentence, and now prints it as any other error, "the
  connection failed: the stream ended before the model finished (trying
  again may help)". A real provider's cut-off stream reads as before.
- **A listener that panics is dropped.** dsh's emit has no such case.
- **A slow listener holds the turn up**, as in dsh. The listener contract
  says to hand slow work on.

### `karaka ask` through the loop

`ask` is now a one-turn chat on a fresh session (`chat::loop_plugins`, the
same plugins as `chat`), so it retries as the provider's policy says. It
prints from the live frames: text on stdout as it is written, reasoning
dimmed on stderr for a terminal, the `stop: …` summary from the `Done`
chunk, and on failure the model's own error line from the last failure
chunk, as before. Its output, messages and exit codes are unchanged; the
CLI test of a 429's error line sets `KARAKA_MAX_RETRIES=0`, since it checks
the line, not the retry.

**A CLI-only behaviour: a retry after text.** dsh's views replace a failed
attempt's text with the retry's, by attempt id. A terminal can't take
printed text back, so `ask` ends the failed attempt's line, and when the
next attempt starts, says `karaka: trying again` on stderr if the failed
one had printed text. A failed attempt that printed nothing retries
silently.

## Agent loop, step five, part A: dsh's chunks in the model seam

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-22.*

### What is done

- **`karaka_model::Event` is dsh's `StreamChunk`** (`llm/src/types.ts:470-482`),
  field for field:
  - `BlockStart { index, block_type }`
  - `TextDelta { index, text }` and `ReasoningDelta { index, text }`
  - `ToolCallDelta { index, id, name, arguments_delta }`
  - `BlockEnd { index, block }`
  - `Usage { usage }`
  - `Finish { reason }`

  Blocks are numbered from 0 in the order they start. `BlockType` is `text`,
  `reasoning` or `tool-call`.
- **`FinishReason`** replaces `StopReason`. It has dsh's `stop`, `tool-calls`
  and `max-tokens`, and Karaka's own `paused`, recorded as an extension;
  dsh's `FinishReasonMap` is merge-extensible. `Response.stop` is now
  `Response.finish`, and `Response.usage` is optional, as dsh's usage is
  until its chunk arrives.
- **Failures stay the stream's `Err(ModelError)`.** dsh's `finish` of kind
  `error` waits for part B, where it is written into the logged stream.
- **The providers stream dsh's chunks.**
  - Anthropic and DeepSeek map `content_block_start`, `_delta` and `_stop`
    one to one onto `block-start`, deltas and `block-end`. `message_stop`
    gives `usage` and then `finish`, as dsh's `llm-deepseek/src/translate.ts`
    does for the same events. DeepSeek also sends what dsh sends with a
    start: a block's opening text as a delta, and a tool call's id and name
    in an empty `tool-call-delta`.
  - The Anthropic profile names the call in every `tool-call-delta`, as
    pi-ai does (`llm-pi-ai/src/stream.ts:189-201`).
  - OpenAI-compatible streams build their blocks as pi-ai's
    `openai-completions` does: one text block, one reasoning block, and one
    block per tool call, each opened by its first piece. Every piece goes
    out as a delta at once. All blocks end when the stream ends, in index
    order.
  - Tool ids are there from the start in all three formats: Anthropic's and
    DeepSeek's `content_block_start` carries the id and name, and an OpenAI
    call's first piece carries its id. A server that sends no id gets
    `call_<index>` at the block's end, as before.
- **Nothing is held back any more.** A tool call cut off by `max_tokens`
  streams and ends like any other, as dsh's adapters send it ("Truncated tool
  JSON is retained in the stream, then pruned by the shared assembler",
  `translate.ts:150`). Assembling drops it. This replaces the providers'
  holding back of tool calls (`4b619b2`), and no consumer that assembles an
  answer ever sees a cut-off call as a finished one.
- **`BlockAssembler`** (`karaka-model`, `assembler.rs`) ports dsh's
  `llm/src/assembler.ts`: `blocks`, `interrupted_blocks`, `usage`, `finish`,
  and `response` once the finish arrives. `complete()` and the loop both use
  it, in place of the loop's own `Answer`.
- **`stream_of(blocks, reason, usage)`** scripts an answer as dsh's mock
  adapter does: each block's start, its content as one delta, its end, then
  `usage` and `finish`. The test fakes use it.
- `karaka ask`'s printer and every test moved to the new chunks. ask's output
  is unchanged; the CLI tests pass as they were.

### Where part A differs from dsh

- **No `replayState` on the finish.** dsh's adapters put reasoning signatures
  in the `finish` chunk's `replayState`. Karaka's blocks carry their own
  signatures, with where they came from (`Block::Reasoning.replay`), so
  `BlockEnd` holds the signature and the finish holds none. The logged
  message's `source.replayState` is still written from the blocks, as
  before. Part B's logged `finish` record can compute the envelope from the
  assembled blocks if dsh's replay tools need it there.
- **An interrupted reasoning block keeps no signature unless the finish had
  arrived.** This matches dsh, whose signatures only come with the finish.
- **The finish is required.** dsh's assembler counts a missing finish as a
  stop. A Karaka stream always ends with a finish or an error, so a stream
  that just ends is a `Network` failure, as before.
- **`tool-call-delta` names.** The Anthropic profile sends the name in every
  delta, as pi-ai does. DeepSeek sends it once, at the start, as dsh's own
  adapter does. OpenAI sends it in every piece once it is known.
- **OpenAI block order** now follows pi-ai: within one chunk, text before
  reasoning before tool calls, and blocks numbered in the order they first
  appear. Before, reasoning always came first.
- **No `totalTokens` or `reasoningTokens`** in `Usage`. dsh's DeepSeek
  adapter computes a total; Karaka's `Usage` has no field for one.

## Agent loop, step five, part B: the compact stream records

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-22.*

### What is done

- **The records** (`karaka-session`, `stream.rs`; dsh's
  `llm/src/assistant-stream.ts`).
  - `StreamAccumulator` packs one call's timed chunks into dsh's records:
    `text-chunks`, `reasoning-chunks` and `tool-call-chunks`, each
    `{ time0, index, dt, texts | args }`, and a raw `chunk` record for
    everything else. The packing rules are dsh's: a delta joins the run before
    it when it is the same kind and block, at a safe gap. A tool call's
    deltas also need the same id and the same name or none. A tool-call
    delta with an empty id or name is kept raw.
  - `expand_stream` gives the exact timed chunks back, checking each record
    as dsh's `validateRecord` does, in its words.
  - Times are epoch milliseconds, as dsh's `Date.now()`; Karaka's `Time` is
    already that. Times, gaps and indices must be JavaScript safe integers.
- **Chunks are kept as dsh's JSON.** A record a dsh adapter wrote, a
  `finish` with `replayState`, one of kind `error`, a block kind Karaka
  doesn't model, or any field it doesn't name, expands and packs again
  unchanged. `chunk_json` writes a Karaka `Event` as dsh's chunk, and
  `chunk_event` reads one back where Karaka has a type for it.
- **The loop feeds the records from the same chunks the frames carry**,
  with the same times (`live.rs`, as dsh's `AssistantStreamAttempt` owns its
  accumulator). Every `assistant/message`, the interrupted one included,
  and every `assistant/attempt` embeds its snapshot.
- **The finish record.**
  - It waits for the settlement, so it can carry the answer's replay state:
    the same envelope the message's `source.replayState` gets, built once
    from the assembled blocks, as a dsh adapter's finish carries it.
  - A failed call's stream ends with a raw `finish` record of kind `error`,
    made from the `ModelError`, with the failure as `turn/end` writes it.
  - A cancelled call has no finish, as in dsh.
- **Checking at the durable boundary**, as dsh does it. dsh's session keeps
  embedded streams opaque: it checks only that `stream` is a list
  (`core/session/src/index.ts:281-293`), which Karaka's type guarantees. Its
  JSONL storage verifier expands each stream and checks that it assembles to
  the logged answer (`session-persistence-jsonl/src/generation.ts:553-577`).
  Karaka has no durable backend yet; `expand_stream` with `chunk_event` and
  the `BlockAssembler` is the check one would run, and the loop tests run it
  on what the loop logs.
- **Tests.** dsh's `assistant-stream.spec.ts` cases: packing, run breaks,
  unsafe values and empty identities, and every malformed record it lists.
  Also round trips (Karaka chunks to records and back, exactly), dsh-written
  records kept whole, and records assembling to the same answer. Loop tests
  cover the embedded stream of an answer, of a signed answer's finish, of a
  failed attempt, and of a cancel.

### Where part B differs from dsh

- **Chunk JSON is Karaka's writing of dsh's shapes.** A `block-end` holds
  v4's content block, as a message holds it, so a reasoning block's
  signature is in the finish's `replayState`, not the block, as in dsh.
  `usage` always writes the two cache counts, as Karaka's logged usage
  does; pi-ai writes them only when not zero.
- **The finish's `replayState` is Karaka's envelope**, pi-ai's v2 or
  DeepSeek's shape (see `convert.rs`), the same one the message's source
  gets, not something an adapter wrote straight off the wire.
- **The full storage verifier isn't ported**, only the pieces it needs.
  It belongs with the first durable backend.
- **No stream reader helpers** (first token time, visible content, joined
  text and the like). Nothing in Karaka reads them yet.


## Durable sessions, part A: the seam, the raw v4 backend, and the store on it

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-22.*

### What is done

- **`SessionHeader`** (`karaka-session`, `header.rs`; dsh's
  `core/session/src/types.ts`): id, `createdAt`, cwd, parent, `isSeeded`,
  origin, delegation depth and agent preset. The version is the constant
  `SESSION_FORMAT_VERSION`, 4. `KNOWN_EVENT_TYPES` is dsh's generated
  vocabulary (`known-event-types.ts`): every type dsh v4 defines, modeled
  by Karaka or not.
- **The store's feed** (`karaka-session`, `store.rs`). A `SessionListener`
  hears every appended event, under the session's lock so in log order,
  and is asked to `flush` a session: dsh's `session/event` and
  `session/flush`. A restored seed is not heard, as dsh never publishes
  one; repair's closers are. `SessionStore::flush(id)` is dsh's
  `sessions.flush`: it waits for every listener and says whether any keeps
  the session. With no listener, sessions are in memory, as before.
- **The seam** (`karaka-session-persistence`; dsh's
  `session/session-persistence`).
  - `SessionPersistence`: `create`, `open(id, Read | Write)`, `stat`,
    `list` and the service `flush`. `SessionHandle`: `read(offset,
    length)`, `append`, `flush`, `close`. Both are object safe, with boxed
    futures, so the backend is a port chosen at startup.
  - `PersistenceError` has dsh's kinds and messages: not found, already
    exists, already owned, read only, ownership lost, handle closed,
    corruption, format unsupported (naming the raw log), plus I/O, an
    aggregate, and `Other` for dsh's plain `Error`s.
  - `contract.rs` is dsh's `storage-contract.ts`: the stored id, a create's
    header, contiguity, and `validate_stored_events`, which refuses an
    unknown non-ignorable type or the legacy `fallback` reason on the raw
    rows, then reads each row as an `Entry` and restores the whole log in a
    `SessionLog`.
  - `LiveWriter` (`live.rs`) is the live write path in front of any write
    handle: a fixed 200 ms window started by the first pending event,
    `flush` as the barrier, a failed batch kept in order with the window
    quiet until the next drain, `close` draining first and closing anyway.
  - `DurableSessions` (`durable.rs`) keeps the store on a backend. Its
    router is the store listener that sends each event to the session's
    writer, as dsh's `JsonlBackendTracker.install`. `open(id, cwd)` is the
    agent loop's `resumeWith` with `restoreOrCreateConfigured`'s fallback:
    take the write handle, read, restore, repair, flush the closers; or
    create on not found. `flush` and `close` cover every session.
    `DurableSessionsPlugin` provides it.
- **The backend** (`karaka-session-jsonl`; dsh's
  `session-persistence-jsonl` with `compression: 'none'`).
  - dsh's layout exactly: `--<project key>--/` or `_no-cwd/`, the session's
    directory named by the injective `~XXXX` escaping over UTF-16 code
    units (with `.` and `..` escaped whole), `session.v4.jsonl`, and
    `session.lock`.
  - The header line in v4's key order, and one row per event in the
    lossless source-event form: runs of three or more `sourceEventSeqs`
    stored as `[start, end]`, expanded back exactly.
  - The scanner (`format.rs`) is dsh's `SessionLogScanner` with v2's row
    decoder: it drops an incomplete last line, and everything from a
    damaged row on unless a later row is a `turn/end`, which refuses the
    file. `admission.rs` runs v4's structural checks on every row before
    that recovery, as dsh's scanner does, and the writer runs them too.
  - Lazy materialization: nothing on disk until the first append or flush,
    which publishes the header and batch through a synced temporary file
    and `link`, after syncing each new directory. A creator closed before
    then leaves no trace.
  - Each append is written and `fsync`ed; a failed write or sync cuts the
    file back to its earlier length, and a failed cut is reported with
    the failure. A write handle cuts a torn tail before its first append.
  - The lock: `flock` through Rust's `File::try_lock` (no new dependency),
    with dsh's inode check and bounded retry, taken at write open, or just
    before a created session's first write. Released by closing; the file
    is never removed.
  - Root: required, resolved once, an existing root must be a readable
    directory. A root holding compressed logs, the old flat layout, an id
    in two project directories, or a header that doesn't name its own
    file are refused with dsh's wording.
- **The CLI.** `KARAKA_SESSIONS` mounts the backend and `DurableSessions`
  for `chat`; `KARAKA_SESSION` names the session (`chat` otherwise).
  `chat` resumes the session before the agent opens it, flushes after each
  turn, before printing its answer, and closes at the end of stdin.
  Without `KARAKA_SESSIONS`, nothing changes. The CLI tests clear both
  variables, so no test can reach a real store.
- **Tests.** dsh's persistence contract suite against this backend; the
  `jsonl.spec.ts` cases that apply to raw v4 (format helpers, refusals,
  generations, durability, the scanner, identity, traversal, listing);
  `current-event-admission.spec.ts`; `load-path.spec.ts` as a plugin
  test; `lease.spec.ts` with a second backend instance standing for a
  second process, and a real second process (the test binary started
  again as the holder, then killed); the v4 fixture written and read back
  event for event; the live write path on paused time; `DurableSessions`
  on the real backend; and a CLI chat resumed by a second run.

### Left out of part A

- Zstandard frames, dsh's default, with torn-frame recovery and the
  storage verifier's stream check: part B. This backend writes raw lines
  only, and refuses a root holding `.jsonl.zstd` logs, as dsh does with
  `compression: 'none'`. There is no `compression` setting yet.
- Historical generations and migration through the catalog: part C. An
  older log is refused at open with dsh's "older than the supported v4"
  wording and its raw path, is an existing id for `create`, and is never
  written: the refusal comes before the lock, so not even `session.lock`
  appears beside it. `stat` refuses it too, and `list` skips it; dsh would
  show its translated header.
- `assertReleasedV4Relationships`, v4's cross-row lifecycle checks (turns,
  steps, tool calls, retries, compaction). `SessionLog::restore` checks
  seqs and surface operations; the rest waits for the catalog in part C.
- The cold-log memo, list concurrency (`listConcurrency`), cancellation
  signals (a dropped future cancels), `eventState`/frozen reads, Windows
  (dsh's named semaphore; the crate builds on Unix only), and the logger
  warnings dsh writes for a torn tail or a failed background batch.
- The checkpoint policy's per-request barrier
  (`session-checkpoint-policy`): `chat` flushes per turn instead.
- `karaka ask` stays in memory: its one-turn session is named `ask`, and
  storing it would make every ask carry on the last.

### Where part A differs from dsh

- **The batching window is in the seam**, written once around any handle,
  not inside each backend's handle. dsh calls it "the seam's internal
  scheduling policy" but writes it in `storage.ts`; the behavior is the
  same. The window's deadline is set when the first event arrives, as
  `setTimeout`. Concurrent drains wait for each other rather than sharing
  one result.
- **The loop doesn't resume sessions itself.** `Agents::open` is
  synchronous and storage isn't, so the caller resumes through
  `DurableSessions::open` first, and the loop finds the session in the
  store, already repaired. dsh's agent loop does both. Making
  `Agents::open` async would let the loop own it, as in dsh.
- **The session kept no header** at this step; it stayed with the handle.
  "Session projections" below gives every live session its header, as
  dsh's does.
- **Typed decoding is strict and comes after the scan.** dsh's row
  decoder checks only the envelope, then `adoptSessionEvent` and the
  catalog validate the whole log. Karaka does the same split, so a row
  that is valid JSON with a good envelope but doesn't read as its typed
  event refuses the file as corruption, even at the tail.
- **A batch is checked and encoded before the lock is taken**, so a
  refused one leaves nothing on disk; dsh takes the lock first.
- **A dropped handle frees its claim and its lock** (`Drop`), where dsh
  relies on `close` or `await using`.
- **A read handle refuses an unreadable log at open.** dsh's read open of
  a current log reads it too, so this matches in effect.

## Fixes after the contract review

*Checked against dsh tag `dsh-v0.2.1-rc.2`, 2026-11-23. Each suspected bug
got a test first; only the ones whose test failed were changed.*

1. **A panicking tool or model stream wedged the agent: fixed.** Only
   request-error handlers and frame listeners were caught. A panic in a
   tool or a model stream killed the driver task with the turn left open,
   and `last_turn` didn't advance. The log didn't refuse what came next,
   as the review expected. It was worse: the next followup appended a
   second `turn/start` for the same turn number inside the open one,
   with the panicked tool call never answered. Now, as in dsh:
   - a tool that panics gets an error result, `Error: <message>`
     (`core/tools/src/index.ts:1917-1924`), and the turn carries on;
   - a model stream that panics, opening or mid-stream, ends its turn with
     `turn/end` error `UNKNOWN` and the panic's message, after an
     `assistant/attempt` if the stream had opened (`agent.ts:462-502`,
     `375-382`). The request-error hook isn't asked, as dsh asks it only
     about failures the model reports.

   Tests: `a_tool_that_panics_gets_an_error_result_and_the_agent_carries_on`
   and `a_model_stream_that_panics_fails_its_turn_and_the_agent_carries_on`.
   A panic elsewhere in the loop's own code still kills the driver;
   nothing in the loop is known to panic.
2. **A half-open resume: fixed.** If repair or its flush failed,
   `DurableSessions::open` left the writer registered and the session in
   the store, so the next `open` returned it with its closers unwritten.
   Now it follows `resumeWith` (`agent-loop/src/index.ts:875-921`): the
   closers are appended through the handle before the session is
   restored. If that fails, the handle is closed and nothing is
   published, so a later `open` starts over. Test (a backend whose first
   append fails):
   `a_resume_whose_closers_fail_to_store_publishes_nothing_and_can_be_retried`.
3. **Underflow in the `sourceEventSeqs` range check: fixed.** Plain
   members outnumbering the seq, then a range, panicked in a debug build;
   a release build wrapped, and a later check refused the row with
   another message. Now there is no room left, and the row is refused
   with dsh's "range exceeds its event seq". Test:
   `a_range_after_too_many_members_is_refused`.
4. **A fractional `providerRetryAfterMs`: fixed.** dsh does produce one:
   its DeepSeek transport turns `Retry-After: 1.2345` into `1234.5`
   (`llm-deepseek/src/transport.ts:37`), and `turn/end` stores the
   failure. The log loaded, contrary to the review, but the reason fell
   back to `TurnEndReason::Other`, so Karaka didn't read it as a failure.
   The field is now a JSON number, kept as written, so it reads as a
   failure and is written back the same. The retry plugin reads it as a
   float, as dsh's `llm-retry` does. Test:
   `a_fractional_retry_wait_from_dsh_loads_and_round_trips`.
5. **An empty aborted turn between queued turns: not a bug I could make
   fail.** dsh checks its signal before `turn/start` (`agent.ts:304`)
   because, in dsh, other code can run in the gap between one turn and the
   next (`while (await this.turn())`). Karaka's driver has no such gap. From
   making the next turn's cancel switch to appending its `turn/start`, it
   never awaits, so no task on the same thread can cancel in between. A
   cancel from the turn's own `turn/end` hits the old switch, and a
   followup sent after it runs as the next turn, as in dsh. The cancel
   that remains is one from another thread landing within those few
   instructions. A check before `turn/start` wouldn't close that race. It
   could still land just after the check. And what it would leave is a
   well-formed `turn/start` and `turn/end` (aborted) with no step. That is
   the same shape dsh itself logs for a cancel right after a followup,
   because there `turn/start` is appended synchronously. No code changed.

Also: an interrupted `assistant/message` now carries the usage if its
chunk came before the cancel, as dsh writes `live.usage` (`agent.ts:480`).
The comment saying Karaka's models report usage only when they finish
was wrong since step five, part A. Test:
`a_cancel_after_the_usage_keeps_it_on_the_partial_answer`.

## Durable sessions, part B: Zstandard frames, the default

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-25.*

### What is done

- **The setting.** `JsonlConfig::compression` is `Compression::Zstd` by
  default, or `Compression::None`, dsh's `'zstd' | 'none'`
  (`DEFAULT_COMPRESSION`, `JsonlCompressionSchema`). The filename rule is
  dsh's `generationLogFilename`: `session.v4.jsonl.zstd`, or
  `session.v4.jsonl` raw. `JsonlConfig::new(root)` takes the default; the
  CLI uses it, so `KARAKA_SESSIONS` now writes compressed logs.
- **A log in the other encoding**, checked as dsh does it, is not "not
  found": dsh refuses it loudly (`encodingMismatch`, from
  `resolveGenerationInDirectory`, the whole-root `ensureRootEncoding`, and
  `rejectOppositeArtifact` before a create's first write). Karaka does the
  same in both directions, with dsh's text: `uses .jsonl, but this backend
  is configured for compression "zstd"` and the reverse.
- **Frames** (`frames.rs`, dsh's `zstd.ts`).
  - `compress_frame` makes one independent frame with the checksum flag, at
    zstd's default level, as Node's `zstdCompress` does.
  - `scan_frames` is the structural scanner: magic, frame header, blocks
    and checksum, with no decompression. A frame the bytes end inside gives
    `torn_start`. It refuses an invalid magic, a reserved frame-header bit
    or a reserved block type with dsh's text and byte offset. `max_frames`
    is kept: the header-only read uses it to stop after the first frame.
  - `decompress_frame` decodes one complete frame and checks its checksum
    (libzstd's streaming decoder does by default).
  - `decompress_prefix` reads the streaming decoder until it errors or the
    input ends, keeping what it emitted. That is every block that arrived
    whole. Tested: a 300 KB batch cut mid-frame gives back its first blocks,
    with the records flushed into them, and a frame cut inside its header
    gives nothing.
  - The module is public, for tools and tests that inspect a stored log.
- **Writing.** The header line is a frame of its own, and each durable
  batch is one more frame: the lazy create publishes header frame plus
  first-batch frame, a flushed empty session is the header frame alone
  (`encodeMaterialization`, `encodeEventBatch`). Frames go through the same
  append as raw lines, so fsync per batch and rollback are unchanged: a
  failed write or sync cuts the file back to the end of the last complete
  frame.
- **Reading** (`format.rs`, `scan_zstd_log`; dsh's `readZstdPrefix`).
  - The first frame must be exactly one header line
    (`assertZstdHeaderFrame`).
  - Every complete frame is decoded and fed, in order, to the same scanner
    raw logs use, so the admission and v4 checks run unchanged on the
    decoded text.
  - Every complete frame must end on a record boundary, or the log is
    refused ("complete frame contains a torn JSONL record").
  - A torn last frame contributes the complete records its prefix decodes
    to, or nothing when it doesn't decode.
  - A frame that fails to decode, its checksum included, is refused as dsh
    words it: "frame at byte N failed validation".
  - `stat` and `list` read only the header frame (`readFirstZstdLine`). A
    damaged one refuses `stat` ("header frame failed validation") and is
    skipped by `list`.
- **Repair** (dsh's `persistContiguous` with `truncateTornTail`). A write
  open keeps the torn frame's start and its recovered records. The first
  append cuts the file there, then writes the recovered records again as a
  frame of their own, then the batch. Each step is forgotten only once it
  lands, so a failed rewrite is retried exactly once at the next append. A
  raw log has the same shape, with nothing to recover: a torn raw tail is
  one incomplete line.
- **The dependency.** The `zstd` crate (libzstd), pinned to `=0.14.3`
  (2026-10-16), without default features (pre-1.0 formats and the
  dictionary builder). The lockfile pins `zstd-safe` 8.2.0 and `zstd-sys`
  2.1.2 (libzstd 1.5.7), released with it. The newest at the time
  (0.14.5, libzstd 1.6.0) were a day old.
- **Tests.**
  - The seam contract now runs in both encodings (`tests/contract.rs` and
    `tests/contract/cases.rs`), as dsh runs it for `jsonl-none` and
    `jsonl-zstd`, each with its own torn tail.
  - `zstd.spec.ts`'s structure cases (`frames.rs`), and its backend cases
    (`tests/zstd.rs`): the default and its name, one frame per header and
    per batch, round trips, a frame torn mid-batch, one torn at its
    checksum, one cut inside its header, a torn frame with no complete
    record, a complete frame ending mid-record, bad magic and reserved
    bits, a checksum mismatch, damaged header frames, and encoding
    mismatch both ways.
  - The rollback and the retried rewrite of a recovered tail, as unit
    tests with the injected sync failure.
  - `DurableSessions` and the CLI now run on the default encoding.
- **Bytes from dsh's encoder.** dsh's tests ship no zstd fixture; they
  make frames at run time with `compressZstdFrame`, which is exactly
  `zlib.zstdCompress(input, { params: { ZSTD_c_checksumFlag: 1 } })`.
  `tests/fixtures/node-zstd-session.jsonl.zstd` is a two-turn synthetic
  session written by that same Node call
  (`tests/fixtures/generate-node-zstd-session.mjs`, standalone, importing
  nothing from dsh). Node writes single-segment frames with a content
  size, unlike the Rust encoder, so the test covers the other header
  form. Karaka reads it, lists it, and appends its own frame after Node's
  bytes. Running dsh's own TypeScript to write the fixture wasn't
  possible here.

### Left out of part B

- **The saved-stream check**: expanding each embedded stream and
  assembling it against its message. dsh runs it only in
  `verifyCurrentGeneration`, on a migrated generation (`index.ts:713`),
  so it belongs with migration in part C.
- **Making `Agents::open` async**, still out of scope.
- **dsh's Node-private multi-frame decoder, its decode time slices, and
  frame-by-frame cancellation.** Each frame is decoded on the blocking
  pool, and a dropped future doesn't stop it.
- **The torn-tail warning** dsh logs on repair: Karaka has no logger yet,
  as in part A.

### Where part B differs from dsh

- **libzstd through the `zstd` crate, not Node's zlib.** The frames are
  standard and interchange both ways. The Rust encoder writes frames
  without a content size (multi-segment, a window descriptor); Node
  writes single-segment ones. Both are dsh-valid.
- **The header-only read refuses with dsh's message, minus JavaScript's
  `Error: ` prefix** that `String(error)` adds inside it.
- **A torn last frame whose prefix doesn't decode recovers nothing,** as
  in dsh. The prefix is read with a streaming decoder rather than
  `ZSTD_e_flush`, which yields the same whole blocks.
- **A failed frame decode keeps dsh's message, without its cause.**

## Durable sessions, part C: closing the v4 gaps

*Checked against dsh tag `dsh-v0.2.1-rc.2`, 2026-11-25. Each reported gap
got a test first. Only the ones whose test failed were changed.*

### Decision: no migration of older formats

dsh's v0-to-v4 migrations are about 8,000 lines. Karaka has only ever
written v4, and Play This Life keeps its sessions in Postgres, not in
JSONL files. The user decided to drop migration. Karaka keeps refusing an
older generation with dsh's "older than the supported v4" wording and the
raw log's path. It treats one as an existing id for `create`, and never
writes it: no successor, no lock. The format catalog, the historical
codecs and the migration verifier are not ported.

### The gaps

1. **A second open of an open session: not a gap.** dsh refuses in
   exactly these cases, and Karaka matches each:
   - a second write handle in one backend instance (the contract's "write
     ownership is single-holder per instance");
   - a writer in another process or instance, through the `flock`;
   - an agent-loop `resume` while a writer is held, as `session/writer-held`
     in the session controller.

   The controller first hands back a live agent, and shares one resume
   between concurrent callers (`api/session-controller/src/agent.ts:213-249`).
   `DurableSessions::open` is that layer: it returns a session already
   live and stored, and one open at a time runs. A writer held elsewhere,
   in this process or another, is refused as `AlreadyOwned`. The new test
   `a_writer_held_elsewhere_in_this_process_is_refused_as_owned` passed
   before any change.
2. **`session/end-seed` on resume: fixed.** Not fork-only. dsh's Session,
   built from a stored log, appends an untagged `session/end-seed {}`
   unless the log already ends with one (`core/session/src/index.ts:694-698`),
   and the agent loop stores it with the unstored suffix. A fork's marker,
   `{ inherited: true }`, is the only fork part (`fork.ts`); forks aren't
   ported. `DurableSessions::open` now appends the closers and the marker
   through the handle before restoring the session. Test:
   `each_resume_stores_an_end_seed_marker_unless_the_log_ends_with_one`.
3. **Surface fields and `image/offload`: fixed** (`checks.rs`,
   `surface.rs`, `json.rs`).
   - **Surface fields.** A known event that can't join the surface, such
     as `approval/asked`, or an unknown one not marked ignorable, may not
     carry `surfaceOp` or `sourceEventSeqs`. Only an unknown ignorable
     event keeps them opaque. The refusal names the one field, as dsh's
     `surfaceOpOf` does; Karaka's lifecycle types had joined both into one
     message.
   - **`image/offload`.** dsh's stored-log reader always installs the
     image-offload projection (`session-format-catalog/src/message-projections.ts`),
     so a valid offload is admitted and a malformed one refused in its
     words: targets, a current surface node, a user message or tool
     result, strictly increasing indexes, an image that exists and isn't
     offloaded already, counting earlier offloads. Karaka sends no images
     to models, so the offload changes no derived history; only admission
     follows dsh.

   Tests: `tests/admission.rs`.
4. **Developer messages: fixed** (`checks.rs`, `json.rs`; dsh's
   `validateSessionEventData` and `assertDeveloperHeader`):
   - tool-change blocks only in developer messages;
   - a nonempty `toolName`;
   - no inline tool definition;
   - `headerSeq` exactly when tools are added, naming an earlier
     `request/header`;
   - each added tool defined once and whole there, `deferLoading` true
     when present.

   These were only in the JSONL backend's row admission; now the session
   log checks them for every append and restore. The developer role and
   event go together with dsh's message, checked on the raw JSON before
   the typed reader's own refusal. A derive test that added a tool
   without a header now removes one instead. Tests: `tests/admission.rs`.
5. **The saved-stream check: ported**, as
   `karaka_session::check_assistant_streams` (`verify.rs`; dsh's
   `assertCurrentAssistantStreams`, in its words).
   - What it checks: every stream must expand. Each answer's content must
     be what the `BlockAssembler` makes of the stream (the interrupted
     blocks for an interrupted answer), and its usage and replay state
     must be what the stream wrote.
   - Where it runs: as in dsh, not on an open. Every agent-loop harness
     runs it on every session when dropped, and every CLI `chat` run now
     stores its sessions in a fresh temporary root and checks each log.
     The v4 fixture is checked too. A loop test edits a logged answer, to
     show the check isn't vacuous.
   - What it found: no disagreement in Karaka's writer. It did find that
     the hand-written fixture broke dsh's rule: its first answer had usage
     and replay state its stream never wrote. Its stream now ends with the
     usage and the finish a writer would have logged.

### Where part C differs from dsh

- **Content is compared through Karaka's types.** dsh's assembler builds
  v4 content blocks straight from the chunks. Karaka assembles its own
  blocks and turns them into v4 content with the writer's converter. For
  Karaka's logs the two agree. A dsh log whose blocks carry fields
  Karaka's converter doesn't write could be refused by this check where
  dsh's passes. Usage and replay state are compared as the stream wrote
  them, as dsh does.
- **The resume's closers and marker are one batch.** dsh appends the
  closers, then the marker with the rest of the unstored suffix.
- **The checks' messages carry Karaka's subject**, `session event at seq
  N: ...`. dsh's subject varies with the caller: `session event at seq N`,
  `seed TYPE at index N`, or `developer/message at seq N`.
- **`image/offload` is admitted as dsh's reader admits it.** A dsh Session
  without the image-offload plugin refuses one live ("requires a message
  projection"); Karaka never writes one.

### Still different, and not small

- **v4's cross-row relationship checks** (`assertReleasedV4Relationships`):
  lifecycle nesting, tool-call lifecycles, retries, compaction, titles,
  commands, catalogs and deliveries.
- **Full payload adoption** (`adoptSessionEvent` and message validation).
  Karaka's typed reader checks the shapes it models, in its own words.
- **Forks and seeded sessions**: the tagged inherited marker, and
  `inheritedEventCount` beyond 0, in the store and `DurableSessions`.
- **Message projections in general.** Only `image/offload`'s admission is
  ported, and its effect is moot while Karaka sends no images.

## System prompt

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-25: `packages/core/system-prompt`
and its three spec files.*

### What is done

- **One crate, `karaka-system-prompt`**, the seam and its implementation
  together. dsh's `SystemPrompt` is one concrete registry with nothing
  behind it to swap: no backend, no second implementation. That is
  Karaka's session-store shape, not persistence's port-plus-backend.
  `SystemPromptPlugin` provides the `SystemPrompt` port in the static
  kernel.
- **The registry**, with dsh's rules and words:
  - **Sections:** static or worked out per assembly, ascending `order`,
    ties by name in UTF-16 code-unit order, as JavaScript compares. A
    `complete` section is the whole prompt, restored after the listeners,
    and two fail the assembly. Duplicates and non-finite orders are
    refused per layer.
  - **Variables:** `[a-z][a-z0-9_]*`, resolved per assembly, scoped ones
    shadowing global ones, providers added during an assembly read in it.
    Rendering is strict: an unknown or valueless reference and a malformed
    group fail, a lone `{{` is prose, values aren't scanned again, and
    `interpolate: false` keeps text literal.
  - **Tool sources:** their schemas taken before any is asked, then
    ordered by name or by `tool_order`, with a known-names universe for
    tools hidden in one assembly. The rest entry `<unlisted-tools>` is
    reserved.
  - **Runtime context:** order, `required`, suppression (global, scoped,
    and `include_runtime_context: false`), `refresh_context`, and the
    snapshot renderers.
  - **Listeners:** dsh's `system-prompt/assemble` waterfall, as
    `on_assemble` with a `next` that runs the rest. Scoped listeners shape
    only their scope's assemblies.
- **Config:** `include_harness_identity` (true), `include_runtime_context`
  (true), `persona_prefix` at order 0, `persona_suffix` at 10200, and
  `tool_order`. A duplicate or a missing rest entry fails at setup; a
  listed name no source knows fails every assembly.
- **Agent scoping:** a `Scope` is one agent's, named by its session id. The
  loop assembles for its session's scope, so a contribution registered
  there shadows a global one of the same name for that agent alone.
- **The loop** follows dsh's pre-step and step (`agent.ts:272`, `407-442`):
  - Each step assembles once, after claiming its input and before
    `step/start`; a failed assembly ends the turn with no step, under
    `UNKNOWN`.
  - It renders the prompt once at the step's start; a failed rendering
    fails the step.
  - Every attempt logs that prompt through the existing system-message
    projection and sends the assembly's tools. The `request/header`
    records the same tool order.
  - The loop plugin registers dsh's `provider` and `model` variables
    (`agent-loop/src/index.ts:389-390`).
  - `LoopConfig` no longer has a `system` field.
  - What the log records keeps dsh's shape: `system/message` events and the
    request header, unchanged apart from their content.
- **Tools:** `ToolsPlugin` requires the prompt port and registers the
  registry as a tool source, as dsh's tool runtime does
  (`core/tools/src/index.ts:857`). So tools now reach the model by name,
  not in registration order.
- **The CLI:** `KARAKA_SYSTEM` is the persona prefix, so a request's system
  prompt is the identity line, a blank line, then the user's text. `ask`
  and `chat` both get it. No new environment variable.
- **Tests:**
  - The three spec files, where they apply: `tests/system_prompt.rs`,
    `tests/scoped.rs`, `tests/tool_order.rs`, and the renderer's cases in
    `assembly.rs`.
  - Loop tests, each failing first: the prompt and tools come from the
    registry with the identity first and tools by name; a failed assembly
    ends the turn before its step; a prompt that doesn't render fails its
    step; a scoped section reaches its own session alone.
  - Existing loop tests run with the identity off (`quiet`), so their
    prompts stay exactly their persona.

### Where it differs from dsh

- **The identity line is `You are an AI agent powered by Karaka.`**, at
  dsh's order of −1000. dsh's names DeepSeek Harness. This is deliberate:
  Karaka is provider-neutral.
- **Only the placements of contributors Karaka has are kept**: the
  identity (−1000), the persona prefix (0) and suffix (10200). There is no
  context-order table, since no context contributor exists. Listed below.
- **No `system-prompt/change` event.** Karaka has no event bus, so the
  specs' change and rollback cases are left out.
- **A registration is taken back by `Registration::remove`.** dsh's Cordis
  effects also end when their fiber is disposed. Dropping a registration
  keeps the contribution.
- **One level of scope**, one agent's. dsh's scopes nest, farthest first.
- **`AssembleContext` is only the scope.** dsh's also carries a signal and
  merge-extensible fields, such as the agent its variables read options
  from. `provider` and `model` are the loop's one config, the same for
  every agent.
- **Listeners run in the order added.** Cordis's `prepend` isn't ported.
- **The duplicate-name message for a global layer** says to register "in
  that agent's scope" where dsh's names `agent.ctx`.
- **Tool schemas have no `deferLoading`.** Karaka's model seam doesn't
  model it.
- **Runtime context** was not yet shown to the model at this step; see
  "Runtime context" below, which ports it.

### dsh's other contributors, not ported

These are section placements dsh allocates (`SECTION_ORDERS`), whose
contributors are other packages. None is in Karaka.

- `PLAN_POLICY` 500 (plan mode)
- `TEAM_POLICY` 600
- `PTC_ONLY` 800 (tools)
- `FILE_REFERENCE` 900
- per-tool guidance:
  - shell: `TOOL_BASH` 1000, `TOOL_PWSH` 1010
  - files: `TOOL_READ` 1100, `TOOL_WRITE` 1200, `TOOL_EDIT` 1300,
    `TOOL_GLOB` 1400, `TOOL_GREP` 1500
  - processes: `TOOL_JOBS` 1600, `TOOL_PTY` 1700
  - web: `TOOL_WEB_SEARCH` 2000, `TOOL_WEB_FETCH` 2100
  - `TOOL_LSP` 2200, `TOOL_SESSION_QUERY` 2300, `TOOL_GOAL` 2400
  - agents and workflows: `TOOL_WORKFLOW` 2600, `TOOL_RALPH` 2700,
    `TOOL_SUBAGENT` 2800, `TOOL_REPORT` 2900
  - `TOOL_COMPUTER_USE` 3000
- `MCP_SERVERS` 3100
- `TOOLS_SDK` 5000 (tools: the generated SDK and collapse sections)
- `DELIVERABLE_FILE_REFERENCES` 9000
- `STRUCTURED_OUTPUT` 9900 (subagents)
- `HARNESS_SOURCE` 10000, `WEB_SURFACE` 10100 (harness dev context)

And dsh's context placements (`CONTEXT_ORDERS`):

- `WORKING_DIRECTORY` 100
- `SANDBOX_POLICY` 110
- `APPROVAL_POLICY` 115
- `SUBAGENT_DELEGATION` 120
- `TEAM_IDENTITY` 125
- `HARNESS_SOURCE` 200
- `WEB_SURFACE` 210

Personas, presets and skills are separate dsh plugins and are out of
scope. dsh's assembly pulls in no guidance of its own beyond the identity
line; all of the above comes from the packages that own those facts.

## Runtime context

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-25:
`agent-loop/src/runtime-context.ts` (`RuntimeContextProjection`) and its use
in `agent.ts`.*

### What is done

- **The snapshot** (`karaka-agent-loop`, `runtime_context.rs`):
  - It is a `user/message` with source `runtime-context`, appended to the
    surface. Its text is the registry's rendered context, opened by
    "Current runtime context. This snapshot supersedes earlier
    runtime-context snapshots."
  - Its source carries `form: "snapshot"` and the named sections. Context
    that went away after a snapshot was sent sends dsh's CLEARED text with
    a bare `{ "kind": "runtime-context" }` source.
  - A snapshot is sent only when it differs from the one in effect: the
    newest runtime-context message still on the surface, when that is one
    text block.
  - No context, and none ever sent, sends nothing.
  - A replacement that cites the snapshot in effect, as compaction does,
    drops it, so the next step sends it again, or CLEARED.
- **Resume.** When the agent is made, the snapshot in effect is worked out
  from the log, newest first, as dsh's constructor does, so a resumed
  session doesn't send an unchanged snapshot again. The projection then
  follows the log. dsh uses a `session/event` listener; Karaka reads the
  events it hasn't seen each time it is asked. Since only the log changes
  the state, the outcome is the same.
- **Where it sits in the log**, as dsh admits it (`agent.ts:407-442`):
  - Each attempt reads the context again with `refresh_context`.
  - A cancel then (`agent.ts:414`), including one a context provider
    triggers, logs nothing of the step.
  - Then the system-prompt commits, then the step's input, then the
    snapshot when it changed, then `request/header` and `request/context`
    as the request is built.
  - A retry whose snapshot was compacted meanwhile sends it again without
    logging the input twice.
  - Context that doesn't render ends the turn before its step, as dsh's
    pre-step renders it for its default decision (`agent.ts:277`).
- **Required context survives `include_runtime_context: false`**, by the
  registry's suppression rules, which the refresh applies at each attempt.
- **Order table:** `ContextOrder::WorkingDirectory`, at dsh's 100, for the
  working-directory service coming next. The other context placements stay
  listed under "System prompt".
- **Tests:**
  - dsh's `runtime-context.spec.ts`, as unit tests of the projection.
  - The `loop.spec.ts` runtime-context cases that need no pre-step hook:
    - context sent when it changes and cleared when it goes, with no
      prompt rewrite and one `initial` header;
    - a snapshot compacted away is sent again;
    - compacted context that went away is cleared;
    - an unrelated replacement sends nothing;
    - a malformed retained snapshot is replaced;
    - a retry after compaction sends the snapshot once more;
    - a cancel from a context provider commits nothing.
  - Karaka's own: required context with runtime context off; a resumed
    session that doesn't resend an unchanged snapshot but sends a changed
    one.
  - Every loop log still passes the saved-stream check and the session's
    log checks.

### Where it differs from dsh

- **No pre-step hook**, so the snapshot always goes after the step's
  input, which is where dsh's default pre-step decision puts it. dsh's
  cases that move it, or suppress it, through `agent/pre-step` aren't
  ported: "replaces a stale owned snapshot at its accepted position",
  "drops an uncommitted optional snapshot suppressed after the pre-step
  fallback", "reconciles runtime context replaced before/after the pre-step
  fallback", and the pre-step `reject`/`empty` cases.
- **The snapshot's id** is `runtime-context-{seq}`, in the loop's id
  style; dsh's is random.
- **The projection reads unseen events when asked**, where dsh listens to
  `session/event`.
- **No context contributor exists yet.** The CLI sends no snapshot until
  the working-directory service is ported.

## Session projections

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-25:
`session/session-projection` (`src/index.ts`, `src/types.ts`, the README,
and `tests/registry.spec.ts`).*

### What is done

- **The crate** `karaka-session-projection`, with
  `SessionProjectionsPlugin`. The plugin requires the `SessionStore` port
  and provides the `SessionProjections` port. The binary mounts it after
  the sessions plugin. No unit is registered yet; working-directory will
  be the first.
- **A unit** is a `Projection`:
  - `KEY`;
  - `state_version()`;
  - `init(header, inherited_event_count)`;
  - `apply(state, entry) -> Option<State>`, where `None` means unchanged.

  A unit that also implements `ClientView` (`type View`, `view(state)`) is
  client-visible. It is registered with `register`. A unit without one is
  host-only and is registered with `register_host_only`. These are dsh's
  two `register` overloads.
- **The drive.** The registry follows the store as a `SessionListener`,
  dsh's `session/event`. Every appended event passes every unit, in
  registration order.
  - A cell is built when first needed, folding the log from `init`. This
    covers a unit registered after events flowed, and a session restored
    from storage, whose seed is never heard, as in dsh.
  - When `apply` says unchanged, no view is worked out.
  - A view is worked out only while someone listens. It is heard only when
    it differs from the last view worked out.
  - A change no one heard leaves nothing to compare the next view with, so
    that next view is heard. This is dsh's two-slot buffer, and all 960
    cases of dsh's identity sweep pass.
- **The reads:**
  - `snapshot(session, keys)` gives `{asOfSeq, values}`: client-visible
    views only, every unit folded first.
  - `on_changed(listener)` gives the session id, key, view JSON and the
    seq of the event that changed it.
  - `state_of::<P>(session)` returns the state as a read-only `Arc`, with
    no view worked out.
  - `checkpoint(session)` gives every unit's `{ver, seq, val}` row as
    detached JSON.
  - `restore_floor(checkpoint)`, `restore(checkpoint, events, base_seq,
    header, inherited_event_count)` and `view_checkpoint(checkpoint, keys)`
    follow dsh's rules: the one-below anchor, a row usable only at its
    version and within the supplied end, "re-read from seq 0", the gap
    refusal, and rows that no longer read back being left out of views.
  - A seq before the first event is written -1, as dsh's
    `SessionSeqCursor`.
- **Keys.**
  - A second registrant of a key at the same state version shares the
    unit and its cells.
  - A different version is refused, with dsh's message.
  - Each registration is a handle. When the last registrant calls
    `remove`, the key and its cells go; re-registering folds the log
    again.
  - `ChangeSubscription::remove` stops a listener.
  - Dropping either handle keeps what it registered, as in the
    system-prompt crate.
- **One cut under threads.** dsh's cut is one synchronous tick. Here:
  - The drive runs under the session's log lock, then takes the
    registry's.
  - A read copies only the events its cells haven't seen, with the
    registry unlocked, then locks the registry.
  - If an append drove the cells past that copy meanwhile, the read goes
    again.
  - So every value reflects exactly the events up to `asOfSeq`. A test
    snapshots while another thread appends.
- **Sessions carry their header** (`karaka-session`):
  - `Session::header()` and `Session::inherited_event_count()`, which dsh's
    `Session` has and `init` needs.
  - `SessionStore::create(id)` stamps a fresh header with the current
    time, as dsh's `create` does.
  - `create_with(header)` and `restore_with(header, inherited_event_count,
    entries)` take a stored one.
  - `DurableSessions` now passes the backend's header, both when it
    creates a session and when it resumes one, so a resumed session keeps
    its stored cwd.
- **Listeners see the session** (`karaka-session`). `SessionListener::event`
  now takes an `Appended`: the session's id, header, inherited count, and
  its log up to and including the event, read in place under the lock.
  That is what dsh's `session/event` passes (the `Session`). The drive
  needs it to build a cell mid-stream without calling back into the
  locked session.
- **Tests:**
  - every `registry.spec.ts` case that Rust can express (see below);
  - a second registrant with another state type;
  - `snapshot` with keys;
  - a restore over a gap;
  - a restored session folded on first read, then followed;
  - one cut during concurrent appends;
  - the plugin;
  - sessions keeping their header in the store and through `DurableSessions`;
  - a listener shown the log as of each event of a batch.

### Left out

- **`hydrate` and `cachedSnapshot`.** Both serve the projection cache and
  session listing. They come with the cache plugin, which is out of scope.
- **Cases Rust rules out.** A non-integer or negative `stateVersion` can't
  be written (`u64`). A view that returns a Promise can't either, so
  "fails loud when a unit view violates its own schema" has no Rust form.
- **Cordis fibers.** "Removes registrations and change listeners when
  their owning fiber unloads" is ported as the two handles' `remove`.
  "Keeps a yielded registration live until the composite finishes using it"
  has no equivalent, because Karaka has no effect composites.
- **The `session/created` hook.** dsh builds a new session's cells at
  creation. Here they are built at its first event or read, which gives
  the same state. The only difference is when `init` runs.

### Where it differs from dsh

- **"Unchanged" is a value, not a reference.**
  - `apply` returns `None` for unchanged, where dsh returns the same
    reference.
  - Views are compared with `PartialEq`, where dsh uses `Object.is`. So a
    new view equal to the last one is not heard, where dsh publishes a
    structurally equal new object. A unit no longer has to reuse a
    reference to stay quiet.
  - The identity sweep gives each view identity a distinct value.
- **States are typed.** Each unit's state is its own Rust type behind an
  erased cell, so there is no `stateSchema`:
  - restore reads a row back with `Deserialize` and refuses one that
    doesn't fit, as dsh's schema parse does;
  - views and checkpoints go to JSON with `Serialize`. A value that
    doesn't serialize is the unit's bug, and the registry panics naming
    the key, as dsh's parse throws.
  - A key can't be shared across state types; dsh has no types to compare
    at runtime.
- **`state_of` names the unit's type**, `state_of::<P>(session)`, where
  dsh names the key and its type table. It returns an `Arc` of the live
  state rather than the live object.
- **Change listeners get the session id**, not the session. They run with
  the session's log locked, after the registry is unlocked. So, like
  units, they must not call back into the session or the registry.
- **Cells are keyed by session id**, where dsh uses a `WeakMap` by
  session. Karaka's store never drops a session, so neither does a cell
  until its key is removed.
- **The in-memory store doesn't check the inherited count** against the
  log or the header's `is_seeded`. The JSONL format does, at write time.
- **A restored session has a fresh header** when it comes in through
  `SessionStore::restore(id, entries)`, which is kept for tests and
  fixtures. Storage goes through `restore_with` and the stored header.

## Filesystem

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-25: `fs/fs` (`src/index.ts`,
`src/types.ts`, `tests/service.spec.ts`) and `fs/fs-local` (`src/index.ts`,
`src/fsio.ts`, and the `filesystem`, `fsio` and `watch` specs).*

### What is done

- **The seam** (`karaka-fs`):
  - `FileSystem` is the `dyn FileSystem` port. It has:
    - `resolve`, `process_path`, `process_path_from_host_path` (by
      default `None`), `file_url` and `contains`;
    - `stat` and `lstat`;
    - `read_text`, `stream_text`, `read_bytes` and `read_byte_range`;
    - `list_dir`;
    - `write_text` and `edit_text`;
    - `watch`, which by default refuses with dsh's `FS_IO_ERROR` message.
  - The vocabulary is all of `types.ts`:
    - `FsTargetKey`, `FsVersion` and `FsObservation`;
    - `FsTarget`, `FsInfo`, `FsPathInfo` and `FsDirEntry`;
    - `FsWriteIntent` (`CreateIfAbsent`, `ReplaceIfVersion`) and
      `FsWriteOutcome`;
    - `FsEditRequest` and `FsEditOutcome`;
    - `FsErrorCode`, with dsh's thirteen names;
    - `FsError`: a code, a message, and a chained source.
  - Calls return boxed futures, as the persistence port's do.
- **Cancellation.** Every call takes an optional `AbortSignal`, made by an
  `AbortController` (dsh's names). An aborted one ends the call with
  `FS_ABORTED` and dsh's "`verb` aborted" message, at dsh's check points.
  The agent seam's `Cancellation` wasn't reused: it carries a turn's
  `CancelCause`, and the filesystem seam shouldn't depend on the agent
  seam.
- **The backend** (`karaka-fs-local`):
  - `LocalFileSystem` takes `LocalFsConfig { cwd, diff_basis_max_bytes }`.
    The defaults are the process's directory and 10 MiB.
  - `LocalFsPlugin` provides the port, and the binary mounts it.
  - **Resolution.** The key is the realpath. A missing target keys on its
    nearest real ancestor, with the missing part appended, so the key is
    the same before and after it is created. A display path with a `..`
    segment is kept as spelled, so the kernel resolves it physically;
    `..` through a missing directory is refused. A path under a file is
    `FS_NOT_FOUND`.
  - `paths.rs` reimplements Node's POSIX `resolve`, `dirname` and
    `basename`. `std::path` reads `/a/..` differently, and dsh relies on
    Node's reading.
  - **Versions** are dsh's string: `dev:ino:size:mtimeNs:ctimeNs`.
  - **Reads.**
    - Text reads refuse a NUL in the first 8 KiB, and invalid UTF-8. A
      leading BOM is dropped, as Node's `TextDecoder` drops it, and so an
      edit writes the file back without it, as dsh's does.
    - `stream_text` decodes across 64 KiB chunks. Its refusals arrive as
      the stream's first item, as dsh's generator throws on its first
      step.
    - `read_bytes` refuses by the stat size, then reads one byte past the
      cap, so a file that grew since the stat is caught.
    - `read_byte_range` reads only the window.
  - **Listing.** Children are in name order. Each target is resolved from
    the listed directory's own realpath, with metadata only while the
    child still exists. Errors use dsh's wording (`not found`,
    `permission denied`, or the I/O error).
  - **Writes.**
    - The new content is written to an owner-only (0o600) temp file, in a
      private (0o700) staging directory beside the target. It is synced,
      given the existing file's mode, and published with `rename`.
    - A guarded create publishes with a hard link instead, which never
      replaces anything. If it fails, the target is inspected to tell
      dsh's cases apart:
      - a file there: `FS_NOT_OBSERVED`;
      - something else there: `FS_NOT_REGULAR_FILE`;
      - the link reported a collision that has since vanished:
        `FS_NOT_OBSERVED`;
      - anything else: `FS_IO_ERROR`.
    - The staging directory is always removed. A cleanup failure after
      publication is ignored; one before it is reported with dsh's
      "write failed (…) and temp cleanup failed (…)".
    - The overwrite diff basis, `before`, is best-effort. It is read from
      the opened file itself and declined when either side reaches the
      limit (in UTF-8 bytes), or when the old file is binary, invalid
      UTF-8, changed size while read, or gone.
  - **Edits.**
    - The freshness check comes before matching, and a missing target is
      stale either way.
    - Matching is literal after CRLF is normalized. An empty search or no
      match is `FS_EDIT_NOT_FOUND`; several matches without `replace_all`
      are `FS_AMBIGUOUS_EDIT`.
    - Line endings are detected on the first 4096 UTF-16 units and
      restored on write-back.
  - **Turns per target.** Writes and edits of one key take turns through a
    fair async lock, so of two at one version, one wins and the other is
    stale. A key's lock is forgotten once no one waits on it.
  - **Watch** uses `notify` 8.2.1, without default features (inotify on
    Linux). The lockfile pins `notify-types` to 2.2.0, since 2.3.x is
    under three weeks old.
    - A directory is watched itself, and a file through its parent,
      neither recursively.
    - A file hears only its own entry. Reads (`Access` events) aren't
      changes, as chokidar doesn't report them.
    - Failures are heard as `FS_IO_ERROR`. A watch that can't start is
      heard and refused.
    - Nothing is heard once `close` begins.
- **Tests:**
  - every `service.spec` case, against an in-memory backend;
  - every POSIX `filesystem.spec` and `fsio.spec` case that needs no
    module mock;
  - the `watch.spec` filtering cases, against synthetic `notify` events,
    as dsh's spec drives a mocked chokidar;
  - real-inotify watch cases;
  - Karaka's own:
    - a dropped write leaves no staging;
    - an abort while staging publishes nothing;
    - BOM handling;
    - `file_url` escaping;
    - the per-target locks are released, including after an abort and a
      race;
    - the plugin, including that the kernel refuses a second provider of
      the port.

### Left out

- **Windows** (`win32.ts`, its DACL-preserving replacement, and the
  drive-relative paths). Karaka targets Unix for now. `karaka-fs-local`
  fails to compile elsewhere with a `compile_error!` that says why.
- **Sandboxing.** `sandboxMode` and the `sandboxPolicy` argument of
  writes and edits come with `fs-sandbox`, which is out of scope, as are
  the tools, fs-search, fs-observation-policy and fs-ssh.
- **The `fs/write-intent`, `fs/edit-intent` and `fs/observed` events.**
  These are the observation policy's, so they come with it.
  `FsObservation` is kept for it.
- **Cases that mock Node's modules:**
  - stat and lstat held mid-probe;
  - a descriptor that shrinks, grows or stops being regular after its
    stat;
  - a forged non-errno fault;
  - cancellation between a diff read's chunks.

  Rust can't swap `std::fs` out. The code follows dsh's steps there, and
  the abort checks sit at the same points.
- **Registration and disposal cases.** These are Cordis's; the kernel has
  no unload. The "duplicate service" case is the kernel's refusal of a
  second provider.

### Where it differs from dsh

- **Raw errors are `FsError`s.** Where dsh lets a Node error through (a
  failed rename, a staging directory that exists, a probe's I/O fault),
  here it is `FS_PERMISSION_DENIED` for a permission error and
  `FS_IO_ERROR` otherwise. The message is "cannot `verb` "path": …" and
  the `io::Error` is the source. The I/O text is Rust's, not Node's.
- **A dropped call cleans up.** Dropping a write's future removes its
  staging directory, and dropping any call frees its target's turn. dsh's
  promises can't be dropped.
- **Aborts are checked at points**, before and after each step, not inside
  a syscall as Node's `readFile` and streams can. An abort raised before
  the future is first polled is caught at the first check, which is what
  dsh's "aborted while in flight" cases amount to.
- **Name order is byte order.** dsh sorts a listing with `localeCompare`
  (ICU collation), which differs for case and accents. Rust has no ICU.
- **Paths are UTF-8.** A realpath that isn't UTF-8 fails to resolve with
  `FS_IO_ERROR`, and a listed name that isn't is read lossily. Node reads
  both lossily.
- **The diff limit** refuses only 0, with
  "fs-local: diff_basis_max_bytes must be a positive integer". dsh's other
  refusals are fractional or unsafe numbers, which a `u64` can't be, and
  V8's string-allocation ceiling, which has no Rust counterpart.
- **Test hooks are synchronous closures** (`Internals`), and the Windows
  hooks are left out. dsh's are async functions on `internals`.
- **Watching:**
  - It is `notify`, not chokidar. Notify's watch is active as soon as
    `watch` returns, so there is no `ready` to wait for.
  - Init errors are `FsError`s, not dsh's raw rejection.
  - A missing parent directory is refused by notify; I haven't checked
    what chokidar does there.
- **The seam has no plugin.** Its port is a trait that only a backend can
  provide, as with `SessionPersistence`.
- **On this machine the real-inotify watch cases skip.** This user's
  processes hold every inotify instance the system allows
  (`fs.inotify.max_user_instances`, 128), so `inotify_init` fails with
  `EMFILE` for any new process, even in a fresh user namespace. The cases
  say so and return, as dsh's socket case does where sockets are refused.
  The watch filtering is covered by the synthetic-event unit tests either
  way.

## Agent inbox

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-26:
`core/agent-loop/src/inbox.ts` and the parts of `agent.ts` that use it
(`send`, `followup`, `steer`, `inject`, `cancel`, the pre-step `claim`, and
the turn's end), with `core/agent/src/runtime-types.ts` for the contracts.*

### What is done

- **The event.** `agent/inbox/spliced` is typed
  (`SessionEvent::InboxSpliced`): `{ target, start, removedCount?,
  inserted, outcome? }`, with `target` as `next-turn` or `next-step` and
  `outcome` as `canceled`. Before, it was a passthrough of a known type.
  Typing it is what v4 asks for: its messages are ordinary user messages
  (`session-format-v3-to-v4/src/developer.ts`), and it isn't
  surface-eligible, so a `surfaceOp` on it is refused, as on the other
  lifecycle events.
- **The inbox** is the `inbox` projection of `karaka-session-projection`,
  folded from those events, as in dsh. The loop's plugin now requires the
  projections port, and registers `InboxProjection` at setup.
  - Clients see `{ "next-turn": [...], "next-step": [...] }`.
  - The fold refuses a splice outside its list ("invalid inbox splice"),
    and one that would make an id pending twice ("message "id" is already
    pending"), as "invalid persisted inbox splice at session seq N".
- **The agent** (`karaka-agent`):
  - `steer` and `inject` are new on `Agent`.
  - `followup`, `steer` and `inject` now return a `Result`, as dsh's
    `send` throws. The errors are an id that is already pending, an
    invalid history, or a log that refuses the splice.
  - `Agents::open` returns `OpenError`, which adds an invalid inbox
    history to the session's errors.
- **The loop** (`karaka-agent-loop`):
  - `send` splices at the end of its list. `followup` (next-turn) and
    `steer` (next-step) wake an idle agent; `inject` (next-step) doesn't.
  - Each step claims all of next-step, and a turn's first step also the
    oldest of next-turn, before assembling, as dsh's pre-step does. The
    claimed messages are logged as `user/message`s, in that order, in the
    step's first attempt.
  - A turn goes on while a step leaves next-step non-empty, so steering or
    context that lands during a step gets another one. `max-tokens` sticks
    once a step hits it.
  - The driver runs another turn while anything is pending.
  - A cancel clears both lists durably, next-step first, as `canceled`
    splices; an empty list logs nothing.
  - Waking input sent after a cancel, while the cancelled turn winds down,
    goes to next-turn and runs next (dsh's latched wake). Input that doesn't
    wake waits.
- **Restore.** What is pending is folded from the log, so it survives a
  restore. As in dsh, a restored agent doesn't wake on a non-empty inbox:
  dsh's resume runs setup as maintenance, and only a waking send made
  meanwhile latches a wake. The next followup or steer runs the pending
  input first: its turn claims all of next-step and the oldest of
  next-turn.
- **Tests:**
  - From `agent.spec`, `loop.spec` and `inbox.spec`:
    - an idle inject is staged and runs nothing;
    - a later turn takes it first;
    - an inject during a tool is taken after the result;
    - an idle steer starts a turn;
    - steering during a tool, or during a final answer, runs another step;
    - a failed turn keeps steering until the next wake;
    - a cancel clears both queues durably, and twice adds nothing;
    - an invalid history (out of range, or a duplicate id) is refused with
      dsh's errors;
    - a pending id can't be queued again.
  - Karaka's own:
    - a followup's exact splices;
    - an inject after a cancel waits;
    - a steer after a cancel runs next;
    - the queues survive a restore without waking;
    - the fold's unit tests;
    - the typed event's JSON.

### Where it differs from dsh

- **A history that doesn't fold is refused at `open`**, with dsh's message
  and its cause as the error's source. dsh lets the agent open, and throws
  from the first read of its inbox. Every operation of such an agent would
  fail, so Karaka refuses it up front. The inbox's operations still give
  the same error if they ever meet one.
- **The fold records its failure** in the state (`invalid`, the seq and the
  cause) and folds nothing after it, where dsh's `apply` throws. A
  projection unit here can't fail.
- **A start or count that isn't a non-negative integer is refused when the
  log is read**, as JSON that doesn't fit the type. dsh's fold refuses it
  with its own message.
- **No `agent/inbox/inserted`, `claimed` or `discarded` events.** Karaka
  has no equivalent hook. `replace` and `remove`, the inbox's editing API,
  aren't ported either: nothing calls them yet.
- **No tool-call context.** dsh's tools can return additional context for
  the next step (`tool-calls.ts`, `acceptContext`), which the loop splices
  into next-step. Karaka's `ToolOutput` has no such field.
- **No `agent/pre-step` or `agent/turn-stopping` hook.** The pre-step's
  default decision is the one taken, and a turn stops when a step that
  ended it leaves next-step empty. So a turn whose first claim is empty
  ends without a step even with runtime context to show, where dsh's
  default decision would count the context snapshot as input. In Karaka
  that happens only after a cancel, which ends the turn as aborted anyway.
- **The driver is a task, not synchronous.** In dsh, a steer to an idle
  agent claims before the call returns, so a second steer right after it
  waits for the next step. Here both can land before the first claim and go
  to the same step. dsh's "starts idle steering synchronously" case is
  ported as steering that lands while the first answer streams.
- **`cancel` stops the turn even if the log refuses the clear.** dsh's
  `cancel` throws first.
- **The harness's `events()` leaves out the inbox's splices.** Each turn
  now logs two (the followup and the claim). The older loop tests read the
  turn's own events through it; the inbox tests read the full log.

## Working directory

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-26:
`session/working-directory` (`src/index.ts`, `tests/working-directory.spec.ts`,
and the directory half of `tests/admission.spec.ts`).*

### What is done

- **The crate** `karaka-working-directory`, with `WorkingDirectoryPlugin`.
  It requires the filesystem, the session store and projections, the
  system prompt and the agents, and provides the `WorkingDirectory` port.
  The binary mounts it after fs-local.
- **Config.** `default_directory` must be absolute ("working-directory:
  defaultDirectory must be absolute"). When unset, it is the process's
  directory.
- **The `workingDirectory` projection.** Its initial state is the header's
  `cwd`, or `None`. Each `working-directory/change { cwd }` sets it, and
  clients see the state itself.
- **The context.** `working-directory:current` is required and literal, at
  `ContextOrder::WorkingDirectory` (100). Its text is `Current working
  directory: "<dir>".`, the directory as a JSON string. It is empty for an
  assembly with no agent.
- **The listener.** It is added before every other listener (the new
  `SystemPrompt::on_assemble_first`, dsh's `{ prepend: true }`). It calls
  `ensure`, runs the rest of the chain, then overwrites the context, or puts
  it back first, so a later listener can't drop or change it.
- **`get`, `ensure` and `set`:**
  - `get` reads the projection, or the default.
  - `ensure` checks the directory with the filesystem's `resolve` and
    `stat`. If it is gone, it returns to the header's project or the
    default. A session whose state is still `None` (no project in its
    header) gets the directory recorded.
  - `set` resolves relative to the current directory and takes the
    filesystem's `process_path`.
  - All keep dsh's messages: "working-directory: cd must not be empty" and
    "working-directory: directory does not exist: "path"".
- **Commits.** A commit logs the change, then injects the notice, with
  dsh's two texts, as a `{ kind: "working-directory" }` user message. An
  unchanged directory commits nothing. A notice that can't be queued is
  warned of, and the change stands.
- **Serialization and cancellation.**
  - Each session's operations take turns, first come first served.
  - Each races the caller's signal and the service's stop, and is dropped
    by either, so it commits nothing.
  - `stop` cancels what is pending, waits until nothing runs, and later
    calls are refused with "working-directory service disposed".
- **System prompt.** `PromptError::new` is public, so a listener in another
  crate can fail an assembly.
- **Tests.** Every case of `working-directory.spec` but the two below, and
  the admission case.
  - The admission case runs as a change between two attempts of one
    request, made by a request-error handler. The retried attempt shows the
    new directory, the notice gets its own step, and the turn completes.
  - A real `karaka ask` request now carries the directory in its runtime
    context (`crates/karaka/tests/cli.rs`).

### Deferred

- The admission case's file-policy and approval lines, which need
  `dsh-sandbox-policy` and `dsh-user-approval`.
- The `working_directory` tool, a plugin of its own, and its case. (Ported
  since: see "The working_directory tool".)
- "Refuses an Agent disposed during directory inspection": Karaka's
  agents live as long as the runtime, so there is no fiber to assert active.

### Where it differs from dsh

- **The agent has no `session`.** The service finds the session in the
  store by the agent's id, and refuses an agent with none.
- **The assembly context has no agent.** The listener opens the agent of
  the assembly's scope through `Agents`. A scope is an agent's id.
- **No signal from the assembly.** The listener's `ensure` takes none,
  since Karaka's assembly context carries none.
- **A cancel has no reason.** Karaka's `AbortSignal` carries none, so a
  cancelled operation is "working-directory: cancelled", where dsh rejects
  with the signal's reason.
- **Stopping drops what is pending** rather than waiting for the
  filesystem call under it to return. Either way nothing commits once the
  stop starts. `stop()` stands in for dsh's fiber disposal, since the
  kernel unloads no plugin.
- **Warnings go to a sink**, `with_warnings`, which is stderr by default.
  dsh uses `ctx.logger.warn`. The error in the text is Rust's Display
  ("inbox unavailable"), where dsh's `String(error)` adds "Error: ".
- **A notice's id** is `working-directory-<seq>`, after the change's seq.
  dsh's is random.
- **The projection's state isn't checked as absolute** when read from a
  checkpoint, as dsh's `stateSchema` checks it. A change whose `cwd` isn't
  a string is ignored rather than folded.
- **The admission case**, without dsh's pre-step and `prepareCall` hooks,
  changes the directory between attempts. So the failed attempt's snapshot
  (the project) stays in history, superseded by the next attempt's.
- **Absolute means starting with `/`**, as Karaka targets Unix.

## The working_directory tool

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-26:
`session/tool-working-directory/src/index.ts`, with the tool layer's rules
from `core/tools/src` (`schema.ts`, `json-schema.ts`, `index.ts`).*

### What is done

- **Tools know their caller.** `ToolRun` has `agent:
  Option<Arc<dyn Agent>>`, as dsh's `ToolExecutionInput` has an optional
  `agent`. `ToolRegistry::execute(call, agent)` passes it on; a call made
  outside any agent passes `None`.
  - The loop's driver makes one `Arc<dyn Agent>` handle on its own inner
    state, held as long as the driver runs, and passes a clone to each tool
    call. Nothing inside the agent holds the handle, so there is no cycle,
    and a call's clone is dropped with the call.
  - Existing tools ignore the new field and behave as before.
- **The tool** is the new crate `karaka-tool-working-directory`, registered
  by `WorkingDirectoryToolPlugin`, which requires the tool registry and the
  working-directory service. The binary mounts it after working-directory.
  - It has dsh's name, description and `cd` description. Its parameters are
    what dsh's `defineTool` compiles `{ cd }` to:
    `{"type":"object","properties":{"cd":{"type":"string","description":…}}}`.
    That is an open object, with no `required` and no
    `additionalProperties`, so other keys are ignored.
  - With no `cd` it calls `ensure`; with `cd`, `set`. The result is the
    directory, as dsh's `render` gives it.
  - The error results follow dsh's tool layer, which shows a thrown error
    as `Error: <message>` (`toolErrorResult`):
    - a `cd` that isn't a string, `null` included, is
      `Error: invalid arguments: "cd" must be a string`, the `ToolArgsError`
      of `validateArgs`, which the registry now gives (see "Argument checks
      in the tool registry");
    - a call with no agent is
      `Error: working_directory requires an agent Session`;
    - the service's failures are its own messages after `Error: `.
- **Tests:**
  - the deferred `working-directory.spec` case, without its unregistering;
  - the schema exactly as dsh's;
  - the argument and failure results;
  - the registry passing the agent, and holding it no longer than the call;
  - end to end: a model calls `working_directory` with `cd`. The change is
    logged, the tool's result is the directory, the notice reaches the
    next step's request as a user message after the tool result, and that
    step's runtime context shows the new directory, where the first
    request's showed the project.
  - The `ask` CLI case now expects the tool in its request.

### Where it differs from dsh

- **No unregistering.** dsh's registration is undone when its plugin
  unloads. The kernel unloads no plugin, and the registry has no removal,
  so the tool stays for the runtime's life. The deferred case is ported
  without that part.
- **No signal.** dsh passes the call's signal to `ensure` and `set`. Here
  a cancelled call is dropped. The service's commit has no await in it, so
  a drop can't land between the check and the change.
- **Only `cd` is checked.** Karaka's registry has no schema validation, so
  the tool checks its one argument itself, with dsh's wording. There is no
  output-schema check.
- **The agent is a handle, not the agent the loop registered.** The
  `Arc<dyn Agent>` a tool gets wraps the same agent state as the one
  `Agents::open` gives, but it is another `Arc`. Tools that compare agents
  by identity would need the id.

## The todo_write tool

*Ported from dsh tag `dsh-v0.2.1-rc.2`, 2026-11-26: `todo/tool-todo`
(`src/index.ts`, `src/types.ts`, and the `tool-todo`, `projection`,
`integration` and `loader-composition` specs), with the tool layer's
schema compiler and validator from `core/tools/src`.*

### What is done

- **The crate** `karaka-tool-todo`, with `TodoToolPlugin`. It requires the
  tool registry, the session projections and the session store, and
  registers the `todos` projection and the `todo_write` tool.
- **Config.** `TodoConfig { allow_parallel_in_progress }` has no default,
  so the deployment chooses, as dsh's required config does. The binary sets
  it to `true`, as every dsh bundle does (`bundle/base/cordis.patch.yml`,
  and the web-app presets `standard`, `cordis` and `ptc`).
- **The projection.** `todos` is at state version 2. It is `None` at
  first. A `todo/write` sets the whole list, the next `turn/start` clears it
  (a `turn/end` keeps the finished list in view), and every other event
  leaves it. Clients see the state.
- **The tool:**
  - It has dsh's name, and dsh's description: the head, then the parallel
    or the single clause, then the tail.
  - Its parameters are exactly what dsh's `defineTool` compiles. Each
    `required: true` becomes its parent's `required` list, after
    `properties`. The item keeps `additionalProperties: false`, before
    `properties`. Annotations follow `type`, and `enum` follows them. The
    root stays open.
- **Execution follows dsh's order:**
  1. The schema check, which dsh's registry makes before any typed tool
     runs, and Karaka's registry now makes too (see "Argument checks in the
     tool registry"), with the validator's wording and walk order: an object's
     missing keys, then each declared property, then undeclared keys,
     joined by `; ` after `invalid arguments: `. For example:
     `Error: invalid arguments: missing required property "todos[0].content"; "todos[0].status" must be a string; "todos[0].extra" is not a declared property (additionalProperties: false)`.
     A bad status gives
     `"todos[0].status" must be one of ["pending","in_progress","completed"]`.
  2. `toTodoList`'s rules, with dsh's texts: trimmed non-empty content, no
     duplicate content, and at most one `in_progress` unless parallel work
     is allowed.
  3. The agent check: "todo_write requires an owning agent session".
  4. The append of `todo/write { todos }` to the agent's session, found in
     the store by the agent's id.

  The result is "Updated todo list: N pending, N in progress, N completed."
  Every error is `Error: <message>`.
- **The event.** `todo/write` is in v4's known types, and v4 doesn't check
  its payload, leaving it to its plugin. So it is stored as a passthrough,
  as `working-directory/change` is, with `TodoItem` as its shape. It isn't
  surface-eligible, and adds no message.
- **Tests:**
  - every `tool-todo.spec` and `projection.spec` case but those below;
  - both `integration.spec` cases;
  - the config cases of `loader-composition.spec`, through `TodoConfig`;
  - a loop case: the model calls `todo_write`, the write lands between
    the call's start and its result, the projection holds the list, and
    the next turn's `turn/start` clears it;
  - the schema to the byte, the validator's wording and order, and the list
    rules as unit tests;
  - the `ask` CLI case now expects `todo_write` in its request.

### Left out

- **`presentCall`.** Karaka has no presentation layer.
- **Unregistering when the plugin unloads** (`tool-todo.spec`,
  `projection.spec`). The kernel unloads no plugin.
- **`loader-composition.spec`'s Cordis parts:** the cordis.yml boot, the
  namespace-export shape, and the missing or non-boolean flag, which a
  Rust `bool` field can't be.
- **"Isolates the log from later mutation".** An owned Rust value can't be
  mutated through the log.

### Where it differs from dsh

- **The output schema isn't checked,** and no structured `value` is returned,
  only the rendered text, which is all Karaka's `ToolOutput` carries.
- **A session the store doesn't hold** for the calling agent is
  `todo_write: no session "id"`. dsh's agent always carries its session.
- **A `todo/write` whose `todos` doesn't read as a list** leaves the
  projection unchanged. dsh folds whatever the event holds; storage
  doesn't check it in either.

## User questions

`karaka-user-questions` ports dsh's
`packages/interaction/user-questions`: `types.ts`, `projection.ts`,
`timed-wait.ts` and `index.ts`. The model-facing tool and the binary's
answerer are in "The ask_user_question tool".

### What is done

- **The types**, in dsh's camelCase JSON, with absent optionals left out:
  questions, options, the plan-review intent, answer batches, pending and
  settled questions, the projection's view, and the timed result
  (`{pending: true, callId}` or the batch). The late reply's source is
  `{kind: "user-question-reply", callId, outcome: "answered"}`.
- **`ask`**, with dsh's order and texts:
  1. ASK_ABORTED for a signal that already fired;
  2. EMPTY_QUESTIONS;
  3. CALLER_NOT_LIVE;
  4. both BAD_INTENT checks;
  5. the answerer chain.

  A failure in the service's terms passes through. Any other becomes
  ASK_ABORTED, with it as the cause, when the signal has fired, and
  passes through otherwise.
- **The answerer chain**, dsh's `user-questions/request` waterfall:
  - A `QuestionAnswerer` gets the request and an `AnswerNext`, and answers
    or runs the rest.
  - An answerer is global, or scoped to one agent by its session id, as
    the system prompt's listeners are. An agent's request runs the global
    ones and its own, in registration order; a request with no agent runs
    only the global ones.
  - The end of the chain fails with NO_PROVIDER.
  - The cancel is `karaka-fs`'s `AbortSignal`. The agent seam's
    `Cancellation` needs a `CancelCause`, which a question's signal
    doesn't have, so the crate depends on `karaka-fs` for it.
- **`ask_timed`** and `TimedQuestionWait`:
  - BAD_TIMEOUT is for 0 or more than 2,147,483,647 ms. The window is a
    `u64`, so dsh's non-integer and negative cases can't be written.
  - DUPLICATE_WAIT is per (agent, call).
  - The chain gets the wait's own signal and `wait {callId, timed: true}`.
  - An answerer's ASK_TIMED_OUT, or the window closing with no claim,
    gives the pending result. With no answerer the window is waited out.
  - The turn's signal, or `close`, gives ASK_ABORTED.
  - The wait is closed and forgotten however the ask ends, including when
    its future is dropped.
- **`attach_wait`** is a plain method returning a `Stream` of one
  `{remainingMs}` frame. While a claim is held the host doesn't count the
  window down; when the last claim leaves, the countdown resumes toward the
  original deadline.
- **The `userQuestions` projection**, version 2, with dsh's rules for
  timed headers, open and continued calls, settling, dropping, PTC
  sub-calls and late replies. Events before the inherited count are
  skipped. The restored state is strict, refuses duplicate or empty call
  ids ("callIds must be unique"), and requires at least one question.
  `TIMED_WAIT_PARAMETER`, `is_timed_ask_user_question_schema` and
  `questions_of` are public, for the tool.
- **`answer`**:
  - CALLER_NOT_LIVE first.
  - A call that isn't continued gives `false`.
  - REPLY_QUEUED when the service has a reply queued, or the durable inbox
    holds one, read from the `inbox` projection's view.
  - BAD_ANSWER unless the batch names each question exactly once.
  - The reply's text is dsh's JSON in dsh's key order:
    `{kind: "answer_to_pending_question", tool: "ask_user_question",
    callId, questions, answers}`. It is steered into the agent.
  - A refused steer releases the reservation, so the reply can be sent
    again.
- **The queued-reply bookkeeping**, from dsh's listeners:
  - A claim notes its turn, or reserves a reply restored with the inbox.
  - A discard releases the reply.
  - The reply's `user/message` releases it.
  - A `turn/end` releases what that turn claimed.
- **The inbox signals.** `karaka-agent` has a new port, `InboxHooks`, with
  an `InboxListener` trait. The loop provides it beside
  `RequestErrorHooks`, now bundled with it in `LoopHooks` for
  `AgentLoop::new`.
  - `claimed(agent, message, turn)` fires for each message a step takes,
    next-step first, after the claim is logged and after `turn/start`. Its
    agent is the driver's handle.
  - `discarded(agent, message)` fires for each message a cancel's clear
    drops, next-step first.
  - Both fire just after the inbox mutation, once the agent's lock is
    released. dsh fires them inside it.
  - `inserted` has no listener here, so it isn't ported.
- **The agent's identity.** `Agent::instance()` and `Agents::get(id)` are
  new. The loop's agent gives the address of its shared core, so the
  tool-call handle and `Agents::open`'s handle compare equal, and a stale
  agent reusing a live id doesn't.
- **The plugin** provides `UserQuestions` and registers the projection. It
  requires the session store, the session projections, `Agents` and
  `InboxHooks`.
- **Tests:**
  - all 16 `projection.spec` cases;
  - all 6 `timed-wait.spec` cases, on Tokio's paused clock, plus one for a
    single end;
  - `user-questions.spec` but what is listed below;
  - Karaka cases: scoped answerers, `attach_wait` and `answer` from a
    stale agent, and a run through the real loop. In that run a stand-in
    timed tool asks, nobody answers in the window, a late answer is steered
    in, and the next turn admits and settles it.
  - two loop cases: the inbox hooks hear claims and discards, and `get`
    finds live agents.

### Left out

- **DELEGATED_CALLER.** Karaka has no child agents, so every live agent is
  a root and the check isn't made. The code constant is kept for
  answerers. dsh's "rejects a live runtime-owned agent" case isn't ported.
- **The typert wire:**
  - the transported-error restore and its tests ("restores a transported
    provider rejection", "restores a transported UserQuestionError");
  - the namesake and non-`Error` rejection cases;
  - `@Remote`.
- **"Answers nothing when the composition carries no Session
  projections".** The plugin requires them.
- **HMR disposal.** The kernel has no teardown, so dsh's disposal is
  `UserQuestions::close`. A consumed registration can't be removed twice.
- **The timer-count checks** of the timed-wait and askTimed specs. Tokio
  has no counterpart; a wait's single end covers them.
- **The seeded header with `tools: "{{tools}}"`** in projection.spec.
  Karaka's typed header refuses it when it is read.

### Where it differs from dsh

- **Errors.** dsh's `UserQuestionError` and any other rejection are
  `QuestionError::Question` and `QuestionError::Other` here.
- **A parent cancel has no reason.** The signal is cause-less, so an ask
  ended by the turn's cancel is ASK_ABORTED with no cause, where dsh's
  cause is the turn's reason.
- **Claim release timing.** A claim is released when its stream is next
  read or dropped after its signal fires. dsh releases it on the abort
  event itself.
- **Bookkeeping keys.** Queued replies are kept by session id, where dsh's
  `WeakMap` is keyed by the session object. Waits are kept by agent
  instance and call.
- **The reply's message id** is `user-question-reply-{callId}-{len}`,
  after the session's length. dsh's is random.
- **`AskUserQuestionItem` accepts `intent` when restored.** dsh's restore
  schema leaves it out, but the fold never records one.

## Argument checks in the tool registry

dsh's validator, `tools/src/json-schema.ts`, is now `karaka-tools`'
`json_schema.rs`, and the registry runs it before every checked tool, as
dsh's `defineTool` does.

### What is done

- **The whole enforced subset.** `check_schema`
  (`assertSupportedJsonSchema`) and `check_object_schema`
  (`assertObjectJsonSchema`) accept and refuse exactly what dsh's do, with
  its texts, and report every violation in dsh's walk order. The subset
  covers:
  - any JSON root, and annotation-only nodes;
  - one scalar `type`;
  - `properties`, `required` and a boolean `additionalProperties` on
    objects;
  - `items` on arrays;
  - type-correct scalar `enum` and `const`;
  - exact-one `oneOf` with at least two branches.

  Any other keyword is refused, not ignored.
- **The validator.** `validate` (`validateJsonSchemaValue`) has dsh's
  wording. Its order is an object's missing required keys, then each
  declared property in declaration order, then its undeclared keys when it
  is closed. An empty path names the root `arguments` and its properties
  bare, as `validateArgs` does. `integer` follows `Number.isInteger`, so
  `1.0` is one. Enum and const compare numbers by value, as `===` does.
- **The registry:**
  - `register` parses a checked tool's parameters and checks them against
    the subset, refusing the tool otherwise: `tool "x": unsupported JSON
    schema: …`, or `tool "x" parameters are not JSON: …`. dsh's
    `defineTool` refuses such a tool when it is defined.
  - `execute` checks the arguments after the object check and before the
    tool, giving
    `Error: invalid arguments: <violations joined by "; ">`.
- **The escape hatch.** dsh validates only tools made with `defineTool`. A
  raw `ToolDefinition`, such as an MCP tool, goes unchecked, and its
  parameters can be any JSON Schema. Karaka's `Tool` trait has
  `registry_checks_arguments()`, which defaults to `true`. A tool returns
  `false` to have its schema sent as it is and its arguments left
  unchecked.
- **The tools' own checks are gone.** `todo_write` loses `schema.rs`, and
  `working_directory` loses its `cd` check. Their tests, which go through
  the registry, are unchanged and pass. `current_time`'s
  `{"type":"object","properties":{}}` is in the subset.
- **Tests:**
  - `json-schema.spec`, where a case fits plain JSON;
  - the `validateArgs` cases of `tools.spec`;
  - the two `defineTool validation` result cases;
  - a raw tool's unchecked arguments, and a checked tool refused at
    registration.

### Left out

- **What JSON can't hold.** dsh's checks for `undefined`, `NaN`,
  `Infinity`, `-0`, sparse or decorated arrays, forged or other-realm
  prototypes, proxies, getters, symbols, cycles, `Date` and `Map` have
  nothing to check in a `serde_json::Value`. Their cases aren't ported.
- **The 5,000-deep `oneOf` cases.** dsh walks with explicit stacks. Here
  the walk recurses as deep as the schema, which a tool's author writes,
  not the model.
- **The structured error.** dsh puts `{ name: "ToolArgsError", code:
  "INVALID_ARGS" }` on the result. Karaka's results carry text only; see
  that open end.

### Where it differs from dsh

- **A raw tool still gets an object.** The registry refuses arguments
  that aren't a JSON object for every tool. dsh hands a raw tool whatever
  parsed, and MCP's adapter falls back to `{}`.
- **The schema is checked when the tool is registered,** not when it is
  defined. Rust tools have no `defineTool`.

## The ask_user_question tool

`karaka-tool-ask-user` ports dsh's `packages/interaction/tool-ask-user`
(`index.ts` and `timed.ts`). The binary mounts it, with an answerer that
asks on the terminal.

### What is done

- **The config.** `AskUserConfig { mode, timeout }` defaults to the legacy
  tool and 120 seconds. `timeout` is -1 or 1 to 2,147,483 seconds, and the
  timed tool checks it when it is made, with dsh's `validateTimeout` text.
- **Both tools.** They have dsh's descriptions and its `pendingNotice`.
  Their parameters are byte for byte what dsh's `defineTool` compiles:
  - `type`, then the annotations, then `additionalProperties`, then
    `properties`, then `required`;
  - the root is open;
  - the timed tool adds `timeout`, described with its default filled in.
- **Timed execution**, in dsh's order:
  1. The registry's argument check. `1.5` gives `"timeout" must be an
     integer`.
  2. `validateTimeout`.
  3. `validateQuestionIds`.
  4. With a window, `ask_timed`, which needs an agent: "timed questions
     require a live agent". A pending result is `{pending, callId,
     message}`.
  5. With -1, `ask` with `wait {callId}`, not timed, and the agent when
     there is one.
- **Legacy execution** is `ask`, with the agent when there is one and no
  wait.
- **Results.** A result is the JSON text of the value, as dsh's `render`
  gives it. A failure is `Error: <message>`, as dsh's tool layer gives a
  thrown error. That includes the service's errors, such as `Error: no
  user-questions answerer accepted the request`.
- **The plugin**, `AskUserPlugin`, requires the tool registry and
  `UserQuestions`.
- **The binary mounts the legacy tool.** dsh's only bundles that mount
  `tool-ask-user` are the web-app presets (`cordis.patch.yml`,
  `standard.patch.yml`, `ptc.patch.yml`), and they give it no config. The
  CLI app takes its composition from them. So the late-reply path isn't
  needed on the terminal, and isn't wired (see open ends).
- **The terminal answerer** (`karaka/src/questions.rs`) writes each
  question to stderr, so stdout stays the answer:
  - its place when there are several, `[header]`, the question, the
    detail, the numbered options with their descriptions, and how to
    answer.

  It reads one line per question:
  - a number picks an option;
  - for a multi-select question, numbers separated by commas pick each,
    in order, once;
  - any other line, including a number that names no option, is `custom`;
  - an empty line skips the question.

  At the end of stdin it fails with `ASK_ABORTED`, and the model reads
  that as the tool's error. `UserQuestionError::aborted` is now public for
  it.
- **Stdin has one reader.** `Lines` reads on a thread of its own, and
  only when asked for a line. `chat` asks for its next message only while
  the agent is idle, and a question asks only during a turn, so while a
  question is open the next lines answer it. Nothing is read ahead, so a
  piped stdin splits the same way, and `printf '1\n' | karaka ask "…"`
  answers with option 1. A line read for a caller that stopped waiting is
  kept for the next one. The thread isn't the runtime's, so an exit never
  waits on a read.
- **Tests:**
  - `tool-ask-user.spec`, but for what is listed below, with the schema
    compared to the byte;
  - the terminal answerer's rendering and parsing, and `Lines`, as unit
    tests;
  - three CLI cases: chat routes the line after a question to it and the
    next line to the chat, `ask` answers from piped stdin, and the end of
    stdin aborts the question;
  - the `ask` CLI case expects the new tool in its request, first, in
    the registry's order.

### Left out

- **"passes the tool abort signal".** A Karaka tool has no signal; its
  future is dropped instead (see open ends).
- **The DELEGATED_CALLER case.** There are no child agents.
- **Unregistering when the plugin unloads.**
- **The structured `error.info`** (`UserQuestionError` and its code). A
  Karaka result is text only. The text is checked instead.

### Where it differs from dsh

- **An option's undeclared keys are dropped** on their way to the service.
  dsh copies options as they are, and the service's option type here has
  only `label` and `description`.
- **The CLI prints a step's text on a line of its own**, so an `ask` whose
  model asked a question prints a blank line before the answer. That is
  the printer's behaviour after any tool call.

## User approval

`karaka-user-approval` ports dsh's `packages/interaction/user-approval`
(`types.ts` and `index.ts`). The `tools/pre-execute` gate that asks it is
"Approvals, step B".

### What is done

- **The types:**
  - `ApprovalOutcome`: `allowed-once`, `rejected`, `cancelled` and
    `unavailable`.
  - `ApprovalRequestId`.
  - `ApprovalPolicy`: `ask` or `never`. A string becomes one through
    `FromStr` or serde, with dsh's `approval policy must be one of "ask"
    or "never"`.
  - `ApprovalRequest`: the agent, tool name, call id, reason, display
    reason and signal.
  - The three events' shapes: `ApprovalAsked`, `ApprovalDecided` and
    `ApprovalPolicyChange`, the last with an optional `source:
    "delegation"`.
- **The events stay passthroughs.** The session crate already lists
  `approval/asked`, `approval/decided` and `approval/policy` among v4's
  known types, and keeps every plugin type it doesn't model as a
  passthrough, as `todo/write` and `working-directory/change` are. So the
  service writes them through serde structs, in dsh's key order, with no
  surface op.
- **`request`**, in dsh's order:
  1. Refuse outside an open turn, with dsh's message, before anything is
     logged.
  2. Log `approval/asked` `{id, toolName, callId?, reason?}`.
     `displayReason` goes to the answerers and is never logged.
  3. Decide: an aborted signal gives `cancelled`; then `never` gives
     `rejected`, before any answerer; then the chain, raced against the
     signal.
  4. Log `approval/decided` `{id, outcome}`.
- **The answerer chain** is dsh's `approval/request` waterfall:
  - `ApprovalAnswerer::answer(request, next)` answers or hands on.
  - Answerers are global, or scoped to one session id, in registration
    order, as `karaka-user-questions` does them.
  - The end of the chain is `unavailable`.
  - An answerer that returns an error, panics in its future, or panics
    before returning one gives `unavailable`. dsh contains a throw,
    synchronous or not, the same way.
  - dsh also turns a value outside the vocabulary into `unavailable`. A
    Rust answerer can't return one, because `ApprovalOutcome` is a closed
    enum.
- **The cancel** is `karaka-fs`'s `AbortSignal`, the type
  `karaka-user-questions` uses. A fired signal wins the race (`biased`,
  signal first), and the answerer's future is dropped, so its late answer
  has nowhere to go. A tool call has no signal to hand on (see the open
  end).
- **Policy:**
  - `set_approval_policy(session, policy)` appends `approval/policy`.
  - The effective policy is the last override, else the config default,
    `ask`.
  - `set_policy(agent, policy)` does nothing if the policy is unchanged.
    Otherwise it appends the event and injects dsh's notice: `The approval
    policy changed from "…" to "…" (changed by the user).`, with source
    `{kind: "user-approval"}`.
- **A projection instead of a log scan.** dsh scans the log backwards on
  every read, both for whether a turn is open and for the override. Here
  a host-only projection, `ApprovalStateProjection` (key `approval`),
  folds both, so neither a request nor the context line copies the log.
- **The runtime context**: `approval:policy` at a new
  `ContextOrder::ApprovalPolicy`, 115, with dsh's exact ASK and NEVER
  sentences. An assembly for no agent, or for an agent with no session,
  gets an empty string. Like dsh's, it is optional runtime context,
  neither literal nor required.
- **The plugin**, `ApprovalPlugin::new(ApprovalConfig { policy })`,
  provides `ApprovalService`. It requires the session store, the session
  projections and the system prompt.
- **Tests:**
  - `approval.spec`, but for what is listed below;
  - a restored session keeps its override;
  - working-directory's deferred approval half of `admission.spec`: the
    policy switches from `never` to `ask` between two attempts of one
    request, and the retried request shows `Approval policy: ask.` exactly
    when optional context is on, and never the `never` sentence.

### Left out

- **The two observer-throw cases.** A Karaka `SessionListener` can't fail.
- **"propagates an append failure".** A passthrough always fits the log,
  so a test can't make that append fail. The service does propagate a
  `LogError`.
- **The rogue-value case.** The enum is closed.
- **HMR disposal** of an answerer and of the context. The kernel unloads
  nothing; a removed registration stands in for the answerer case.

### Where it differs from dsh

- **The request id** is `approval-{seq}`, after the session's length.
  dsh's is a random UUID. It is still fresh per request in a session.
- **The notice's message id** is `user-approval-{seq}`. dsh's is random.
- **No session for the agent** is an error, `approval: no session "id"`.
  dsh's agent always carries its session.
- **A dropped request.** If the future of `request` is dropped
  mid-question, `approval/asked` is logged with no `approval/decided`. In
  dsh the signal ends it as `cancelled`. This waits on tool calls getting
  a signal.

## Approvals, step B: the tools/pre-execute gate

dsh's `tools/pre-execute` waterfall, its `ask` resolution (`serviceAsk`),
and the gate's place in `prepareExecution` (`core/tools/src/index.ts`)
are now `karaka-tools`' `gate.rs`. The binary mounts user-approval, with a
terminal approver and two options.

### What is done

- **The decisions:** `PreToolDecision::{Allow, Deny { reason }, Cancel,
  Ask { reason, display_reason }}`. `DisplayReason` now lives in
  `karaka-tools`, and `karaka-user-approval` re-exports it.
- **The chain.** `ToolRegistry::on_pre_execute(scope, listener)` takes a
  `PreExecuteListener`, whose `decide(call, next)` decides or hands on.
  - A listener is global, or scoped to one session id, as the other
    registry ports scope theirs. A call with no agent runs only the global
    listeners.
  - The end of the chain allows.
  - A listener that fails gives `Error: <message>`, and the tool doesn't
    run.
  - A registration can be removed.
- **dsh's order** (`prepareExecution`, then dispatch):
  1. Parse the arguments: empty is `{}`, and text that isn't JSON stays a
     string, as dsh's loop hands it on.
  2. Run the gate.
  3. Resolve `ask`.
  4. `Cancel` gives `Error: tool call aborted before dispatch`, and `Deny`
     gives `Error: <reason>`.
  5. Then the unknown-name check, the object check and the schema check,
     in that order.
  6. Then the tool.

  So the gate sees every call that reaches the registry, an unknown
  name's and unfit arguments' too. This moves the argument check behind
  the gate; it used to come first.
- **`ask`** goes through `ToolApproval`, a small trait in `karaka-tools`.
  `karaka-user-approval` implements it for `ApprovalService`, and its
  plugin installs it with `ToolRegistry::set_approval`. The reasons are
  dsh's:
  - no seam: the ask's own reason, else `tool "x" requires approval (not
    yet supported)`;
  - no agent: `tool "x" requires approval, but the call has no agent to
    route it through`, without asking;
  - `rejected`: `the user rejected tool "x"`;
  - `cancelled`: `approval for tool "x" was cancelled`;
  - `unavailable`: `tool "x" requires approval, but no approval channel is
    available`;
  - an approval that fails, such as one outside an open turn: `Error:
    <message>`, as dsh's catch gives a thrown error.
- **The binary:**
  - It mounts `ApprovalPlugin`, whose context line now appears in every
    request.
  - `TerminalApprover` shares `questions.rs`'s one stdin reader. On stderr
    it shows `Allow tool "x"?`, the reason (the display reason's English
    if there is one), and `Allow it once? [y/N]`. `y` or `yes` allows
    once; anything else, an empty line included, rejects; the end of
    stdin cancels.
  - `--ask-before <tool>` (repeatable) adds a global pre-execute listener
    that asks before each call to those tools, with reason `karaka was
    started with --ask-before <tool>`.
  - `--approval-policy ask|never` sets the default policy.
  - Options come before the question, `--` ends them, and `--name=value`
    works too. A bad policy prints dsh's message and the usage, and exits
    with 2.
  - dsh's CLI has no equivalent flags. It sets approval through its
    config, `user-approval`'s `policy`, and permission presets, so the
    names follow the config key.
- **Tests:**
  - tools.spec's pre-execute and "ask routing through ctx.approval" cases,
    with a stand-in seam in `karaka-tools`;
  - three more through the real service in `karaka-user-approval`: a
    granted ask with its audit pair, `never` and no answerer, and outside
    an open turn;
  - the approver's rendering and parsing;
  - CLI cases: `--ask-before` with `y`, with an empty line and with EOF,
    the `never` policy rejecting without a prompt, chat routing the line
    after an approval to it, and a bad policy;
  - the deepseek `ask` body now expects the approval line.

### Left out

- **Tool guards** (`ToolGuard`), which run after the chain and can only
  deny. See open ends.
- **The signal checks.** dsh checks the caller's signal before the
  gate, after it, and before dispatch, and "cancellation overtakes the
  approval" gives the before-dispatch result. A Karaka call has no signal;
  dropping its future is the cancel, and nothing after the drop runs.
- **The deny `info`.** Results are text only.
- **The rogue-outcome backstop.** The outcome enum is closed.
- **The PTC collapse** that ends a call before the gate. There is no
  `run_code` yet.

### Where it differs from dsh

- **The tool is looked up when the call starts.** dsh looks it up at
  dispatch, after the gate, so a tool registered while the gate waits
  would run there. The unknown-name error still comes after the gate.
- **An empty chain skips the gate.** It would allow anyway.
- **Approval requires the tool registry.** The kernel has no optional
  port, so `ApprovalPlugin` requires `ToolRegistry` to install itself as
  the seam. dsh's registry takes `ctx.approval` when one is mounted.

## Skills, step A: the registry

`karaka-skill` ports dsh's `packages/skill/skill` (`index.ts`). The
filesystem provider and the `skill` tool are steps B and C. Its API is
shaped for them: the provider trait, the control's `invalidate` and
signal, `snapshot` with `complete`, lookups by `cwd` and scope, and
`render_skill_content`.

### What is done

- **The types**, with dsh's camelCase JSON where they serialize:
  `SkillSummary`, `SkillCandidate`, `SkillDefinition`,
  `SkillRegistration`, `SkillInvocationPolicy`, `SkillResourceBase`
  (`directory`, `url`, `opaque`), `SkillCatalogSnapshot`,
  `SkillProviderObservation` and `SkillLookupOptions`.
  - The source is a string, with dsh's buckets as constants in `source`.
  - `Invocable` gives `is_model_invocable` and `is_user_invocable` on
    summaries, candidates and definitions.
  - `is_skill_name` is dsh's `^[a-z0-9]+(?:-[a-z0-9]+)*$`, checked
    without a regex.
  - `BUNDLED_SKILL_RANK` is 600, and runtime skills rank 250.
  - `render_skill_content` and `escape_text` produce dsh's output byte
    for byte.
- **The message source.** dsh declares `skill-invocation` on dsh-llm, not
  `skill`: `{kind: "skill-invocation", name, form: "instructions"}`.
  `skill_invocation_source(name)` builds it as a `UserSource::Other`, as
  the other ports build theirs.
- **The registry:**
  - `register_provider(scope, create)` hands `create` a
    `SkillProviderControl`. Its `invalidate` works only while that exact
    registration is live, and its `signal` fires when the registration is
    refused or removed. `runtime` is reserved, and a provider name is
    unique per layer, with dsh's two messages.
  - `register(scope, skill)` adds a runtime skill. A bad name or an empty
    description is refused with dsh's text. A duplicate in the same layer
    is warned of and gets a registration that removes nothing.
  - Every change bumps the revision, drops the cache, and calls the
    `on_change` listeners (dsh's `skills/change`). A panicking listener is
    contained and warned of.
  - `list`, `snapshot` and `get` take `SkillLookupOptions { cwd, signal,
    scope }`. Providers get the same options.
- **dsh's merge rules.** Within a layer, runtime skills come first in name
  order, then providers in registration order. The lowest rank wins, then
  the earliest registration, then the provider's own order; a lower
  duplicate is warned of. Across layers, the scope's entry replaces the
  global one whatever its rank.
- **A failed provider** is skipped with dsh's warning, and the catalog is
  incomplete and uncached. A candidate that breaks the contract (bad name,
  empty description, non-finite rank, another provider's name) fails the
  read with dsh's text.
- **`get`:**
  - `None` for an invalid name or an unknown skill.
  - Cancellation is rechecked after the catalog, even a cached one, and
    the load is raced against the signal.
  - A load failure is `SkillError::Load` with the provider's message.
  - The loaded definition is re-validated. One whose name changed gives
    `None`, and invalidates only if its exact registration is still live.
- **The cache** is keyed by `(cwd, scope, revision)` and holds at most
  `collect_cache_max_entries`, 128 by default and at least 1, oldest out
  first. A read whose revision changed while it ran tries once more, and
  then gives its result uncached. A provider's incomplete observation is
  listed and loadable but never cached.
- **The plugin**, `SkillsPlugin`, provides `SkillRegistry`. It requires
  nothing.
- **Tests:** 35. They cover `skill.spec`'s cases, but for what is listed
  below, plus the name rule, the source, `escape_text`, the
  duplicate-name warning and the plugin.

### Left out

- **The type checks.** Candidates, definitions, invocation policies and
  provider observations can't be the wrong type in Rust, so most of
  dsh's validation and its "malformed" cases have nothing to check. What a
  typed value can still get wrong is checked and tested.
- **A factory that throws, or a failing Cordis effect.** A factory here
  can't fail, and there are no effects.
- **A hostile thrown value or abort reason.** A Rust error always
  renders, and a Karaka signal has no reason. An abort is
  `SkillError::Aborted`, "This operation was aborted", the web default.
- **A rejecting async change listener.** Listeners are synchronous.
- **Scope chains.** dsh's scope can have a parent (an agent inherits its
  preset's layer), and a recompose re-parents it. Karaka's scope is a
  session with no parent, so a view is the global layer plus that one.
  This waits on presets (see open ends).
- **HMR disposal.** It is a registration's `remove` here.

### Where it differs from dsh

- **Warnings are kept, not logged.** There is no logger, so the registry
  keeps its last 256 warnings for `warnings()`. A provider failure's text
  is `Error: <message>`, as dsh's `String(error)` gives for an `Error`.
- **Registration takes the scope as an argument.** dsh files it by the
  calling context's scope.
- **A provider that panics** isn't contained, unlike a failing one: a
  panic is a bug.
- **Runtime skill bodies** are cloned when loaded. dsh hands back the
  registered object itself.

## Skills, step B: skill-filesystem

`karaka-skill-filesystem` ports dsh's `packages/skill/skill-filesystem`
(`index.ts`). It is a crate of its own, not a module of `karaka-skill`, for
two reasons. dsh keeps it a package apart, and the registry stays free of
the filesystem seam and the YAML parser.

### What is done

- **The roots, ranks and sources are dsh's:**
  - the project's `.dsh/skills` (100, `project-dsh`) and `.agents/skills`
    (200, `project-agents`), from the nearest directory up from the
    lookup's `cwd` holding `.git`, else the `cwd` itself;
  - each custom directory (300, `custom`);
  - `~/.dsh/skills` (400, `user-dsh`), with its `.system` skipped, and
    `~/.agents/skills` (500, `user-agents`);
  - the bundled root (600, `bundled`).

  `include_default_roots: false` drops the project and user roots and the
  environment's bundled root. The homes come from the config, then
  `$DSH_HOME` and `$DSH_AGENTS_HOME` (blank counts as unset), then
  `~/.dsh` and `~/.agents`, with `~` expanded. dsh's environment names are
  kept.
- **Discovery:**
  - A root's entries are listed through the filesystem seam. A directory
    is a bundle, `<name>/SKILL.md`, with that directory as its resource
    base. A `.md` file is a flat skill, with the root as its base.
  - A candidate's `path` is the file's real path (`process_path`), and its
    base is the path as listed, so a linked skill keeps its link's root.
  - A missing root is empty. Any other failure fails the provider's
    listing, which the registry skips as incomplete.
- **Reading** follows dsh's filesystem path:
  - resolve, stat, then read;
  - absent, or not a regular file, is `None`;
  - a file that isn't text is `None`, with dsh's warning;
  - anything else is an error;
  - the lookup's signal reaches `stat` and `read_text`.
- **Frontmatter**, exactly as dsh splits it:
  - a first line of `---`, YAML, and a closing `---` line, `\r\n` or
    `\n`;
  - YAML that isn't a mapping counts as missing;
  - the body is trimmed.

  The YAML parser is `yaml-rust2` (=0.13.0, a YAML 1.2 parser, as dsh's
  `yaml` is), turned into JSON with a mapping's keys as strings.
- **Validation** has dsh's warning texts: invalid YAML, missing
  frontmatter, `frontmatter requires name and description`, an invalid
  name, and invalid invocation frontmatter.
  - `disable-model-invocation` and `user-invocable` take dsh's spellings:
    a boolean, `1`/`0`, and `true`/`yes`/`on`/`false`/`no`/`off` in any
    case.
  - The legacy keys are refused.
  - `whenToUse` and a `metadata` mapping are read.
  - The invocation errors carry dsh's `Error:` or `TypeError:` name, as
    dsh's `String(error)` gives them.
- **Watching:**
  - Each root is watched through the filesystem seam: the root and each
    of its directories, or, while it is missing, its nearest existing
    ancestor.
  - Every change re-plans the root's watches and invalidates the catalogs,
    coalesced into one invalidation per burst.
  - A watch failure is warned of (`skill-filesystem: watcher for … failed:
    …`), and the root is watched again.
  - A watch that won't start is warned of (`skill-filesystem: failed to
    watch …: …`) and makes the listing incomplete, so it isn't cached and
    is tried again.
  - Project roots are held least-recently-used, at most
    `watch_max_projects` (128). An evicted project's watches close and
    the catalogs are invalidated.
  - The registration's end, or `dispose`, closes everything. Later events
    and observations do nothing.
- **`observe_host_mutation(path)`** invalidates at once when the path may
  be a skill file under a held root. dsh calls it on `fs/observed` after
  a model's write or edit.
- **Warnings go through the registry.** `SkillProviderControl` gains
  `warn(message)`, which keeps the message among the registry's warnings,
  since there is no logger. This is Karaka's own addition: dsh's providers
  log through their context.
- **The plugin**, `SkillFilesystemPlugin`, checks the config, then
  registers the provider globally. It requires the skill registry and the
  filesystem.
- **Tests:** 21 integration and 2 unit tests.
  - dsh's `TestFileSystem` is `Fake`, over the local filesystem, with
    injected failures and a scripted watch, so the watcher cases run
    without inotify.
  - One case watches the real filesystem, and skips where the system has
    no inotify instances left, as it does here.

### Left out

- **Chokidar's tunables:** polling, the write-stability threshold, the
  poll interval and symlink following. The seam's watch has none of them.
  A watch here follows the link to a linked skill directory, since it
  watches the listed target's real path.
- **Event filtering.** A Karaka watch says only that something changed, so
  any change to a watched directory invalidates, where dsh ignores
  non-skill files.
- **The trusted bundled root.** dsh reads it with Node's `fs`, past
  `ctx.fs`. Here every read goes through the seam.
- **dsh's native path** (Node's `fs` when no `ctx.fs` is mounted), and
  its symlink warning. Karaka always has the seam.
- **`fs/observed`,** which waits on the filesystem observation policy (see
  open ends).
- **Per-preset mounting.** Play This Life mounts the provider inside each
  preset, with `includeDefaultRoots: false`, `customSkillDirs: []` and
  guide SKILL.md files. Presets don't exist yet, so the plugin registers
  globally. `FileSystemSkillProvider` can be registered with a session
  scope by hand.
- **Spec cases:** the Cordis metadata case; the no-filesystem variant of
  the linked-skills case; the native read failure; and the watcher spec's
  Chokidar options, event filtering, close failures and disposal races.

### Where it differs from dsh

- **Entries sort by bytes**, as the seam lists them, where dsh uses
  `localeCompare`. See the listing-order open end.
- **The YAML parser's error text** differs from the `yaml` package's.
  The warning's prefix is dsh's.
- **A missing root's ancestor** is watched for its direct entries. dsh
  polls the next path down with `watchFile`.

## Skills, step C: the skill tool

`karaka-tool-skill` ports dsh's `packages/skill/tool-skill` (`index.ts`).
It gives the model three things, all looked up as the calling agent sees
the registry, from its working directory and with its session as the
scope:

- the `skill` tool, which loads one skill's full instructions;
- a catalog of the model-invocable skills, added to a step's messages;
- `/name` invocations, which load a skill a person names in a prompt.

The last two are listeners of dsh's `agent/pre-step` hook, which Karaka
lacked, so this step ports that hook first.

### The pre-step hook

`karaka-agent` gains `PreStepHooks`, a registry port like
`RequestErrorHooks` and `InboxHooks`, and the loop provides it. (dsh: the
`agent/pre-step` waterfall, `agent/src/runtime-types.ts` and the loop's
`preStep` in `agent-loop/src/agent.ts`.)

- Before each step, after the step claims its input and its prompt is
  assembled, the loop proposes a `PreStep`: the agent, the claimed
  messages, the turn, the step and the turn's cancel switch.
- Each listener gets the proposal and a `PreStepNext`, usually runs the
  rest of the chain first, and changes what it answered. The end of the
  chain enters with the claimed messages.
- Listeners are global or scoped to one session, and run in the order
  they were added, for the runtime's life.
- `PreStepDecision::Reject` ends the turn as `blocked`, with no step. A
  listener that fails ends the turn as an error, or as aborted if the
  turn was cancelled meanwhile. A panic ends it as an error too.
- The loop stops waiting for the chain the moment the turn is cancelled.

### The tool

- **Its name, description and parameters are dsh's,** as `defineTool`
  compiles them: one required string, `name`.
- **A call runs dsh's steps in order:**
  1. a name that isn't a skill name is `invalid skill name "X"`;
  2. the lookup's `cwd` is the agent's working directory (`ensure`), and
     its scope is the agent; a call with no agent looks up with neither;
  3. a name the list doesn't hold is `skill "X" is unknown or no longer
     available`;
  4. a listed skill models may not invoke is `skill "X" is not available
     for model invocation`, before its body is loaded;
  5. the body is loaded, and checked again: gone is "unknown", and
     model-disabled is "not available for model invocation".
- **The result is the skill's `<skill_content>` block,** rendered by
  `render_skill_content`, as dsh's `render` does. It goes back to the
  model as the tool's result, and stays in the history like any other
  result.
- An error is `Error: <message>`, as dsh's tool layer shows a thrown
  error.

### The catalog

The catalog is a user message, not a system-prompt section, as in dsh.
Before each step the catalog listener:

1. runs the rest of the chain, and passes a reject through;
2. takes a snapshot of the registry for the agent; while any provider's
   discovery is incomplete, it changes nothing, so the last good catalog
   stands;
3. makes the entries: each model-invocable skill's name, and its
   description with whitespace runs folded to one space, trimmed, and cut
   to `catalog_description_max_length` (500) with `...`;
4. reads the session's history, newest first, for readable `skill-catalog`
   messages: whether any was ever published, and the entries of the
   newest one still on the surface;
5. compares them, as dsh does:
   - the visible catalog matches: a matching catalog already among the
     step's messages is dropped;
   - a catalog among the step's messages matches: it is kept;
   - nothing was ever published and there are no entries: a stale
     catalog among the step's messages is dropped, and nothing is added;
   - otherwise a catalog is published, the first one or, after that, an
     update, which replaces a stale one among the step's messages or is
     added after them.

- **The texts are dsh's:**
  - the first catalog's `<system-reminder>` with its `<available_skills>`
    block;
  - the update's "The available skill catalog changed." with its two
    availability lines;
  - the empty update's tombstone lines.

  Each entry line is ``- `name`: description``, with the description
  escaped for the frame.
- **The source is dsh's:** `{kind: "skill-catalog", form: "catalog",
  entries}`, with `update: true` on a replacement. The entries are what
  identify a catalog, never its prose.
- **A readable catalog** has entries that are an array of objects, each
  with a non-empty string name and a string description. Anything else
  with the `skill-catalog` kind isn't a catalog, so a malformed seed can't
  fail the step.
- A catalog hidden by compaction is published again, as an update.

### Invocations

The invocation listener:

1. runs the rest of the chain, and passes a reject through;
2. scans the claimed messages whose source is `user`, text blocks only,
   for dsh's `SKILL_GESTURE`: a `/`, at the start or after whitespace, a
   skill name, then whitespace or the end;
3. keeps each name once, in the order first seen;
4. loads each name. A skill people may invoke joins the step as a user
   message with dsh's `skill-invocation` source (`{kind, name, form:
   "instructions"}`) and its `<skill_content>` block as the text. An
   unknown name, or a skill people may not invoke, stays plain prose.

The invocation listener is registered before the catalog listener, as in
dsh. So it extends the list the catalog listener gave back, and an invoked
skill comes after the catalog and every other message the hook added.

The `/` is matched by hand. Whitespace is JavaScript's `\s`, which counts
U+FEFF and not U+0085, where Rust's `char::is_whitespace` is the other way
round. The catalog's whitespace folding uses the same rule.

### The plugin

- `ToolSkillPlugin` checks the config. A description cap below 3 fails
  the start with `tool-skill: catalogDescriptionMaxLength must be an integer
  greater than or equal to 3`.
- It registers the tool, then the invocation listener, then the catalog
  listener, all globally.
- It requires the tool registry, the skill registry, the working
  directory, the pre-step hooks and the session store.

### The binary

`ask` and `chat` mount `SkillsPlugin`, `SkillFilesystemPlugin` and
`ToolSkillPlugin`, as dsh's base bundle mounts `skill`, `skill-filesystem`
and `tool-skill` (`bundle/base/cordis.patch.yml`).

- **The default roots are on,** with no config, as in dsh. A skill under
  the project's `.dsh/skills` or `.agents/skills`, or the user's homes,
  is in the catalog. `DSH_HOME`, `DSH_AGENTS_HOME` and
  `DSH_BUNDLED_SKILL_DIR` move the homes and add a bundled root.
- **Watching:**
  - `chat` watches the roots, dsh's default, so a skill added during a
    chat reaches its next step.
  - `ask` doesn't, since one question has no next step.
  - A watch that won't start leaves the catalog incomplete, and so leaves
    it out, as in dsh. On this machine, whose inotify instances are used
    up, `chat` should therefore show no catalog. This hasn't been tried
    live.
- **The usage text** explains skills and the three environment
  variables.
- **The CLI tests** point the three variables at a directory that doesn't
  exist, so no test reads the real `~/.dsh` or `~/.agents`. The `ask`
  request's tools now include `skill`.
- A new CLI case runs `ask "/demo please"` in a temp project with
  `.agents/skills/demo`. The request is then the question, the catalog,
  the invoked skill, and the runtime context, in that order.

### Tests

- 29 integration tests, 2 unit tests, 2 loop tests for the pre-step hook,
  and 1 CLI case.
- The integration tests run on a real runtime: sessions, projections, the
  system prompt, tools, models, the loop, the local filesystem, the
  working directory, the skills, the filesystem provider over temp homes,
  and this plugin.
- dsh's `fireStep` and `proposeStep` become `PreStepHooks::run`, with what
  enters appended to the session for `fireStep`.
- Two cases go through the loop with a scripted model:
  - the model reads the catalog and loads a skill with the tool;
  - a person invokes one with `/demo`.

### Left out

- **Tool visibility.** dsh publishes the catalog only while the calling
  agent resolves this plugin's own tool, so a restricted agent, or one
  with a scoped tool named `skill`, gets no catalog. Karaka's tools have
  no per-agent restriction or scoping yet, and a tool is never replaced,
  so the tool is always visible and the catalog always published. The
  two spec cases wait on per-agent tools. (Closed in "Presets, step 1":
  the catalog is now gated, and both cases are ported.)
- **The abort signal.** dsh passes the step's signal to `ensure` and to
  every registry lookup, and throws once it fires. A pre-step has a
  cancel switch, and the loop drops the chain on a cancel, so the lookups
  get no signal. The tool's calls have none either (see open ends). The
  "forwards the step abort signal" case is skipped.
- **The tool's output schema.** dsh's tool returns a structured value,
  checks it against an output schema, and renders it. Karaka's tools
  return text, so the rendered text is the result, and dsh's
  `INVALID_TOOL_OUTPUT` for an unknown resource-base kind can't arise: a
  resource base is a Rust enum. That case is skipped.
- **`presentCall`** (`Load skill <name>`), with the rest of the
  presentation layer.
- **Dispose.** The kernel unloads no plugin, so the tool and listeners
  stay.
- **dsh's missing-event error** (`skill catalog cannot read seq …`): a
  Karaka session's events have no holes.

### Where it differs from dsh

- **Catalogs are compared by their entries,** not by sha256 digests of
  them. The result is the same.
- **The history is scanned each step,** newest first, over a copy of the
  session's events, as dsh's `eventAt` loop scans it.
- **Message ids** are `skill-catalog-<n>` and `skill-invocation-<name>-<n>`,
  with `n` the session's length, where dsh's `createUserMessage` makes
  random ids.
- **Runtime context.** dsh's end of the pre-step chain adds the
  runtime-context snapshot to the step's messages. Karaka's loop logs it
  with each attempt, after the step's messages. So the order in a request
  is the same: the claimed messages, the catalog, an invoked skill, and
  then the runtime context. But a listener never sees the snapshot.
- **No `startsRequestSeries`** on the decision. It waits on compaction.
- **Cutting a description.** dsh's `slice` counts UTF-16 units and can
  split a surrogate pair. Here lengths are counted in UTF-16 units too,
  but a character that would be split is dropped whole.

## Presets, step 1: the scope chain

This step gives every per-agent registry one shared notion of scope, so a
registration can belong to an agent preset as well as to one session.
It also ports scoped tools and restrictions to the tool registry. The
preset registry itself is step 2. (dsh: `packages/core/scope`,
`src/index.ts` and `store.ts`; the scoped half of `core/tools`.)

### The chain

A new crate, `karaka-scope`, holds the shared types. It depends on
`karaka-session` alone, for `SessionId`, so every registry crate can use
it. `karaka-system-prompt` now reaches `karaka-session` through it.

- **`ScopeKey`** is `Preset(PresetId)` or `Session(SessionId)`. A
  registration takes `Option<&ScopeKey>`, where `None` means global.
  `PresetId` is new.
- **`ScopeChain { preset, session }`** is what a lookup sees.
  - `farthest_first()` gives preset, then session; `nearest_first()` gives
    the reverse; `nearest()` is the viewer's own scope.
  - `admits(scope)` says whether a registration filed under `scope` is
    seen: a global one always, a scoped one when its key is on the chain.
  - A preset's id and a session's never match each other.
- **`ScopedLayers<L>`** is dsh's `ScopedLayers`:
  - the global layer always exists;
  - a scoped layer is made by its first registration, never by a read;
  - `chain_layers(chain)` gives the layers that exist, farthest first;
  - `peek(key)` reads one scope's own layer and nothing else;
  - `prune` forgets an empty layer.

  The system prompt and the tool registry keep their layers in it. The
  skill registry kept its own map, keyed by `ScopeKey` now.
- **`Agent::scope()`** gives the agent's chain. The default is the
  session alone. The loop's agent answers from `Inner::scope()`, which
  the loop's prompt assembly and pre-step hook use too, so there is one
  source when step 2 fills in the preset.

dsh's chain can be any length, and a parent can be moved while a session
is still blank. Karaka's is fixed at three levels: global, then preset,
then session. A child agent will join its parent's preset, as dsh's
`composeFrom` does, so three levels still cover it.

### The registries

Each one keeps its rules, now across the chain:

- **The system prompt.** Its own `Scope(String)` type is gone, and
  `AssembleContext` holds `chain: ScopeChain`.
  - Sections, contexts and variables merge from the global layer, then
    the chain's layers, farthest first, so the nearest scope has the last
    word on a name. dsh's `Map.set` keeps a name's first place, and the
    merge does too.
  - Suppression holds if any layer on the chain suppresses.
  - Tool sources come from every layer on the chain.
  - Listeners run if the chain admits them.
  - The working-directory and approval contexts read the session from
    `context.chain.session`.
- **The user-questions and approval answerers.** A request runs the
  answerers its agent's chain admits. A request with no agent runs only
  the global ones.
- **The `tools/pre-execute` listeners and the pre-step hooks** work the
  same way. `PreStepHooks::is_empty_for` takes a chain.
- **The skill registry.** `SkillLookupOptions::scope` is a `ScopeChain`.
  - A read merges the global layer, then the preset's, then the
    session's, and the nearest layer's entry of a name wins outright,
    whatever the ranks, as dsh's does.
  - The cache is keyed by `(cwd, chain, revision)`.

**Listener order.** In dsh, scoped listeners run through Cordis's
filtered dispatch (`scopeTarget`): every listener the dispatch key
admits, global or on an ancestor scope, in registration order. Here the
admitted listeners keep the order they were added, whatever their
scopes. `on_assemble_first` still puts a listener at the front.

### Scoped tools

`ToolRegistry` keeps a `ScopedLayers` of tool layers. Each layer has its
tools in registration order, names unique within the layer, and its
restrictions. (dsh: `ToolLayer` and `view`.)

- **Registering.** `register_in(scope, tool)` files a tool in a scope;
  `register(tool)` is global.
  - A second tool of a name in one layer is refused. The scoped error is
    dsh's `tool "x" is already registered in this scope`.
  - The global error now gives dsh's advice in Karaka's terms: `(for a
    per-agent variant, register it in that agent's scope instead)`. dsh's
    says to register through `agent.ctx`.
- **The view** (`view`), worked out per lookup in one pass over the
  chain:
  1. What the viewer inherits: the global tools, then each scope on the
     chain except its own, farthest first, a nearer tool shadowing a
     farther one of its name.
  2. Every scope's restrictions on the chain, its own included, mask
     inherited names, each intersecting the others.
  3. The viewer's own scope's tools come last. They shadow an inherited
     name and sit outside every restriction.
- **`restrict(viewer, ToolRestriction { allow, deny })`** files a
  restriction in the viewer's nearest scope. It returns a
  `RestrictionRegistration` whose `remove` lifts it.
  - It checks the names against what that scope inherits through the
    chain.
  - The errors are dsh's texts: a chain with no scope, a restriction with
    neither list, and unknown names, with "known global tools" sorted by
    UTF-16 units, or `(none)`.
  - A restriction applies to tools registered after it.
  - A preset's restriction reaches every session in the preset.
- **Lookups.** `schemas_for(chain)` gives the schemas a viewer sees, and
  `schemas()` is the global view. `get(name, chain)` gives the tool a
  viewer would call.
- **The system prompt's tool source** gives each assembly its agent's
  schemas, and every name the agent knows, restricted ones included. A
  configured tool order may still name a masked tool, as dsh's
  `wireSchemas` gives `knownNames`.
- **`execute`** resolves the tool and the gate's listeners through the
  caller's chain. A tool the caller doesn't see is `Error: unknown tool
  "x"`, as in dsh.

### The skill tool's visibility gating

`tool-skill` now publishes the catalog only while the agent's view
resolves to the very `skill` tool the plugin registered, compared by
pointer, as dsh's `ctx.tools.get(name, agent) === skillTool`.

- A restricted agent gets no catalog.
- An agent with a scoped tool named `skill` gets no catalog.
- An agent that had a catalog gets the empty replacement.

Its lookups, the tool's and the listeners', use the agent's chain.

### Tests

- **New tests:**
  - 4 in `karaka-scope`;
  - 12 scoped-tool cases in `karaka-tools/tests/scoped.rs`;
  - 1 each for a preset's prompt sections and variables, skill layer,
    question answerers and pre-step listeners;
  - 2 for the skill tool's visibility gating;
  - 1 loop case, where a request lists and runs the tools its agent sees.
- **Preset coverage.** Each preset case also checks that a chain naming
  another preset, a session alone, and a session named like the preset
  see none of it.
- **Call sites** in the existing tests now pass `ScopeKey`s and chains.
- **Ported dsh cases:**
  - `scope.spec.ts`: listener routing by key, and an ancestor-tagged
    listener admitted for a descendant but never the reverse;
  - `store.spec.ts`: eager global state, reads that make no layer, and
    merged shadows;
  - `scoped.spec.ts`: registration, shadowing, duplicates, the five
    `restrict()` cases, the three inherited-layer cases, and the scoped
    pre-execute listener;
  - `tool-skill.spec.ts`: its two visibility cases.
- **Skipped dsh cases:**
  - `scope.spec.ts`: Cordis contexts, fibers and disposal; carriers and
    base filters; `{ global: true }`; cycle checks and rebinding. A
    fixed chain has no parent links.
  - `store.spec.ts`: `NamedEntries` and `AnonymousEntries` live iteration
    and idempotent undo; effect labels; notification rollback. There are
    no Cordis effects.
  - `scoped.spec.ts`: the synchronous `tools/result` observer type,
    guards, argument snapshots and final-outcome notification, none of
    them ported. Also skipped: disposing a scope, since tools are never
    removed, and compiling a readonly filter, since a Rust restriction is
    moved into the registry.

### Left out

- **Presets themselves:** the registry, binding an agent's chain to its
  session's `agentPreset`, and mounting a preset's plugins into its scope.
  That is step 2.
- **`RequestErrorHooks` and `InboxHooks`** stay global only, as they
  were.
- **Tool guards, `presentAs` and `tools/result`,** with the rest of dsh's
  tool runtime that isn't ported.
- **Removing a tool,** which waits on teardown, as before.

### Where it differs from dsh

- **`restrict` takes the viewer's chain,** where dsh takes the calling
  scope. A Karaka scope doesn't know its parent, so what a session
  inherits depends on its preset, which only its chain names.
- **The restrict errors keep dsh's words verbatim,** `tools.restrict()`
  and `(agent.ctx)` included, though Karaka has no such method or
  context.
- **The tool view is worked out on every lookup.** dsh's is too, from its
  live maps. Here it clones the `Arc`s of every tool along the chain under
  the read lock.

## Presets, step 2: the registry

`karaka-agent-presets` ports dsh's `packages/preset/agent-preset-registry`
(`index.ts`, `mount.ts`, `session.ts`, `definition.ts`, `preset.ts`,
`types.ts`) and folds in `packages/preset/agent-preset`, the row that
declares a preset. With it, each agent's scope chain names its session's
preset, in the one place step 1 left for it.

### A preset is compiled in

- `PresetDefinition { id, name, description, order, plugins }`, where each
  plugin is a `Box<dyn PresetPlugin>`. dsh's definition is a YAML row of
  Cordis entries, loaded into a registry-owned scope at run time.
- **A `PresetPlugin`** has a `name`, an `id` (its name by default, as a
  diagnostic shows it), the host ports it `requires`, and an async `setup`.
  - The setup runs against a `PresetContext`. It can `get` the ports the
    plugin listed, and it knows the preset's `ScopeKey::Preset(id)`, which
    the plugin files every registration under.
  - It can't `provide` a port. **That rules out by construction what dsh's
    mount audits after the fact:** `leakedServices`, a preset publishing a
    process-global service (`Preset services require isolate realms: …`).
- **`AgentPresetsPlugin`** sets every preset up when the runtime starts.
  - It requires the union of its presets' plugins' ports, so the kernel's
    existing ordering starts their providers first.
  - A port nobody provides fails the start. In dsh, a row waiting for a
    missing service stays mounted, and the preset reads as broken (`…:
    waiting for X`) until the service appears, re-audited on every read.
    Here the kernel knows the whole plugin list up front, so neither
    "pending" nor that re-audit exists.

### Startup

- **Definition mistakes fail the start,** with dsh's texts: an empty id
  gives `Preset id must not be empty`; a repeated id gives `Duplicate
  agent preset: x`. dsh's `register` throws these to the declaring row and
  leaves the other presets standing. A compiled-in definition is a
  programming mistake, so the runtime doesn't start.
- **Each preset's plugins are set up in order.**
  - A plugin whose setup fails breaks its preset. The reason has one line
    per failed plugin, `id (name): message`, as dsh's audit writes it, and
    the lines are joined by newlines.
  - The preset's other plugins are still set up, as dsh's tree mounts
    every row, and every other preset stands.
  - A broken preset stays in the roster with its reason, and no session
    can run it.
  - dsh renders an aggregate error's members beneath its line. A Rust
    error has no such members, so the line is the error's text.
- **What a broken preset leaves behind.** dsh disposes a broken preset's
  scope, which takes back what its rows registered. Karaka has no teardown.
  What a broken preset's plugins registered before failing stays under its
  scope, where no chain reaches it, since no agent can run a broken
  preset. Anything a plugin registered globally stays live. It's recorded
  in open ends.
- **dsh's warning** `agent preset <id>: <reason>` has no logger to go to.
  The reason stays in the roster.

### The registry

`AgentPresets` is the port, dsh's `ctx.agentPresets`.

- **`default_id()`** is the config's `default`, which is required. dsh's
  `selectedDefault`, the user's default, is more than UI state: new sessions
  use it over the deployment's. It's edited through a settings service,
  which Karaka lacks, so it is deferred (open ends).
- **`list()`** gives every preset, broken ones included, by `order` then
  id. A preset with no order sorts as infinity, so two such presets fall
  through to the id, as dsh's NaN does. Ids compare by bytes, where dsh
  uses `localeCompare`.
- **`roster()`** gives the rows with `isDefault`, dsh's `list` remote, in
  dsh's JSON.
- **`resolve(id?)`** gives `{ id, broken? }` only, as dsh's does, or
  `agent-preset/not-found`.
- **`usable(id?)`** is dsh's `retain`, without the revision it leases. It
  gives `agent-preset/not-found` or `agent-preset/invalid`.
- **The errors** are `PresetError`, with dsh's texts, codes and details:
  - `Unknown agent preset: x`, with `{ agentPreset, available }`, where
    `available` lists the ids in registration order;
  - the reason, with `{ agentPreset, reason }`;
  - `This session has already started`, with `{ sessionId, agentPreset }`.
- **Not ported**, all Cordis-only:
  - revisions and generations, `retire` and `collect`;
  - rebinding a live tree (`bind` and `recompose`'s `rebind`);
  - `acquireScope`'s lease;
  - `readDocument`'s YAML dump of the rows;
  - `compositionInventory` and `inspectCompositions`, which read a Loader
    tree;
  - `serviceFor`, which reads a service a preset's isolate realm holds.

  A Karaka preset is set up once and never changes, so there is nothing to
  revise, lease, rebind or collect. Its plugins are Rust values, not
  entries to dump or inventory, and they can't provide services, so there
  is nothing for `serviceFor` to find.

### Sessions

- **The header already has `agent_preset`.** The JSONL format reads and
  writes it as `agentPreset`.
- **`agent-preset/selected` `{ agentPreset }`** is logged as a passthrough
  event.
- **The `agentPreset` projection** starts from the header, takes the latest
  selection, and is client-visible as its state, as dsh's `wire.view` is.
- **`select(session, id)`** follows dsh's order:
  1. `agent-preset/locked` once a turn has started (any `turn/start`,
     dsh's `turnBoundary`);
  2. nothing logged when the preset is usable and already recorded;
  3. otherwise `not-found` or `invalid`;
  4. then the event.

  Selections run one at a time, under one lock, where dsh chains them per
  agent.
- **The default on creation.** A session the loop creates names the
  default preset in its header, when the roster has it, as dsh's session
  controller writes the resolved preset into a new session's header.

### Binding

`karaka-agent` gains `AgentComposition`, a port the loop provides empty,
and the `AgentComposer` trait. The registry sets itself as the composer.
dsh's analogue is the `setup` callback an agent is created with, where the
session controller calls `agentPresets.mount`.

- **`prepare(header)`.** The loop's `Agents::open` creates a missing
  session with `SessionStore::open_or_create_with`, passing the fresh header
  through the composer, which names the default.
- **`check(session)`.** Before anything runs on the session, the composer
  checks it can run its preset: the one recorded, or the default when none
  is.
  - An unknown or broken preset refuses the open with
    `OpenError::Compose`, carrying dsh's code, message and details.
  - A session naming no preset while the default is missing refuses too,
    as dsh's `resolve` throws.
- **`preset(session)`.** `Inner::scope()` reads the composer each time, so
  a selection takes effect at once: the next request lists the new
  preset's tools and sections. dsh rebinds the agent's scope
  (`recompose`).
- `composeFrom`, a child agent joining its parent's preset, waits on child
  agents (open ends).

### Tests

- **13 integration tests** on a real runtime: sessions, projections, system
  prompt, tools, models, the loop, and the registry. dsh's `contribute`
  fixture row is a preset plugin registering one scoped tool and one
  scoped section.
- **They cover:**
  - each preset's tools and sections reaching only its agents, and the
    loop writing the default into a new header;
  - end to end, two presets and two sessions whose requests each list
    only their own preset's tool and section;
  - a broken preset's failure lines, its refusal with `invalid` and its
    details, its row in the roster, and its scoped leftovers unreachable;
  - an unknown preset's refusal with `not-found` and its details;
  - a missing default;
  - a duplicate or empty id, and a missing port, failing the start;
  - selection while blank, a locked started session, and the chain
    following the selection;
  - failed selections leaving the session selectable;
  - no event for an already recorded preset, the header counting as
    recorded;
  - the default running for a session recording none, until it is
    selected;
  - the list order, the roster JSON and `resolve`'s shape;
  - the projection, from `session.spec.ts`.
- **Skipped dsh tests:**
  - every revision, lease and rebind case;
  - `composeFrom` (child agents);
  - the Loader and Cordis cases: isolated and leaked services, a Host
    provider still activating, a row waiting for a service, the
    inventory, the YAML document, `entryListProblem`, and `mount.spec.ts`
    but its failure lines;
  - the settings cases (`selectedDefault`, `modeSelectionEnabled`, the
    Settings pages);
  - the `tools/change` observer case, since there is no such event.

  The crate's test file names each one.
- **`agent-preset/tests/skills.spec.ts`** tests the creator skills,
  templates and display resources dsh ships with its preset package.
  Karaka ships none, so none of it applies.

### Where it differs from dsh

- **A definition mistake fails the start,** rather than its row.
- **A missing port fails the start,** rather than leaving the preset
  broken until the port appears.
- **Ids sort by bytes,** where dsh uses `localeCompare`.
- **The chain follows the projection** on every read, where dsh rebinds a
  scope.
- **The default is written into the header** only when the roster has it.
  Otherwise the session is created with no preset and refused, where dsh's
  controller fails before creating it.

## Presets, step 3: persona, tool policy and the binary

This step adds three preset plugins and lets the binary read presets
from a file.

### Persona

`karaka-persona` ports dsh's `packages/preset/persona` (`src/index.ts`).
`Persona { prefix, suffix, complete, include_runtime_context }` is a
`PresetPlugin` with dsh's defaults (`Persona::new(prefix)`: an empty
suffix, not complete, runtime context kept).

- **Sections.** `apply(prompt, scope)` registers the
  `deployment:persona-prefix` and `deployment:persona-suffix` sections at
  `SectionOrder::DeploymentPersonaPrefix` and `DeploymentPersonaSuffix`,
  in the scope. They shadow the deployment persona for the agents whose
  chain holds it.
- **The options:**
  - `complete` marks the prefix as the complete section, so it alone is
    the prompt, after every listener.
  - An empty suffix, the default, shadows the deployment's suffix away.
  - `include_runtime_context: false` suppresses optional runtime context
    for the scope.
- **The texts are templates.** Karaka's system prompt already interpolates
  strictly, so a `{{name}}` resolves at render, and an unknown one fails
  the render, as in dsh.
- **A global mount fails loud,** as dsh's does. `apply(prompt, None)`
  collides with the system prompt's own registration of the deployment
  persona: `prompt section "deployment:persona-prefix" is already
  registered …`. As a preset plugin, it always registers in its preset's
  scope.
- **`guides`.** dsh's persona has no `guides` field, so Play This Life's is
  its own wrapper's. It isn't ported, and is recorded in open ends.

### The tool policy

`karaka-tool-policy` ports Karaka's own `@karaka-ai/agent/tool-policy`
(`karaka/mcp-application/src/tool-policy.ts`) as `ToolPolicy { mode,
allow, deny }`.

- **Its lists become one `restrict`** on the preset's chain. `deny` wins
  over `allow`, as `karaka-tools`' restriction already has dsh's deny.
  An omitted list stays omitted, and with neither list nothing is filed.
- **The names are checked when the preset is set up.** A name no global
  tool has breaks the preset, with `restrict`'s error as its line. The
  binary's presets therefore go last, after every plugin that registers a
  tool. `current_time`, which `chat` used to register after the start, is
  now a plugin (`CurrentTimePlugin`), so a policy can name it.
- **Only mode `native` is ported.** Karaka's `ptc` mode, and taking
  application tools out of the lists (`karakaApplicationTools`,
  `registerPolicy`), wait on the MCP client (open ends). Its
  `Presentation.apply` has nothing to do in native mode.

### Skills in a preset

`karaka-skill-filesystem` gains `SkillFilesystemPresetPlugin`. It
registers a `FileSystemSkillProvider` in the preset's skill layer, as a
preset mounts dsh's `skill-filesystem` row, so only that preset's agents
see its skills.

### The binary

- **`KARAKA_PRESETS=<file>`** is a YAML list of preset rows: `id`, `name`,
  `description`, `order`, and `plugins`. That is the config of dsh's
  `agent-preset` row, as Play This Life declares its presets. It is
  parsed with yaml-rust2, `=0.13.0`, the parser skill frontmatter already
  uses.
- **A plugin row** has a `name`, a `config`, and an optional `id` for
  diagnostics. The name is short or the package's:
  - `persona` or `@deepseek-ai/dsh-persona`, with `prefix`, `suffix`,
    `complete` and `includeRuntimeContext`;
  - `tool-policy` or `@karaka-ai/agent/tool-policy`, with `mode`, `allow`
    and `deny`;
  - `skill-filesystem` or `@deepseek-ai/dsh-skill-filesystem`, with
    `includeDefaultRoots`, `customSkillDirs` and `watch`. A relative
    directory is read from the file's own directory. `watch` defaults to
    the command's (on for `chat`, off for `ask`).
- **Mistakes fail the start** with a message that says where: an unknown
  plugin, an unknown key, a wrong type, a missing `prefix`, `mode: ptc`,
  an empty list, and so on.
- **`KARAKA_PRESET=<id>`** is the default preset. I chose it over a
  `default:` key in the file, so the file stays a plain list of rows, as
  Play This Life's are. Without it, the file's first preset is the
  default. An id the file doesn't have fails the start.
- **`--preset <id>`** selects a preset for the session after its agent
  opens and before its first turn, through `AgentPresets::select`, so a
  started session is refused with dsh's `This session has already
  started`. Without `KARAKA_PRESETS` it fails, as dsh's session
  controller refuses a named preset with no roster.
- **The presets own skill discovery.** With `KARAKA_PRESETS`, the global
  `skill-filesystem` isn't mounted, as dsh's web bundle disables the host
  row when presets own local discovery. Skills come from presets'
  `skill-filesystem` rows. The `skill` tool stays global, so a policy
  names it like any other tool.
- **Without `KARAKA_PRESETS`,** the plugins are as before, with
  `current_time` now registered by a plugin.
- `loop_plugins` returns a `Result`, and the binary's options are now
  `Options { approvals, preset }`.

### Tests

- **9 persona cases** from `persona.spec.ts`.
- **2 tool-policy cases** on a real runtime:
  - the lists restrict each preset's inherited tools: an omitted list,
    `allow`, `deny`, and `deny` winning;
  - an unknown name breaks the preset with `restrict`'s line.
- **2 unit tests of the presets file,** for a file that parses and for
  each mistake's message.
- **1 unit test of `--preset`.**
- **2 CLI cases:**
  - two presets with different personas and allow lists, one with its own
    skill. The request bodies show each session's own system prompt, tool
    list, and only the scout's skill catalog. The second session picks
    its preset with `--preset`.
  - preset mistakes failing before any call: an unknown plugin, an
    unknown `KARAKA_PRESET`, `--preset` without presets, and an unknown
    `--preset`.
- **Skipped from `persona.spec.ts`:**
  - "restores the shadowed default when its fiber unloads", and the
    disposal halves of two other cases: the kernel unloads nothing;
  - "keeps runtime context by default when apply bypasses schema
    defaults": a Rust `Persona` has no schema to bypass.

### Where it differs from dsh

- **Presets come from a file of rows the binary knows,** three plugins
  of them, not from Cordis rows naming any package.
- **The default is `KARAKA_PRESET`, or the file's first,** where dsh
  requires `default`.
- **A tool policy's names are checked at startup** against the global
  tools. Karaka's original takes application tools out first.

## MCP client, step A: protocol and connection

`karaka-mcp-client` ports the protocol half of dsh's
`packages/mcp/mcp-client` (`connection.ts`, `transport.ts`), and the
behaviour dsh gets from `@modelcontextprotocol/client` 2.2.0, which it
builds on. Tool definitions, the plugin, the server's prompt section and
resources, and the binary are step B.

### The MCP layer: hand-rolled

I wrote the client by hand: JSON-RPC 2.0 over newline-delimited stdio and
over Streamable HTTP. It reuses reqwest, the HTTP client the providers use,
and `karaka-sse`, the providers' SSE parser. I chose it over the `rmcp`
crate for three reasons:

- **What dsh observably does is the TypeScript SDK's, not just MCP's.** The
  connection opens with a `server/discover` probe (`versionNegotiation:
  { mode: 'auto' }`). On stdio that probe runs on a disposable twin
  process, reaped before the real one starts. Whether the server reads
  as 2025-era or modern follows the SDK's own rules: any JSON-RPC error is
  2025-era; on stdio a close or a timeout is too; on HTTP a close or a
  timeout fails the connection; 401, 403 and 5xx fail it with fixed
  texts. dsh's supervisor tests turn on those rules and texts.
  - `rmcp` negotiates and handshakes its own way, and owns its transports
    and their child processes. Matching dsh would mean working around it
    rather than through it.
  - A hand-rolled client keeps every step visible: the probe, its
    classification, the handshake, timeouts and `notifications/cancelled`,
    `ping`, the close sequence, and the error texts.
- **No new crates.** `libc`, for the stdio close's SIGTERM, is already in
  the tree through tokio. `rmcp` would bring its macro crate, `schemars`
  and its transport stack. I didn't evaluate a pinned `rmcp` release,
  since there is no network here to fetch one.
- **The seam step B and Karaka's application catalog need is small.** A
  `Transport` trait, and a factory the supervisor calls once per attempt.
  `mcp-application` builds its own HTTP transport with per-request
  headers, and it plugs in there.

### What is ported

- **The SDK's constants** (`protocol.rs`):
  - `LATEST_PROTOCOL_VERSION` is 2025-11-25, and `SUPPORTED_PROTOCOL_VERSIONS`
    are the five 2025-era revisions, in order;
  - the modern revision is 2026-07-28;
  - the 60 s request timeout, and the 10 MiB stdio buffer;
  - the JSON-RPC codes, the `_meta` envelope keys, and dsh's client info,
    `dsh-mcp-client` 0.0.1.
- **`McpError`** keeps a server's error message exactly as the server
  wrote it, as the SDK's `ProtocolError` does: no `MCP error -32601:`
  prefix. `display_with_name()` gives JavaScript's `String(error)`, `Name:
  message`, which is what dsh logs.
- **The client** (`client.rs`), one connection:
  - **The probe.** `server/discover`, with id `server-discover-probe-N` and
    the envelope. On stdio it runs on the transport's `sibling()` twin;
    anything else probes in place, dropping every inbound message but the
    probe's answer.
  - **Classification.**
    - A result offering 2026-07-28 with capabilities is modern.
    - Any JSON-RPC error, a misshapen result, or another 4xx is legacy.
    - 401, 403 and 5xx fail with the SDK's texts, and a network error
      fails with `Version negotiation probe failed: …`.
    - A close or a timeout is legacy on stdio. On HTTP it fails, with
      `Connection closed during the version negotiation probe` or
      `Version negotiation probe timed out after Nms`.
  - **The 2025-era handshake.** `initialize`, id 0, offering 2025-11-25. A
    reply outside the five 2025-era revisions fails with `Server's
    protocol version is not supported: …`. Then come capabilities,
    serverInfo and instructions, `set_protocol_version`, and
    `notifications/initialized`.
  - **The modern era.** The connection adopts the discover result: no
    `initialize`, the envelope on every message, and only the era's
    methods (`Method '…' is not supported by the negotiated protocol
    version …`). Tool changes come through `subscriptions/listen` (id
    `listen:0`). A missing ack is reported as `subscriptions/listen ack
    timed out`, and doesn't fail the connection.
  - **Requests.**
    - Ids are numbers from 0.
    - A timeout fails with `Request timed out`; a cancel through a
      `karaka-fs` `AbortSignal` fails with `AbortError: This operation was
      aborted`. Both are the SDK's `REQUEST_TIMEOUT`, and both send
      `notifications/cancelled` with the SDK's reason, except for
      `initialize`, and except on a modern HTTP connection.
    - A close fails what is pending with `Connection closed`; a request
      after it fails with `Not connected`.
  - **`tools/list`.** One page for a cursor, or every page up to 64, and
    none for a server without `tools`.
  - **What the server sends unasked.**
    - `ping` gets `{}` (2025 era only), and any other request
      `-32601 Method not found`. On a modern stdio connection an inbound
      request is dropped and reported.
    - `notifications/tools/list_changed` calls the owner back only when the
      server declares `tools.listChanged`, as the SDK registers its handler.
  - **`shutdown()`** is dsh's `closeGeneration` with `waitForClose`. A
    started transport has to report its close within 5 s
    (`GENERATION_CLOSE_TIMEOUT_MS`). For one never started, a close that
    succeeds is enough.
- **stdio** (`stdio.rs`):
  - **Spawning.** The command and args run directly, with no shell, in
    `cwd` when given. The environment is dsh's `scrubbedParentEnv`: this
    process's, minus names matching `KEY|PASSWORD|SECRET|TOKEN` in any case
    and every `DSH_*`, plus the spec's `env`. stderr is inherited, as dsh's
    servers' is; the probe twin's is discarded.
  - **Framing.** Newline-delimited JSON. A line that isn't JSON is skipped,
    as the SDK skips it. JSON that isn't JSON-RPC is reported, and reading
    goes on. Output past 10 MiB is reported and ends the process.
  - **Close.** Stdin ends; then SIGTERM after 2 s, and SIGKILL after another
    2 s. The twin gets SIGTERM at once and SIGKILL after 1 s. The close is
    reported once the process has exited and its output is read.
- **Streamable HTTP** (`http.rs`):
  - **Every POST** carries the configured headers, `accept:
    application/json, text/event-stream`, the session id (except on
    `initialize`), and the negotiated revision. A modern message also
    carries `mcp-protocol-version`, `mcp-method` and `mcp-name`, from its
    envelope.
  - **The session id** is taken from `initialize`'s answer.
  - **Replies:**
    - 202 is drained;
    - JSON is one message or an array;
    - SSE is read through `karaka-sse`, which now also gives an event's
      name and id and the `retry` field. Only unnamed and `message`
      events are taken.
    - A modern request's 400 with its JSON-RPC error is that error.
    - Any other non-2xx is `Error POSTing to endpoint: <body>`, keeping
      the status for the probe.
  - **The GET stream** opens after `notifications/initialized`'s 202. A
    405 ends it quietly. When it drops, it resumes with `last-event-id`,
    at most twice, waiting `1000 × 1.5ⁿ` ms (at most 30 s) or the
    server's `retry`.
  - **Redirects are followed,** as `fetch` follows them by default.
  - **`close()`** ends every stream and reports the close; it sends no
    DELETE, as the SDK's doesn't.
- **The supervisor** (`connection.rs`), ported from `connection.ts`:
  - **`resolve_reconnect_policy(config, path)`** takes the raw JSON
    `reconnect` config. It gives `RECONNECT_DEFAULTS` (on, 500 ms, 30 s,
    10), with dsh's messages for an unknown key, an out-of-range delay
    (up to `MAX_TIMER_DELAY_MS`), an initial delay over the ceiling, and
    a non-positive-integer attempt cap.
  - **Each attempt is a generation:** a fresh transport from the factory
    and a fresh `Client`. Only the current generation acts, so a replaced
    one's close or `list_changed` is ignored.
  - **Syncs.** The `ConnectionObserver`'s syncs (step B's tool sync) run
    one at a time, and the give-up's clear queues behind them.
  - **Backoff.** The delay is `min(max, initial × 2ⁿ⁻¹)`, and an outage
    shares one budget. Uptime past `max_delay_ms` resets the budget. Going
    past the cap clears the tools and stops.
  - **The supervisor's lines are dsh's:**
    - `connection lost; reconnecting in …`;
    - `connection failed; retrying in …`;
    - `connection attempt failed: …`;
    - `reconnected and re-synced tools …`;
    - `giving up after …`;
    - the two `reconnect is disabled` lines;
    - `failed generation could not confirm transport closure …`, after
      which no replacement starts;
    - `tool list changed, re-syncing` and `tool re-sync failed: …`.
  - **Startup.** `fail_on_startup_error` makes the first attempt's sync
    strict, as dsh's `startupOpts` do. `ready()` gives the first attempt's
    error, and step B's plugin decides whether that is fatal.
  - **Instructions.** `### MCP server: <name>\n\n<text, trimmed at the
    end>`. Over `max_instruction_bytes` (32768 by default) the attempt
    fails with `<label>: server instructions exceed maxInstructionBytes
    (N)`: dsh rejects the attempt, it doesn't truncate. The text is empty
    while no generation is connected, and after disposal.
  - **`client()`** gives the connected generation, or `<label>: server is
    disconnected`.
  - **`dispose()`:**
    1. stops reconnecting;
    2. closes the current generation, reporting a close it can't confirm;
    3. waits for the attempt in flight and for the queued syncs;
    4. clears the tools.

### Tests

- **34 new:**
  - 10 protocol cases against a scripted in-process server (`tests/common`
    is a `Transport` over a script, with knobs for a failing start,
    failing closes, a close never reported, and a probe twin);
  - 18 supervisor cases: from `reconnect.spec.ts`, and two scripted ones
    from `negotiation-lifecycle.spec.ts`;
  - 3 stdio cases against `tests/fixtures/server.sh`, a 2025-era server
    needing only `sh` and `sed`. It records each process's start, whether
    the previous one was still alive, and its requests;
  - 2 HTTP cases against a small in-process HTTP server;
  - 1 for `karaka-sse`'s fuller events.
- **What the stdio round trip shows:**
  - the probe twin is reaped before the session's process starts;
  - the session never sees `server/discover`;
  - tools and a call go through;
  - disposal ends both processes.
- **What the HTTP case shows:** the probe's headers, the session id from
  `initialize` on every later request, an SSE reply, and the GET stream's
  405.
- **Skipped dsh tests:**
  - **protocol.spec's resource and tool cases** (the shared resource
    tools, cursors through them, the `mcp__` tool names, a cancelled
    call's tool result): they need step B. `list_changed` and
    cancellation are covered at the client level.
  - **negotiation-lifecycle's "disposes during a probe without starting or
    retaining a serving process":** it needs a fixture that holds the
    probe open, which `server.sh` doesn't.
  - **reconnect.spec's cases that go through `apply`** (load-time failure,
    the plugin's dispose): step B.
  - **The SDK-internal close races:** a resolving connect, and a transport
    attaching after disposal. A client that owns its read loop covers
    them in `a_close_during_the_handshake_registers_nothing`.
  - **The e2e suite and `tool-definition.spec`:** step B.

### Left out, or different

- **Not ported** (all in open ends):
  - the probe's corrective retry for -32022;
  - the modern era's `input_required`, `Mcp-Param-*` headers, `tools/list`
    cache, and listen resumption;
  - resuming a POST's SSE stream;
  - `terminateSession`;
  - OAuth and re-auth;
  - `callTool`'s output-schema check, which goes with the tool definitions
    in step B.
- **A spawn failure** says `spawn <command> <io error>`, where Node says
  `spawn <command> ENOENT`, and it fails `start` without also reporting
  through `onerror`.
- **JSON that isn't a JSON-RPC message** is reported as `Invalid JSON-RPC
  message: …`, where the SDK reports a zod error.
- **No logger.** The supervisor's lines go to `ConnectionObserver::log`
  (open ends).
- **Generations replace each other's tools,** so step B needs the tool
  registry to remove tools (open ends, "No teardown").

## MCP client, step B: tools, plugin and binary

This step ports the rest of dsh's `packages/mcp/mcp-client`: `tools.ts`,
`index.ts` and `server-context.ts`. It adds tool removal to the tool
registry, and MCP servers to the binary.

### Tool removal

- `ToolRegistry::register` and `register_in` now return a
  `ToolRegistration`, and its `remove()` takes the tool out of its layer,
  global or scoped. (dsh: the disposer `register` returns.)
- After a removal:
  - a scoped shadow's removal shows the inherited tool again;
  - the name is free again;
  - a later call is `Error: unknown tool "…"`;
  - the next request drops the tool, and its header logs a `change`, as
    any change of tools does.
- Dropping a registration keeps the tool, and callers that ignore it
  are unchanged.
- **Raw tools get any JSON value.** A tool that opts out of the
  registry's argument check, as dsh's raw `ToolDefinition`s and so MCP's
  do, now gets whatever the model sent, not just an object. dsh hands a
  raw definition any value, and its MCP definition turns a non-object
  into `{}`.

### The tools (`tools.rs`, from `tools.ts`)

- **`public_tool_name(server, raw)`** is dsh's `publicToolName`:
  - `mcp__<server>__<raw>` when it fits;
  - otherwise, when replacing characters outside `[A-Za-z0-9_-]` (one
    `_` per UTF-16 unit, as JavaScript replaces them) or cutting to 64
    changed the name: the first 51 characters, `_`, then 12 hex digits
    of SHA-256 over `server\0raw`.
  - SHA-256 is `ring`'s, already in the tree through rustls.
- **`McpTool`**, `createMcpToolDefinition`:
  - The parameters are the server's `inputSchema`, sent as written. The
    registry doesn't check them (`registry_checks_arguments` is false),
    as dsh's MCP definitions are raw. A non-object argument becomes `{}`.
  - The description is the server's, or empty.
  - A tool whose `execution.taskSupport` is `required` fails with dsh's
    message.
  - A result that isn't a `CallToolResult` fails with `Tool "x" returned
    an invalid MCP result: …`.
  - `isError` fails with the result's text.
  - The call is sent with the raw name and `toolCallTimeoutMs`.
- **The output-schema check deferred from step A.**
  - With an `outputSchema`, missing `structuredContent` is the SDK's
    `Tool x has an output schema but did not return structured content`.
  - A schema in dsh's subset is validated: `tool "<public>" returned
    invalid output: …`, its paths from `value.structuredContent`.
  - Any other vocabulary falls back to any JSON, as dsh's
    `supportedOutputSchema` does.
  - **Departure:** the SDK's own AJV check of a schema outside the subset
    isn't ported.
- **The cancel path.** A Karaka tool call is cancelled by dropping its
  future. The client now sends `notifications/cancelled` (`AbortError:
  This operation was aborted`) when a request's future is dropped before
  it settles, where dsh aborts the call's signal.
- **The text the model reads** is dsh's projection (`projectContent`):
  - text runs joined with `\n`;
  - `Resource link: name (uri)`;
  - the audio, embedded-resource and unknown-type placeholders;
  - `(x returned no model-visible content)`.

  Karaka's results are text, so each image is dsh's refusal text.
  Without an attachment store, dsh refuses an image with `no attachment
  store is mounted`. A batch with an invalid image gives each image its
  own decoding reason (a media type outside PNG, JPEG, WebP and GIF, or
  base64 that isn't canonical), and `another image in the same result was
  invalid` to the rest. A plain `extractText`, such as an error's text,
  says `this result was not admitted to durable model context`.
  `structuredContent` is checked, then not shown, as dsh's text
  projection doesn't show it.
- **What is lost** is dsh's canonical value for programmatic callers.
  The "Tool results carry text only" open end records it.
- **`ToolBridge`** is `syncTools`, as the supervisor's
  `ConnectionObserver`:
  - **Fetch.** Every page of `tools/list`, or none for a server without
    `tools`. A raw name listed twice is `… more than once — invalid tool
    list`, and the previous generation stays.
  - **Swap.** The previous generation's registrations are removed, and
    the new ones registered in the server's scope.
  - **A conflict** rolls the whole generation back and logs `tool
    registration failed, no tools registered: Error: …`. That error goes
    on up only for the strict startup sync.
  - **`clear`** removes everything, on giving up and on disposal.

### The plugin (`plugin.rs`, from `index.ts` and `server-context.ts`)

- **`McpServerConfig`** is dsh's `Config`, with its defaults: 60 s calls,
  32 768 instruction bytes, `failOnStartupError` off.
  - `from_json` reads dsh's row shape: `transport` `stdio` (`command`,
    `args`, `env`, `cwd`) or `streamable-http` (`url`, `headers`), plus
    `serverName` matching `^[A-Za-z0-9_-]{1,32}$`, `toolCallTimeoutMs`,
    `failOnStartupError`, `maxInstructionBytes` and `reconnect`.
  - It refuses an unknown key, as the binary's other rows do.
- **The `McpClients` port**, provided by `McpClientsPlugin`, holds the
  live `serverName`s per scope (dsh's module-level `activeServerNames`),
  and the servers' log lines.
- **`start(scope, config)`** is dsh's `apply`:
  1. It resolves `reconnect`, with the step A messages.
  2. It reserves the name in the scope, with dsh's duplicate message.
  3. It starts the supervisor with a `ToolBridge`.
  4. It registers the instructions as the section `mcp:<server>`, at
     `MCP_SERVERS` (3100), uninterpolated, read at each assembly
     (`registerServerContext`).
  5. It waits for the first attempt.

  With `failOnStartupError`, a failure stops the server, freeing its name,
  and fails with `mcp-client(x): initial connection or tool
  synchronization failed`. Karaka appends the cause, which dsh keeps as
  the error's `cause`.
- **`start_with`** takes a `TransportFactory` instead of the config's
  transport: the seam for `mcp-application`'s own HTTP transport.
- **`McpServer::dispose`** disconnects, takes the tools and the section
  back, and frees the name.
- **Global and per preset.**
  - `McpClientsPlugin::new().server(config)` starts global servers, each
    blocking startup until its first sync, as dsh's `apply` blocks
    activation.
  - `McpServerPresetPlugin` starts one in its preset's scope, so only the
    preset's agents see its tools and instructions. Its failure breaks
    the preset.
- **Log lines.** The port keeps the most recent 256 (`lines()`), as the
  skill registry keeps its warnings, and passes each to an optional
  `on_log`.
- **mcp-resources isn't ported** (open ends). It is another package, with
  three tools over every server's resources, and Play This Life's tools
  don't need it.

### The binary

- **A preset row `mcp-client`** (or `@deepseek-ai/dsh-mcp-client`) takes
  dsh's config, so a preset can have servers of its own.
- **`KARAKA_MCP_SERVERS=<file>`** is a YAML list of the same configs, for
  servers every session sees. This is the equivalent of dsh's global
  `mcp-client` rows. I chose a file of its own over a key in the presets
  file, so global servers don't need presets.
- **Mounting.** `McpClientsPlugin` is always mounted, after the tool
  plugins and before the presets. Without servers it does nothing.
- **Failures.** The servers' warnings and errors go to stderr as
  `karaka: <line>`. A bad config fails the start with where it is.
- **Usage text** covers the `mcp-client` row, the `mcp__` names, and the
  variable.

### Tests

- **20 new:**
  - 16 bridge and plugin cases against scripted servers;
  - 1 registry removal case;
  - 1 loop case: a removed tool leaves the next request, and its header
    logs the change;
  - 2 CLI cases against `server.sh`:
    - a preset's server: `mcp__fixture__add` and its instructions in the
      first request, and a call answered `3`;
    - a global server: its tool offered, and a bad servers file failing
      before any call.
- **Ported:**
  - `mcp-client.spec`'s `publicToolName`, `syncTools` (registration, two
    servers, a native namesake, a duplicate raw name, a failed fetch, a
    squatter's rollback, re-sync), and `tool execution` (raw names, text
    joins, isError, tasks, the output schema, abort, each block kind,
    the non-object fallback, descriptions);
  - `tool-definition.spec`'s invalid results;
  - `apply.spec`'s:
    - the config's name rules;
    - duplicates, per-scope names, and the reservation freed on dispose;
    - a failed connect that is logged, and a fatal startup;
    - a strict registration conflict;
    - `list_changed` re-syncs, and a failed re-sync that keeps the
      previous tools;
    - disposal unregistering the tools;
    - instruction limits.
- **Skipped:**
  - the image-admission cases needing an attachment store and an image
    route;
  - the post-execute replacement and `projectContent` cases, which
    belong to dsh's richer results;
  - `createTransport` (step A's transport tests);
  - the Schemastery default cases (`from_json` here);
  - the Cordis lifecycle cases (an owner unloading mid-connect, the
    effect disposer's identity);
  - the e2e suite's reference servers and its stdio crash recovery (open
    ends). `server.sh` covers a real stdio round trip in step A and the
    CLI here.

### Where it differs from dsh

- **The SDK's AJV check of an output schema outside dsh's subset** isn't
  ported.
- **A start error's text includes its cause.**
- **Images become text,** and an image-bearing result's blocks are
  joined into one text.
- **`McpClients` holds the name reservations,** rather than a
  module-level map.
- **A preset's allow list masked its own MCP tools** at this step. It no
  longer does: a scope's restriction leaves the tools filed in it alone,
  as dsh's `view` leaves an agent's own layer outside every restriction
  (see "The gap list, 2").

## MCP application, step A

This step ports Karaka's own `@karaka-ai/mcp-application` (`catalog.ts`,
`policy.ts`, `tool-policy.ts`, `tools.ts`, `transport.ts`, `index.ts`),
what it needs of `@karaka-ai/identity` and `@karaka-ai/server-auth`, and
the one function of `@deepseek-ai/dsh-credentials` they need. It is how
Play This Life gets its `mcp__play_this_life__*` tools. The binary
mounts only an empty catalog for now; endpoints in the binary, and a real
call, are step B.

### New crates

- **`karaka-identity`** (`identity/src/owner.ts`):
  - `ApplicationId`, `TenantId`, `UserId`, `ApplicationOwner`,
    `same_owner`, and `IdentityError` with its `forbidden` and
    `unavailable` codes.
  - The `SessionOwners` port: `owner_of(session)` (async) and
    `owner_of_cached(session)`, Karaka's `ownerOf` and `ownerOfCached`.
    They take a session id, where Karaka's take the `Session`.
  - `InMemorySessionOwners`, which a host sets and removes owners on, and
    `SessionOwnersPlugin`, which provides both.
  - Karaka's whole `KarakaIdentity` (`identity/src/index.ts`: reserve,
    bind, `markReady`, `withChatLock`, `authorize`, `ownerOfId`, lineage
    through child sessions, persistence) is an open end. It comes with
    the app ingress and the webserver.
- **`karaka-credentials`** (`credentials/credentials/src/index.ts`):
  - `CredentialRef::new` is `credentialRef`: a POSIX variable name, or
    dsh's `credential ref "x" must match /^[A-Za-z_][A-Za-z0-9_]*$/`.
  - The `Credentials` port is `CredentialProvider.resolve` only. A
    resolved value's `Debug` hides it.
  - `EnvCredentials` is the process-environment layer of
    `credentials-local`: read at each resolve, an empty value unset,
    source `env`. `with_lookup` swaps the environment for a function, so
    tests never read the real one.
  - The store, the project and user `.env` layers, and `describe`, `set`,
    `unset` and change events wait for `credentials-local` (still to
    port).
- **`karaka-server-auth`** (`server-auth/src/index.ts`):
  - The `ServerAuth` port: `authenticate(authorization)` and
    `authorize_tools(application)`.
  - `BearerServerAuth`, the stock shared-bearer provider:
    - Karaka's construction errors, for an empty id, a duplicate id, and
      a bad credential reference.
    - The `Bearer` parse, `/^Bearer ([^\s]+)$/iu`: the scheme in any
      case, one space, and a token without JavaScript's `\s` (Unicode
      White_Space and the BOM).
    - A constant-time compare on equal lengths, `timingSafeEqual`. It is
      written out, as a fold over the bytes behind `black_box`, rather
      than adding a crate.
    - Two applications sharing a value verify neither.
    - Credentials are resolved at every use, so rotation applies to the
      next request. The tool header is `Bearer <value>`, with Karaka's
      `unknown application` and `is not configured` errors.
  - `ServerAuthPlugin::bearer(config)` requires `Credentials`.
    `ServerAuthPlugin::with(auth)` takes any provider.
- **`karaka-mcp-application`**: the catalog, the policies, the tool
  check, the transport, and the endpoint.

### The catalog (`catalog.rs`, from `catalog.ts`)

- `ApplicationCatalog::new(servers)` refuses a repeated server with
  Karaka's `must be unique`.
- `endpoint(server)` claims one server, with Karaka's `does not
  configure` and `already has an owner`. It returns a `CatalogEndpoint`,
  whose `settle` and `dispose` do nothing once the claim is stale.
- `register_tool(name)` is counted per name, and returns a contribution
  to `remove()`. `names()` is a detached set.
- **Readiness.** Karaka provides the same catalog again as
  `karakaApplicationTools` once every server has an endpoint and every
  endpoint has settled. Here `tools()` returns the names from then on,
  and `None` before. Readiness latches, as Karaka's provide does: it
  outlasts an endpoint's disposal and replacement. With no servers it is
  ready at once.
- `ApplicationCatalogPlugin` provides the catalog and the policies.
  Every runtime with the tool policy mounts it, with no servers when it
  has no applications. The binary does.

### The policies (`policy.rs`, from `policy.ts`)

- `ApplicationPolicies` is Karaka's module-level `policies` and
  `listeners` maps, keyed by root; one per runtime here.
- `register(scope, policy)` files one policy. With no scope it fails
  with Karaka's `Karaka tool policy must be mounted inside an Agent
  preset`. It tells every listener, outside the lock. A listener's error
  takes the policy back out and is returned. `PolicyRegistration::remove`
  takes it out and tells them again.
- `watch(listener)` returns a `PolicyWatch` to remove.
- `allows(chain, name)` is `policyAllows`, over the chain farthest
  first:
  - an allow list without the name refuses;
  - an allow list with it counts as explicit;
  - a deny list with it refuses;
  - otherwise it allows only if some list allowed explicitly.

  So, unlike a global tool's restriction, an application tool needs an
  allow somewhere.

### The tool policy's split (`karaka-tool-policy`, from `tool-policy.ts`)

- The policy now requires `ApplicationCatalog` and
  `ApplicationPolicies`.
- It takes the catalog's names out of both lists for `restrict`, so a
  global restriction never names an application tool. It files the whole
  lists as the preset's application policy, in the preset's scope.
- An omitted list stays omitted in both. With neither list, nothing is
  filed. An allow list of application names only becomes an empty
  global allow, which hides every inherited global tool, as Karaka's
  does.
- **Departure: an unsettled catalog breaks the preset.** Karaka's policy
  waits for `karakaApplicationTools`. Here the kernel starts plugins one
  at a time, so when the presets set up, every endpoint listed before
  them has settled. A catalog still unsettled then never settles. The
  preset breaks with `tool-policy: application catalog servers have not
  settled: "x"`, rather than waiting forever.
- **What this closes.** A preset can now allow its application tools.
  They are registered in each owned session's own scope, which the
  preset's restriction doesn't reach, and the application policy decides
  them.
- **A preset-row `mcp-client` server's tools** are still masked by their
  preset's own allow list, and can't be named in it. Karaka's split
  covers only the application catalog's names, and dsh's and Karaka's
  behaviour for a preset's own servers is the same.

### The tool check (`tools.rs`, from `tools.ts`)

- `prepare_application_tool` is `prepareApplicationTool`:
  - it removes `$schema` from the parameters;
  - the rest must be an object schema in dsh's enforced subset
    (`assertObjectJsonSchema`), or the error is the generation's;
  - the registry then checks each call's arguments before anything else
    runs, so a bad call is `Error: invalid arguments: …` and is never
    authorized or sent;
  - a tool whose `taskSupport` is `required` keeps the bridge's task
    refusal first, so its arguments aren't checked.

### The transport (`transport.rs`, from `transport.ts`)

- `application_transport(url, headers, source)` checks the URL first:
  `Invalid URL`, or Karaka's `MCP endpoint must use HTTP or HTTPS`,
  before any credential is asked for.
- **New in `karaka-mcp-client`'s `HttpTransport`:** `HttpOptions`, given
  to `HttpTransport::with_options`:
  - `headers`: a `HeaderSource` called before every request, POSTs and
    the GET stream alike. What it returns overrides the configured
    headers by name. Its error fails the request.
  - `refuse_redirects`: reqwest follows no redirect, and a 3xx fails the
    request with `fetch failed: unexpected redirect`. That is undici's
    `redirect: 'error'` failure, flattened into one message. The target
    is never contacted.
- The application's source is `{ authorization: authorize_tools(app) }`.
  The static headers stay, so a stale configured `authorization` is
  overridden at every request.

### The endpoint (`application.rs`, from `index.ts`)

- **`ApplicationConfig`** has Karaka's fields and defaults: a 60 s
  timeout, `fail_on_startup_error` on, empty `allow` and `deny`, and the
  raw `reconnect`. Reading it from a row (`from_json`) comes with the
  binary in step B.
- **`start_application(ports, config)`** is `apply`:
  1. It checks `serverName` against `^[A-Za-z0-9_-]{1,32}$`, with the
     message `McpServerConfig::from_json` uses.
  2. It claims the server in the catalog.
  3. It resolves `reconnect`, prefixed `karaka-mcp-application`.
  4. It builds the transport.
  5. It watches the policies and the agents.
  6. It starts dsh's supervisor with a `ToolBridge` whose extensions are
     the endpoint.
  7. It waits for the first attempt.
  8. It settles the catalog.

  A fatal start disposes everything and fails with `Application MCP <x>
  could not start`, its cause appended as `McpStartError` appends one.
- **It calls the supervisor directly,** as Karaka calls `startConnection`
  rather than through `mcp-client`'s `apply`. So no `serverName` is
  reserved in `McpClients`, and the server's instructions are no prompt
  section, as in Karaka.
- **The bridge's extensions,** new in `karaka-mcp-client` as
  `BridgeExtensions`, are the hooks Karaka's fork of dsh's `syncTools`
  added:
  - **`prepare(tool, definition)`.** Its error fails the generation.
  - **`metadata(run)`** gives the `_meta` of the call. `McpTool` now
    sends `tools/call` through `Client::request` with `{ name,
    arguments, _meta }`. Its `call(arguments, run)` is public.
  - **`register(tool)`** publishes the tool its own way, returning a
    `Disposer`. The bridge now keeps disposers, not registrations, and a
    refused one rolls the generation back as a conflict does.
- **`metadata`** is `ApplicationBridge.metadata`, checked at every call:
  - no agent: `Application tool requires an Agent`;
  - the session's owner, read with `owner_of` (not the cached one), isn't
    this application: `Application tool owner does not match endpoint`;
  - the endpoint's lists or the agent's policies don't admit the name:
    `Application tool is not allowed`.

  Otherwise the `_meta` is `{ "karaka": { applicationId, tenantId,
  userId, chatId } }`, in that key order, the chat being the agent's
  session id. A refusal is the tool's `Error: <message>`.
- **`register`** is `ApplicationBridge.register`. It files the tool in
  the endpoint's catalog and contributes its name to the
  `ApplicationCatalog`. Then it registers the tool in the own scope
  (`ScopeKey::Session`) of every attached agent the lists and policies
  admit. A refused registration takes all of that back and fails. The
  disposer takes the tool from the catalog and from every agent.
- **Attaching** is `attach`. An agent is attached once, by
  `Agent::instance()`. Its cached owner must be this application, and
  every catalog tool it admits is registered for it. A policy change
  removes and registers every attached agent's tools again (the
  `watchPolicy` listener), and its error refuses the policy.
- **`agent/created` and `agents.list()`.** Karaka attaches agents on the
  `agent/created` event and lists the live ones at start. Karaka has
  neither, so this step adds both:
  - **`AgentOpenHooks`**, a port in `karaka-agent`, provided by the
    loop's plugin. `Agents::open` calls each listener after it makes an
    agent, outside its lock, before the agent runs a step. The prompt's
    pre-step and assembly listeners run too late, because the first
    step's tools are listed at assembly. A hook is also what an agent
    made later by any path tells.
  - **`Agents::list()`**, dsh's `AgentRegistry.list`, which the loop
    answers from its map. With the kernel, no agent is open when the
    plugin starts, but `start_application` is callable on its own, and
    the specs open agents before it starts. An agent opened between the
    hook and the list is attached once.
- **The owner must be known when the agent opens.** As in Karaka, an
  agent is offered the catalog by its cached owner at creation. A host
  using `InMemorySessionOwners` sets the owner before `Agents::open`.
  Karaka's identity binds the chat before its agent exists; that comes
  with the identity lifecycle (open ends).
- **`Application::dispose`** stops the watches, disposes the
  connection, which clears the bridge and so the catalog and every
  agent's tools, and frees the server's claim. Agents never close, so an
  agent's registrations last while the endpoint does. Karaka removes
  them with the agent's scope.
- **`McpApplicationPlugin`** starts one endpoint, and is named
  `karaka-mcp-application(<server>)` so several can mount. It requires
  the tools, `SessionOwners`, `ServerAuth`, the catalog, the policies,
  `Agents` and `AgentOpenHooks`. It provides nothing, so the kernel
  doesn't order it before the presets: list it before them. `on_log`
  takes the supervisor's lines, which are dropped otherwise.

### How delegated access plugs in later

Play This Life disables `server-auth` and signs short-lived ES256
service tokens with `delegated-access` (see "Service tokens between the
app and Karaka"). Nothing of that is built here. The seam it needs:

- It is a `ServerAuth`: `authorize_tools(app)` returns `Bearer <token>`
  for the `tools` purpose, and `authenticate` verifies the app's
  `service-api` token.
- The transport calls `authorize_tools` before every request, so each
  request can carry a freshly signed 60-second token. Nothing caches
  one.
- It mounts with `ServerAuthPlugin::with(Arc::new(delegated))`, or a
  plugin of its own providing `dyn ServerAuth`, and the endpoint is
  unchanged.
- A token carrying a user's delegation needs the call's owner. The owner
  is already in `_meta.karaka`, from `metadata`. If the header must carry
  it too, `HeaderSource` would need the request's metadata as an
  argument. Karaka's `headers(signal)` takes none either, so that would
  be a change to agree on with the service-token work.

### Tests

- **43 new.** Ported specs:
  - `server-auth`'s `authentication.spec`: 5 cases.
  - `mcp-application`'s:
    - `catalog.spec`: 5 here, and 2 in the tool policy's tests (an
      endpoint leaving, and a deployment with no applications);
    - `policy.spec`: 5;
    - `tool-policy.spec`: 3, in `karaka-tool-policy/tests/application.rs`;
    - `tools.spec`: 3;
    - `transport.spec`: 3;
    - `application.spec`: 9.
  - Their server is a loopback HTTP MCP server speaking the 2025 era,
    run in-process, as Karaka's specs run the SDK's handler on
    `node:http`.
- **New cases:**
  - identity (3);
  - credentials (2);
  - a bad URL, a bad name and an unclaimed server failing the start;
  - an unsettled catalog breaking a preset;
  - an endpoint leaving with the restriction kept;
  - a real runtime with every plugin, where a preset allowing
    `mcp__app__read` gives it only to the session its application owns.
    That session's call reaches the server with `_meta.karaka` and
    `Bearer` from a credential looked up through a test function.
- **Skipped:**
  - server-auth's abort cases: pre-aborted, aborted mid-wait, and the
    non-`Error` reason. A Rust call is cancelled by dropping it, so
    `server authentication cancelled` has nowhere to appear.
  - `transport-fetch.spec`, which checks the SDK's `fetch` callback
    without a signal. A header source takes none.
  - application's "drains in-flight discovery during disposal" and
    catalog's two Cordis activation and cleanup cases. The kernel starts
    a plugin to the end and unloads none.
  - application's "removes an Agent catalog when its scope disposes".
    Agents never close.
  - The unload halves of tool-policy's cases, for the same reason.
  - Owners read through Karaka's identity service. The fixture's owners
    are `InMemorySessionOwners`, as Karaka's spec stubs the service.

### Where it differs from Karaka

- **An unsettled catalog breaks a preset** instead of keeping its policy
  waiting.
- **A URL that isn't HTTP or HTTPS fails the start** even with
  `fail_on_startup_error` off. Karaka builds the transport in each
  attempt, so a bad URL there is a failed first connection, fatal only
  with the option on, and retried otherwise. A bad URL never connects,
  so here it always fails.
- **Owners are looked up by session id**, not by `Session`.
- **A start error's text includes its cause,** as `mcp-client`'s does.
- **A refused registration while attaching an agent** is logged through
  `on_log` and skipped. Karaka's throws into the `agent/created` emit; an
  open can't fail on it here.
- **An endpoint's per-agent registrations are never taken back by the
  agent,** which lives for the runtime.

## MCP application, step B: the binary

This step puts step A's plugins in the `karaka` binary: a file of
global plugin rows, the owner of the run's session, and the startup
order that lets a preset allow an application's tools.

### `KARAKA_PLUGINS` (`crates/karaka/src/plugins.rs`)

- **The shape.** The file is a YAML list of rows shaped like a Cordis
  profile's: `id`, `name`, `disabled` and `config`, as Play This Life's
  `karaka.cordis.yml` writes them.
  - A row's plugin is its `name`, or its `id` when it has none. A
    profile row patching a bundle's row names it by `id`, as Play This
    Life's `- id: application-catalog` does.
  - `disabled: true` skips the row unread, as Play This Life disables
    `server-auth`.
- **The plugins**, by short name or Karaka's package name:
  - `mcp-client` (`@deepseek-ai/dsh-mcp-client`): one global server,
    `McpServerConfig::from_json`.
  - `application-catalog` (`@karaka-ai/mcp-application/catalog`):
    `servers`.
  - `server-auth` (`@karaka-ai/server-auth`): `BearerConfig::from_json`,
    `applications` with `id`, `chatCredential` and `toolCredential`. The
    ids and references are checked when the file is read.
  - `mcp-application` (`@karaka-ai/mcp-application`):
    `ApplicationConfig::from_json`, Karaka's fields and defaults.
- **`KARAKA_MCP_SERVERS` is gone.** Its servers are `mcp-client` rows
  now. Setting it fails the start with `KARAKA_MCP_SERVERS is no longer
  read: list its servers as mcp-client rows in the file KARAKA_PLUGINS
  names`, rather than being ignored.
- **I kept the recommended shape.** A key in the presets file would
  have tied global plugins to presets; one list of profile rows reads
  Play This Life's rows nearly as written.
- **Checks across rows**, each said at the row:
  - one `application-catalog` and one `server-auth` at most;
  - an endpoint needs a `server-auth` row naming its `applicationId`;
  - the catalog must list the endpoint's server, and only one endpoint
    may claim it;
  - every catalog server needs an endpoint, since an endpoint that never
    settles would break every preset with a policy.
- **Without presets, an endpoint fails the start.** An application tool
  needs an explicit allow from a preset's tool-policy (step A's
  `policyAllows`), so without `KARAKA_PRESETS` an endpoint would offer
  nothing. It fails with `… the mcp-application row for "x" needs
  KARAKA_PRESETS: …` rather than running silently useless. This guard is
  Karaka's own: Karaka would simply offer no tools.

### The owner of the run's session

- `KARAKA_APPLICATION_ID`, `KARAKA_TENANT_ID` and `KARAKA_USER_ID`, all
  three or none, name the owner. Play This Life already uses the first
  two names, for its endpoint's `applicationId` and its tenant. The
  third is new.
- A partial set fails with `… name the sessions' owner together, so set
  all three or none; <missing> is/are not set`.
- `SessionOwnersPlugin` is always mounted. `ask` and `chat` set the
  owner on `InMemorySessionOwners` for the session they open
  (`chat::own_session`), before the agent opens, because that is when
  an endpoint attaches it.

### Mounting and order

After the tools, the loop and `McpClientsPlugin`, `loop_plugins` mounts:

1. `SessionOwnersPlugin`.
2. With a `server-auth` row, `CredentialsPlugin` (the process
   environment) and `ServerAuthPlugin::bearer`.
3. `ApplicationCatalogPlugin` with the row's servers, or none.
4. Each `McpApplicationPlugin`.
5. The presets.

The kernel starts each plugin in turn, and an endpoint's setup waits for
its first connection and catalog sync, so the catalog has settled before
any preset's tool-policy reads it. The endpoints' warnings and errors go
to stderr as `karaka: <line>`, as the MCP servers' do. An endpoint that
can't connect fails the start (`failOnStartupError` defaults to on) with
the kernel's `plugin "karaka-mcp-application(x)" failed to start:
Application MCP x could not start: …`.

### Smaller changes

- The usage text describes `KARAKA_PLUGINS` and its four rows, the owner
  variables, and that an application's tools need both the session's
  owner and its preset's allow.
- `ApplicationConfig::from_json` and `BearerConfig::from_json` are new,
  in their crates, in `McpServerConfig::from_json`'s style: an unknown
  key is refused, and a missing one is `<at> needs "<key>"`.
- The presets file's `ptc` refusal now says it waits on dsh's tool
  presentation, not the MCP client.

### Tests

- **9 new:**
  - 2 for the config: the owner's all-or-none rule, and the old variable
    refused;
  - 2 for the plugins file: the rows parse, and 15 mistakes, each said
    where it is;
  - 1 each for `ApplicationConfig::from_json` and
    `BearerConfig::from_json`;
  - 3 CLI cases, plus the rewritten global-server case. They use an
    in-process HTTP MCP endpoint, a loopback thread speaking the 2025
    era with one tool, `lookup`.
- **The CLI cases:**
  - **Ownership.** Owned by `app`, the first request offers
    `mcp__app__lookup`. The model's call reaches the endpoint as
    `{name: "lookup", arguments: {}, _meta: {karaka: {applicationId,
    tenantId, userId, chatId: "ask"}}}`, with `authorization: Bearer
    tool-secret` resolved from `APP_TOOLS`. Owned by `other`, or with no
    owner, the tool isn't offered, and only `todo_write` is.
  - **A preset's allow list.** `allow: [todo_write, mcp__app__lookup]`
    offers exactly those two.
  - **Bad rows fail at startup, saying where:**
    - an old-style server row;
    - an `mcp-client` row missing its `command`;
    - an endpoint without `server-auth`;
    - an endpoint without presets;
    - an unreachable endpoint;
    - `KARAKA_MCP_SERVERS`;
    - a partial owner.
- The test harness removes the new variables, and the test credential
  names `APP_CHAT` and `APP_TOOLS`, from the binary's environment.

### Where it differs

- **Global plugins are a file of their own** where dsh and Karaka have
  one profile. The rows are the same shape.
- **Literal values only:** no `!!js` expressions (open ends).
- **One owner per run,** from the environment (open ends: the identity
  lifecycle).
- **An endpoint without presets fails the start.**

## HTTP ingress, step 1: the webserver

This step ports dsh's shared webserver, `@deepseek-ai/dsh-host-webserver`
at `dsh-v0.2.1-rc.2` (`host/webserver/src/index.ts` and `injections.ts`,
708 lines), as `karaka-webserver`, and adds `karaka serve`. Steps 2 to 4
(identity, the application routes, browser access) mount on it. Their
sources were read for fit, not ported.

### What dsh's webserver is, and isn't

The brief listed things a webserver might own. dsh's owns few of them:

- **Owned by dsh's webserver:**
  - the listen config, `host` and `port`, with no defaults and no
    environment variables of its own;
  - exact and prefix routes;
  - exact-path upgrade routes;
  - one fallback seat;
  - optional TLS and gzip;
  - index injections for the web shell;
  - `port`, `host`, `protocol` and `getOrigin`;
  - a disposal that closes every connection.
- **Not in it:**
  - **Body size limits.** Karaka's `transport-http` owns `maxBodyBytes`,
    in its own `readObject`.
  - **Trusted proxies.** `ipaddr.js` is used only to judge the bind
    address. `protocol` is documented as never read from a forwarded
    header.
  - **CORS.** `transport-http`'s browser routes check `browserOrigins`
    themselves.
  - **JSON error bodies.** A miss is `404` and a failed handler `400`,
    both with no body.
  - **A health route.** Neither dsh nor Karaka has one, so none is added.
- **Defaults.** Karaka's profile (`packages/karaka/agent/cordis.patch.yml`)
  gives the row `host: KARAKA_HOST ?? '127.0.0.1'` and
  `port: KARAKA_PORT ?? 8787`, with no TLS or compression. The binary
  takes those.

### Framework: hyper, not axum

dsh's routing is its own: exact over the whole table, then the longest
prefix, then the fallback, with a handler owning the whole response.
axum's router matches differently (nesting, path parameters, method
routing), so it would have to be worked around. hyper alone is a direct
fit:

- `hyper::server::conn::http1` serves each connection with
  `.with_upgrades()`;
- a service function does dsh's `match`;
- `hyper::upgrade::on` hands an upgraded connection over.

**Dependency cost: no new crates.** `hyper` 1.12.0, `hyper-util` 0.1.21,
`http` 1.5.0, `http-body` 1.1.0, `http-body-util` 0.1.5 and `bytes`
1.12.1 are all in `Cargo.lock` already, through reqwest. They are pinned
exactly (`=`) in the workspace to those locked versions, so their age is
the tree's. The only new code compiled is hyper's `server` and `http1`
features, whose one extra dependency, `httpdate`, is in the tree too. The
lockfile gains only the `karaka-webserver` entry. `libc`, already used,
gives `if_nametoindex` for a zone named by its interface.

### The crate

- **Bind addresses** (`address.rs`):
  - `check_host` keeps dsh's two errors: `is not a concrete IPv4 or IPv6
    address literal`, and the wildcard refusal, word for word, with the
    host quoted as `JSON.stringify` quotes it.
  - `is_wildcard_host`, `is_loopback_host`, `normalize_bind_address` and
    `bind_url_host` are dsh's.
  - dsh rewrites a dotted-quad IPv6 tail before `ipaddr.js` parses it, so
    `::0.0.0.1` is `::1`. Rust's `Ipv6Addr` already reads a tail that
    way, and mapped addresses become IPv4 via `to_ipv4_mapped`.
  - A `%zone` is allowed on IPv6 only, as `node:net`'s `isIP` allows it.
    It becomes the socket's scope id, by number or by interface name.
- **`WebServerConfig::new(host, port)`** validates the host; the port is
  a `u16`. `origin_at(port)` gives dsh's `getOrigin` text, or its zone
  error.
- **`WebServer::listen`** binds at once and serves. A bind failure, such
  as a port in use, fails with `webserver: listen <address>: <OS
  error>`, which fails the plugin's start, as dsh's fails the fiber.
  `WebServerPlugin` provides the port; its setup is the bind.
- **Routes:**
  - `register(WebRoute)` and `register_upgrade(UpgradeRoute)` refuse a
    duplicate with dsh's `webserver: duplicate exact route "/p"`
    (`prefix`, `upgrade`).
  - `register_fallback` refuses a second owner with dsh's `webserver:
    fallback already registered`.
  - Each returns a `RouteRegistration` to `remove()`. A removal is keyed
    by registration, so a stale one can't remove a later route on the
    same path; dsh's disposer deletes by path.
- **Matching** is dsh's `match`, on the pathname as `new URL(req.url,
  'http://x').pathname` reads it:
  - a `//host` start is an authority;
  - `.` and `..` segments, `%2e` spellings included, are resolved;
  - the query is dropped.

  So `/api/../admin` can't reach `/api`'s prefix route.
- **Handlers.** A `Handler` returns a `Response` whose body is `Body`, a
  boxed body:
  - `body::full` and `body::empty` for whole bodies;
  - `body::channel(capacity)` for a body written as it happens, which is
    how step 3's SSE will stream. Its `BodySender::send` waits on a full
    queue, as a Node write waits for `drain`. It fails with `Closed` once
    the peer is gone, and `closed()` resolves then.

  A handler's error answers `400` with no body and is logged, and the
  server carries on, as dsh's guard does. An error in a body already
  under way cuts the connection, as dsh destroys a response whose
  headers are out.
- **Upgrades.**
  - A request with an `Upgrade` header and `Connection: upgrade` goes to
    the upgrade table, matched exactly, as `node:http`'s `upgrade` event
    does.
  - With no route, or when the handler fails, the connection is closed
    with nothing written, as dsh destroys the socket.
  - A handler answers `101` and passes `hyper::upgrade::on(&mut request)`
    to `Upgrades::adopt`. The server runs the connection as a task of
    its own, which it aborts on close (dsh's `upgradedSockets`).
  - To refuse, the handler answers any other status, which is how step
    4's `refuse(socket, 403)` maps.
  - A WebSocket library such as `tokio-tungstenite` (step 4, not yet a
    dependency) takes the `TokioIo<Upgraded>` the task is given.
- **Close.** `WebServer::close()` stops accepting, then aborts every
  connection's task and every adopted upgrade's, and waits for them. It
  cuts responses in flight, as dsh's `closeAllConnections` and its
  socket tracking do. The kernel has no teardown, so the binary calls it.
- **HTTP/1.1 only,** as `node:http` serves. The header timeout is 60
  seconds, `headersTimeout`'s default.
- **Warnings** (a failed handler, an accept error) go to an optional
  `on_log`, as `ctx.logger.warn`.

### How steps 2 to 4 fit

- **Step 3**'s routes are a `prefix` route at the backend base.
  - Its body reading caps `Incoming` with `http_body_util::Limited`, for
    `maxBodyBytes`.
  - Its JSON answers are `body::full`, and its SSE a `body::channel`.
  - A peer leaving shows as hyper dropping the handler's future, or as
    `Closed` on the channel. That is what `transport-http` uses
    `response.once('close')` for.
- **Karaka's `inject: [karakaStartup]` and `503 STARTING`.** The server
  listens during its setup, and routes registered by later plugins
  answer from then on. Requests before that are 404, as in dsh. Step 2's
  startup gate can be a flag the binary sets once `Runtime::start`
  returns, which the routes check.
- **Step 4**'s socket is an upgrade route at `<browser>/socket`.

### The binary

- **`karaka serve [--approval-policy <p>]`** starts `ask`'s and `chat`'s
  plugins plus `WebServerPlugin` on `KARAKA_HOST` and `KARAKA_PORT`
  (defaults `127.0.0.1` and 8787; 0 picks a port).
  - It writes `karaka: listening on <origin>` to stderr.
  - On Ctrl-C or SIGTERM it closes the server, writes `karaka: stopped`,
    and exits 0.
  - `--preset` and `--ask-before` are refused: serve opens no session,
    and has no terminal to ask on.
  - With no routes mounted yet, every request is a 404.
- **`KARAKA_PORT`** that isn't a port fails with `KARAKA_PORT is "x",
  but it must be a port number from 0 to 65535`. A bad host fails with
  dsh's error.
- The usage text has the command and both variables. `tokio`'s `signal`
  feature is added to the binary.

### Tests

- **14 new.**
- **Ported specs** from `webserver.spec.ts`, against a real loopback
  listener (10 cases):
  - literals accepted, zones included;
  - every wildcard spelling refused, and non-literals;
  - loopback classification;
  - dotted-quad tails;
  - URL host forms and the zone origin error;
  - routes, precedence, methods, the fallback seat, `400` containment,
    duplicates and removal;
  - upgrades: exact match with a query, a duplicate refused, a failed
    handler and an unrouted upgrade closed, the server serving on, and
    close closing the upgraded connection and the listener;
  - a port in use.
- **New cases:**
  - pathname resolution;
  - a channel body reaching the client before it ends;
  - `karaka serve`: a 404 at the origin it printed, then SIGTERM, a clean
    exit and a closed port;
  - `serve` refusing a wildcard host;
  - the listen settings;
  - `serve`'s options.
- **Skipped:**
  - gzip;
  - the four TLS cases;
  - index injections and taps;
  - the Loader's failed-fiber cases, which here are a failed start;
  - "no origin before binding", since a `WebServer` exists only once
    bound;
  - "closes the listener when disposal lands while the TLS material is
    still being read", which is TLS.

### Where it differs from dsh

- **Not ported:** TLS, gzip, index injections and taps, and Node's
  keep-alive and request timeouts (open ends).
- **A handler returns its response** rather than writing a
  `ServerResponse`, and an upgrade handler answers with a response rather
  than writing to the raw socket.
- **A route's removal is keyed by registration,** not by path.
- **A failed upgrade handler gets no response at all.** That is dsh's
  destroy. A refusal must be an answered status.

## HTTP ingress, step 2: identity and startup

This step ports Karaka's `KarakaIdentity` (`identity/src/index.ts`,
`records.ts`) into `karaka-identity`, and `transport-http`'s
`karakaStartup` (`startup.ts`) as `karaka-startup`. `ask` and `chat`
admit their owner through the real lifecycle now. `session-reference.ts`
waits on dsh's session-reference resolver (open ends).

### Where owners live: nowhere durable

Karaka's authority is process-local over unchanged dsh sessions, and its
package says so. The owner is in neither the session header nor any
session event:

- a chat is reserved, bound and acknowledged in memory;
- after a restart the ingress calls `restore(id, owner)` for a stored
  root, once the application has verified access;
- children inherit through `parentSession`.

So Play This Life's stored sessions read exactly as before, and nothing
is ported for storage. The binding a record keeps is the header's
immutable fields: `id`, `createdAt`, `cwd`, `parentSession`, `isSeeded`,
`origin`, `delegationDepth` (0 when absent) and `agentPreset`. A session
whose header differs is "not the one bound".

### `KarakaIdentity` (`authority.rs`, `records.rs`)

- **`with_chat_lock(id, operation)`** runs operations on one chat in
  order. Each chat has a FIFO `tokio` mutex, dropped once no one waits.
  Other chats run meanwhile. A closed authority refuses.
- **`reserve`, `bind`, `mark_ready`, `restore`, `authorize`,
  `authorize_session`, `owner_of_session` (`ownerOf`), `owner_of_id`,
  `owner_of_cached_session` (`ownerOfCached`) and `close`** keep Karaka's
  logic branch for branch.
  - `reserve` returns `Reservation::Create` or `Reservation::Existing`.
  - A failed, unpublished attempt may be reserved again.
  - `bind` checks a child's parent owner.
  - `mark_ready` gives a child that inherits its owner no record.
  - A lookup refuses a reserved record.
  - The lineage walk refuses a cycle.
- **Every `IdentityError` text and code is Karaka's:**
  - `Chat is not owned by this caller`
  - `Chat has no bound authority`
  - `Acknowledged chat data is missing`
  - `Chat parent is unavailable`
  - `Chat parent has no application owner`
  - `Chat has no durability provider`
  - `Flushed chat data is unavailable`
  - `Chat source does not match its authority`
  - `Chat is unavailable for restoration`
  - `Only application root chats can restore ownership`
  - `Chat has no application authority`
  - `Cyclic chat lineage`
  - `Karaka authority is closed`
- **The seams.**
  - It observes a session through `SessionStore::get`, then
    `SessionPersistence::stat`.
  - `mark_ready` flushes through `SessionStore::flush`, whose `false` is
    Karaka's "no durability provider", then checks the stored header.
  - Both seams exist, so nothing was missing.
  - Persistence is optional (`KarakaIdentityPlugin::new` versus
    `with_persistence`). Without it, only live sessions are observed, and
    a chat can't be acknowledged or restored, which Karaka's messages say.
- **Session ids, and sessions.** Karaka's methods take a `Session`; the
  Rust ones take `&Session` where Karaka takes one, and `&SessionId`
  where it takes an id.
  - `SessionOwners` is now implemented by `KarakaIdentity` too. It takes
    a session id: a live session's own lineage, otherwise what is
    observed or seen of it.
  - mcp-application reads it unchanged.
  - `InMemorySessionOwners` stays, for hosts and tests without the
    lifecycle.
- **`KarakaIdentityPlugin`** provides `KarakaIdentity`, and the same as
  `dyn SessionOwners`. It requires the session store, and the
  persistence port with `with_persistence`. It scans nothing at start,
  as Karaka's mounts "without startup Session enumeration". The kernel
  has no teardown, so `close` is the host's.
- **Departures:**
  - A failed flush or `stat` is an `IdentityError` with code
    `unavailable` and the storage error's message. Karaka lets the
    storage error itself propagate, and `IdentityError` here carries
    only a code and a message.
  - `close` waits for each chat's admitted operations by taking its lock
    in turn, where Karaka awaits its promise chains.

### `karakaStartup` (`karaka-startup`)

- Karaka's gate waits for the launcher's `appReady`, then audits the
  Loader: every enabled entry must be active, or it logs `Karaka startup
  failed:` and exits 1.
- The kernel starts every plugin or fails as a whole, so
  `Runtime::start` returning is the audit passing. A failed plugin fails
  the start with its own error.
- `KarakaStartup` is closed until the host `commit`s it, and `withdraw`
  closes it again for shutdown. `KarakaStartupPlugin` provides it.
- `STARTING_STATUS` (503), `STARTING_CONTENT_TYPE` and `STARTING_BODY`
  (`{"code":"STARTING","message":"Application is starting"}`, as
  `JSON.stringify` writes it) are what step 3's routes answer while it
  is closed.
- `karaka serve` mounts it, commits once `Runtime::start` returns, and
  withdraws before closing the server.

### The binary

`ask` and `chat` admit the owner of the three variables through the
lifecycle, in `chat::admit`, under `with_chat_lock` and before the agent
opens:

- **With `KARAKA_SESSIONS` and the chat already stored,** it calls
  `restore`. The operator who set the variables is trusted, since no
  application is there to verify access (open ends).
- **Otherwise** it calls `reserve`, then makes the session. A chat with
  `KARAKA_SESSIONS` makes it through `DurableSessions::open`. `ask`, and
  `chat` without storage, make it as the loop's `open` would, named for
  its preset through the composer. Then it calls `bind`, and with storage
  `mark_ready`, which flushes and checks the stored header.
- **Without storage,** the record stays bound, which is enough for every
  lookup.
- **Errors** read `the session's owner: <Karaka's message>`.

Two changes went with it:

- `KarakaIdentityPlugin` replaces `SessionOwnersPlugin`, with
  persistence when `chat` has `KARAKA_SESSIONS`.
- The JSONL and durable-sessions plugins now sit right after the session
  projections in `loop_plugins`, not at the end of the list. At the end,
  the authority, which requires the persistence port, and with it the
  application endpoint, started after the presets, whose policy then saw
  an unsettled catalog. The new CLI case caught it, and the fragility is
  an open end.

### Tests

- **19 new.**
- **Ported** from `authority.spec.ts`, `records.spec.ts` and
  `plugin.spec.ts` (16 cases), with a stored-header stand-in for
  persistence and a flush listener that stores the live header, as
  Karaka's `helpers.ts` does:
  - foreign owner components;
  - a restart needing explicit restoration, with nothing opened or listed;
  - missing, unpublished and child sessions not restored;
  - child inheritance and a conflicting reservation;
  - an explicitly reserved child;
  - changed stored or live fields;
  - a stored header disagreeing with a live session;
  - per-chat serialization through a failure;
  - reservations failing closed, and a retry;
  - missing acknowledged data and bad bindings;
  - cyclic lineage;
  - the three `mark_ready` failures;
  - close waiting for admitted operations;
  - both record cases;
  - the plugin.

  Sessions Karaka makes with `Session.create` outside the store are made
  in a second store here.
- **From `startup.spec.ts`, 2:** the gate opens only on commit and
  closes on withdrawal; a failed plugin fails the start, so nothing
  commits.
- **CLI, 1:** a stored chat with an owner is acknowledged on its first
  run and restored on the next, and both runs offer the application's
  tool. The ownership tests from mcp-application step B pass through the
  real lifecycle too.
- **Skipped:**
  - Karaka's `startup.spec` cases for missing launcher services, the
    Loader audit of pending, inactive and unimportable entries, and
    throwing `disabled` expressions. The kernel has no Loader.
  - `session-reference.spec.ts`, which waits on dsh's resolver.

## HTTP ingress, step 3: the application routes

This step ports Karaka's `@karaka-ai/transport-http` backend half
(`index.ts`, `application.ts`, `application-state.ts`, `http.ts`) as
`karaka-transport-http`. The wire is `@karaka-ai/sdk`'s `protocol.ts`, read
from Play This Life's installed `0.1.2-alpha.7`. Its `protocol.js` and
`client.js` are identical to the `0.1.2-alpha.5` Karaka's workspace pins.
dsh's `agent-default-model` (dsh-v4, from the scratchpad clone) is ported
as `karaka-agent-default-model`, and a minimal `karaka-session-query`. The
browser half is step 4.

### The three services Karaka lacked

- **`agentDefaultModel`** (`karaka-agent-default-model`):
  - `AgentDefaultModel::current_selection()` gives `{ provider, model,
    reasoningEffort? }`. In the binary that is the route, `KARAKA_MODEL`
    and `KARAKA_EFFORT`.
  - The volatile, settings-backed config and `saveSelection` wait on a
    settings service (open ends).
  - The `llm` calls the routes make map onto Karaka's `ModelRegistry`:
    - `listProviders` becomes `list_providers`, the registered routes.
    - `resolveCallConfig` becomes `resolve_call_config`. It refuses an
      unregistered provider with dsh's `no adapter registered for provider
      "x"` (`NO_ADAPTER`), and an effort Karaka can't send with dsh's
      `UNSUPPORTED_REASONING_EFFORT` message.
    - No Karaka equivalent: the exact model's check, the default-effort
      fill, and `resolveModelInfo` (input modalities). Karaka's models
      publish no catalog (open ends).
- **`sessionQuery`** (`karaka-session-query`): only `observeSession(id,
  { projectionMode: 'none' })`.
  - It reads the live session, or reads a stored one cold through a read
    handle, without opening or repairing it.
  - `session "x" not found` is `SESSION_QUERY_SESSION_NOT_FOUND`, which
    the routes expose as 404 `CHAT_NOT_FOUND`.
  - The rest of dsh's session query is still to port.
- **`sessionPersistence`** already existed.
  - New: `DurableSessions::open_with(id, cwd, prepare)`, so a new chat's
    header names its preset (dsh: `agents.create`'s `meta.agentPreset`).

### New in the agent and the loop

- **`Agent::interrupt(cause)`** stops the running turn and keeps the
  queue. That is dsh's `cancel(..., { keepInbox: true })`, which the
  `cancel` route uses. The default is `cancel`.
- **`Agent::select_model(ModelSelection)` and `model_selection()`.**
  - The loop's agent keeps a selection, and its requests go to the
    selection's route, model and effort instead of the loop's config.
  - It is dsh's `ModelSelectionRef` and `installModelSelection`. An effort
    Karaka has no level for isn't sent.
  - `ModelSelection` is in `karaka-agent`.

### The controller (`controller.rs`, from `application.ts`)

Every operation on a chat runs under `KarakaIdentity::with_chat_lock`.

- **`list_agents`** gives each usable preset as `{ id, name (the id when it
  has none), description? }`; with no presets, `[]`.
- **`prepare`.**
  - A chat with a known owner is authorized.
  - A stored chat with none is restored to the caller, after the preset
    check.
  - A new one passes.
- **`create`.**
  1. `prepare`.
  2. Another preset already is `session/conflict` (`Chat already uses
     another Agent preset`).
  3. `reserve`. An existing chat is activated. A new one:
     - checks the preset is usable, with its `agent-preset/*` code;
     - makes the session through `open_with`, named for the preset;
     - is bound, its agent opened, and its selection installed.
  4. `markReady`.
  5. It answers `{ chatId, agentId }`.

  Without presets it fails with `Application creation requires Agent
  presets`.
- **`activate`.**
  1. `prepare`, then `authorize`.
  2. A live agent must be one this controller opened (`Agent is owned by
     another controller`, `session/conflict`).
  3. A cold chat is resumed through `DurableSessions::open`, then
     `authorizeSession`. Its agent is opened with its recorded preset,
     and its selection installed.

  With no preset: `Application Session has no resolvable Agent preset`.
- **`install_selection`** picks the pending selection, else the last used,
  else the default. One whose provider isn't a registered route falls to
  the default (open ends).
- **`prompt`.**
  - A request id already admitted is a duplicate, by the application
    state over the chat's events.
  - Otherwise these are checked:
    - the selected provider must be registered (`Selected model provider
      is unavailable`, `session/model-unavailable`);
    - an image part is refused (`Image attachments are unavailable`,
      `session/attachment-invalid`), since there is no attachment store.
  - The text parts are queued as one user message, its source `{ kind:
    'user', rpcId: requestId }` and a random UUID id.
  - `markReady` flushes the queued message before the receipt `{
    accepted, duplicate }`.
- **`cancel`** calls `interrupt(User)` and answers `{ accepted: true }`.
- **`select_model`.**
  1. `resolve_call_config`.
  2. It appends `model/selection` with `{ provider, model,
     reasoningEffort? }`.
  3. It sets the agent's selection and calls `markReady`.
  4. It answers `{ selected }`.
- **`events`**: `prepare`, `authorize`, then the session query's events.
- **`follow`.**
  1. It subscribes before reading the snapshot.
  2. The snapshot is the header, the events, and the cursor, which is the
     last seq or -1.
  3. Then each durable event comes once: one at or below the cursor is
     skipped, a gap fails with `Application event stream lost sequence
     continuity`.
  4. Text deltas come at the log's cursor; one below the follow's cursor
     is skipped.
  5. The owner is authorized again before each delivery.

### The application state (`state.rs`, from `application-state.ts`)

The fold is Karaka's:

- request ids come from `user/message` and `agent/inbox/spliced` messages
  with `source.kind === 'user'` and an `rpcId`, each once;
- `model/selection` sets the pending selection;
- `request/header` sets the last used, without an adapter-default effort,
  and consumes a pending selection it matches.

Karaka keeps it as the `karakaApplication` projection; here it is folded
from the events when read (open ends).

### The routes (`routes.rs`, `wire.rs`, `error.rs`, from `index.ts` and `http.ts`)

- **One prefix route at `path`**, default `/v1`. A bad path fails with
  `transport-http path must start with / and have no trailing slash`.
- **The order of checks:**
  1. The startup gate: 503 with `STARTING_BODY` before `commit`.
  2. `ServerAuth::authenticate` on the `Authorization` header. No match
     is 401 `{"code":"UNAUTHORIZED","message":"Invalid server
     credential"}`.
  3. The route.
- **Matching:**
  - `GET /agents` answers 200.
  - `POST /chats` answers 201.
  - `POST /chats/:id/(messages|stream|history|cancel|model|responses)`
    answers 202 for messages and 200 for the rest.
  - Anything else is 404 `{"code":"NOT_FOUND","message":"Route not
    found"}`.
  - The id is `decodeURIComponent`'d. A malformed escape is a URIError,
    so 500 `INTERNAL_ERROR`, as in Karaka.
- **Bodies** (`readObject`):
  - at most `maxBodyBytes` (default 1 MiB), counted as they arrive;
  - decoded as UTF-8 with replacement, as Node decodes;
  - parsed, and an object required.
  - Each failure is `BAD_REQUEST`.
- **Schemas** (`wire.rs`) are `@karaka-ai/sdk`'s strict Zod objects:
  - unknown keys are refused;
  - `min(1)` strings;
  - the content union by `type`, with the image `mediaType` enum and the
    optional `name`;
  - a `cursor` that is a safe integer of at least -1;
  - the respond answers' shape.

  A refusal is 400 `Invalid request`, as a `ZodError` is.
- **Responses.**
  - JSON is `application/json; charset=utf-8`, the bodies' keys in
    Karaka's order: `{ chatId, requestId, accepted, duplicate }`, `{
    chatId, agentId }`, `{ chatId, events }`, `{ accepted: true }`, `{
    selected }`.
  - `exposeError`'s table is ported whole. Every internal code maps to
    its status, exposed code and fixed message, and anything else is 500
    `INTERNAL_ERROR` `Internal server error`.
- **History and stream events** (`projectWireEvent`) come from each
  event's stored v4 JSON:
  - `user-message`, only for `source.kind === 'user'`, whose `content`
    is the whole message;
  - `assistant-message`, whose `content` is `data.message`;
  - `tool-call` with `callId`, `name` and `arguments`;
  - `tool-result` with `callId` from `data.message.source` and
    `content` `data.message`;
  - `turn-end` with `reason`;
  - nothing for other events.
- **The stream.**
  1. The follow is opened. A `cursor` past its snapshot is 400 before any
     header is sent.
  2. Then 200 with `text/event-stream; charset=utf-8`, `cache-control:
     no-cache, no-transform` and `connection: keep-alive`.
  3. The snapshot's records after the cursor, then `{ type: 'snapshot',
     cursor }`.
  4. Then each frame, as `data: <JSON>\n\n` over a channel body.
  5. Interactions:
     - those pending for the chat and owner are replayed;
     - live ones come through the chat's subscription;
     - each is buffered until the stream's durable cursor reaches its own,
       and deduplicated by id.
  6. A failure after the headers is an `{ type: 'error', code, message }`
     event, then the end. The peer leaving ends the writer, and with it
     the follow's subscription.
- **Questions** (`questions.rs`, `handleQuestions`, default true).
  - The transport is a `UserQuestions` answerer.
  - A question from an agent whose session has an application owner
    becomes a pending interaction: a random UUID, at the log's cursor,
    published as `interaction-required` with the questions' JSON.
  - It is answered once through `responses`. A missing interaction, or
    one for another chat or owner, is 403 `CHAT_FORBIDDEN` (`Interaction
    is not pending for this chat`).
  - A cancelled request takes it back.
  - Other questions go down the chain.
  - Approvals reach only browsers in Karaka (`browserEvents`), so they
    come with step 4.
- **Live delivery** (`hub.rs`):
  - one `SessionListener` fans each appended event out to its chat's
    follows;
  - an `AgentOpenHooks` listener subscribes every agent's frames, and
    forwards its text deltas.

### The binary

- **An `application-http` row** (or `@karaka-ai/transport-http`) in
  `KARAKA_PLUGINS` takes `path`, `handleQuestions` and `maxBodyBytes`.
- **Its browser fields** are checked as Karaka checks them:
  - origins required;
  - non-blank presets required;
  - paths disjoint.

  Then they are left unmounted, with a warning on stderr. I chose the
  warning over refusing, because ignoring them withholds routes and
  exposes nothing, and it lets Play This Life's own row, which sets
  `browserPath`, serve its backend routes now.
- **A row's `inject`** (Play This Life's row has one) is accepted and
  ignored: the kernel orders plugins by what they require.
- **The row needs:**
  - a `server-auth` row, checked when the file is read;
  - `KARAKA_SESSIONS`, because a chat is acknowledged only once stored.
    It is checked at start, with `... the application-http row needs
    KARAKA_SESSIONS: a chat is acknowledged once it is stored`.
- **`loop_plugins` takes a `Mode`: `Ask`, `Chat`, or `Serve(listen)`.**
  - `chat` and `serve` keep sessions in `KARAKA_SESSIONS`.
  - `Serve` mounts the webserver, the startup gate, and, with the row,
    the session query, the default model and the transport.
  - `serve` closes the durable sessions after the server on shutdown.
- **Usage** describes the row.

### Working directory

The per-session turn lock is now freed once no one holds or waits on it,
as dsh frees the chain with its session. `serve` opens many sessions, so
this was the open end to close now.

### Tests

- **18 new.**
- **`karaka-transport-http`, 12:**
  - The routes over a real runtime and loopback HTTP (8): a scripted
    model, two presets, JSONL sessions in a temporary directory, the
    identity, a fixed credential.
    - the startup gate and credentials, with exact bodies;
    - bad bodies, a malformed escape, a multibyte body at the limit;
    - create, conflict, foreign owner and unknown preset; a live follow
      through a prompt to `turn-end` with text deltas; duplicate receipts;
      history; the cursor checks;
    - cancel and model selection, the next request going to the selected
      model, an image refused;
    - an unavailable default provider;
    - a cold chat restored and resumed after a restart, its receipts
      kept;
    - a question published, refused to a foreign owner and another chat,
      answered once, and replayed to a later stream;
    - questions going down the chain without `handleQuestions`.
  - `exposeError`'s whole table, the schemas, and the application-state
    fold.
  - `decodeURIComponent`.
- **Elsewhere:**
  - `agent-default-model` (2);
  - `session-query` (1);
  - the working-directory lock (1);
  - CLI (2): `karaka serve` with a scripted Anthropic server: list
    agents, create, refuse a bad credential, follow, prompt, read the
    text deltas to `turn-end`, read the history, and shut down cleanly
    with the chat stored. Also the row's startup errors.
- **Skipped,** with reasons in each file's header:
  - the browser and approval cases (step 4);
  - the attachment-store cases;
  - disposal;
  - the controller-stub failures a real controller can't produce;
  - `http.spec`'s Node stream mechanics.

### Where it differs from Karaka

- **Images are always refused,** with no attachment store.
- **Model checks are limited to the registry,** with no model catalog.
- **The application state is folded on read,** not projected.
- **A last-used selection is matched by provider name.**
- **An ordinary operation runs to its end** when its client leaves.
- **There is no transport disposal.**

All six are in open ends.

## HTTP ingress, step 4: browser access

This step ports Karaka's `@karaka-ai/browser-auth` (`src/index.ts`) as
`karaka-browser-auth`, and the server half of `transport-http`'s browser
access (`browser-routes.ts`, `browser-socket.ts`, the browser parts of
`index.ts` and `application.ts`'s `authorizeBrowser`) into
`karaka-transport-http`. The HTTP ingress is complete.

`browser.ts` is the browser's own client, which Play This Life's frontend
imports from `@karaka-ai/transport-http`. It stays TypeScript. Its frames
are the contract the server here speaks, and they are matched to it.
`@karaka-ai/sdk` has no browser client.

### Credentials (`karaka-browser-auth`)

- **The choice: ring plus a small SPKI parse, not a JWT crate.**
  - jose's `jwtVerify` makes many checks. A JWT crate makes its own, with
    defaults that differ: leeway, `nbf` handling, accepted algorithms. So
    the checks are written here, one for one, and ring only verifies
    signatures.
  - **Cost: no new crates.** ring is already in the tree. The new code is
    a DER reader for SPKI (about 100 lines) and base64.
  - **Verifiers:** ES256 is ring's `ECDSA_P256_SHA256_FIXED` (JOSE's raw
    `r || s`), RS256 is `RSA_PKCS1_2048_8192_SHA256`, and EdDSA is
    `ED25519`.
- **Keys** (`importSPKI`):
  - a `PUBLIC KEY` PEM, else jose's `"spki" must be SPKI formatted string`;
  - the key type must be the algorithm's: P-256 `ecPublicKey` for ES256,
    `rsaEncryption` for RS256, Ed25519 for EdDSA;
  - an RSA key under 2048 bits gets jose's `RS256 requires key
    modulusLength to be 2048 bits or larger`, at import rather than at
    verify;
  - Ed448 has no ring verifier (open ends);
  - duplicate ids get Karaka's `browser-auth: verification key ids must be
    unique`.

  Every key imports before the service is provided, so a bad one fails
  the start.
- **`jwtVerify`, check for check, with Karaka's options:**
  - three compact segments, base64url;
  - a JSON-object protected header;
  - `crit` only as `["b64"]`, and an unencoded payload refused (`JWTs MUST
    NOT use unencoded payload`);
  - `alg` among the configured keys' algorithms;
  - Karaka's resolver: the `kid`'s key, with exactly its algorithm;
  - the signature over `protected.payload`;
  - a JSON-object payload.
- **`validateClaimsSet`, with no clock tolerance:**
  - required presence, which a JSON `null` passes, for Karaka's claims
    plus jose's `iss`, `aud` and `iat`;
  - `iss` equal;
  - `aud` a string equal to the audience, or an array holding it;
  - `iat`, `nbf` and `exp` numbers if present;
  - `nbf` not after now;
  - `exp` after now;
  - `iat` not in the future;
  - age at most `maxTokenAgeSeconds`.

  "Now" is epoch seconds, floored.
- **Karaka's post-checks:**
  - `applicationId` is this deployment's;
  - `tenantId`, `userId` and `chatId` are non-empty strings;
  - finite `exp` after `iat`, by at most `maxTokenAgeSeconds`.
- **Results.** Every failure is no caller. jose's JOSE errors are the
  only failures verification has, so there is no thrown case.
  `check(token, now)` says which of jose's error classes failed, for
  tests. `BrowserCaller` has `owner`, `chat_id`, and `expires_at` in ms.
- **The config.** `BrowserAuthConfig::from_json` reads Karaka's row:
  - `applicationId`, `issuer`, `audience`;
  - `maxTokenAgeSeconds`, 1 to 2147483;
  - `keys`, at least one, each with an `id`, `algorithm` and SPKI PEM
    `publicKey`.

  `BrowserAuthPlugin` provides `BrowserAuthentication`.

### The WebSocket (`ws.rs`): hand-rolled, not tokio-tungstenite

- **Why:** tungstenite isn't in the tree, and the server side of RFC 6455
  that `ws` exercises fits in one file with every case visible.
- **Cost: no new crates.** SHA-1 for the accept key comes from ring.
- **What it does:**
  - the handshake: `Sec-WebSocket-Accept`, and ws's key check
    `/^[+/0-9A-Za-z]{22}==$/`;
  - versions 13 and 8, else 400 `Bad Request`, as ws's `abortHandshake`;
  - masked client frames;
  - fragmentation;
  - ping answered with pong;
  - the close handshake: the peer's close is echoed, and a close is sent
    then the peer's reply awaited, up to ws's 30 s;
  - close codes validated;
  - the payload limit, `maxPayload` = `maxBodyBytes`, counted over a
    message's data frames: 1009 with no reason, as ws closes;
  - invalid UTF-8 is 1007;
  - protocol errors are 1002.
- **What it leaves out:** `perMessageDeflate`, which ws's server leaves off
  by default.
- **"Terminate"** drops the connection with no close frame, which a client
  sees as 1006.
- **Cancel safety:** frames are read by a task of their own, so a frame is
  never cut mid-read.

### The browser routes (`browser.rs`)

- **`BrowserConfig`** holds `browserPath`, `browserOrigins`,
  `browserAgentIds`, `browserMethods` (default all six), `browserEvents`
  (default both) and `browserHeartbeatMs` (default 15000).
  - Karaka's checks keep their errors: `Browser transport requires
    explicit origins`, `Browser transport requires explicit Agent
    presets`, `Browser and backend paths must be disjoint`,
    `browserHeartbeatMs must be a positive safe integer`.
  - An unknown method or event is refused too, where Zod's enum refuses
    it.
- **HTTP, in Karaka's order:**
  1. 503 `STARTING`.
  2. An `Origin` that isn't listed is 403 `ORIGIN_FORBIDDEN`. Every later
     answer carries `access-control-allow-origin: <origin>` and `vary:
     Origin`.
  3. `OPTIONS` answers 204, with `access-control-allow-methods: POST` and
     `access-control-allow-headers: authorization,content-type`.
  4. The `Authorization` bearer (the server-auth parse) must verify, else
     401 `UNAUTHORIZED` `Invalid browser credential`.
  5. Anything but `POST` is 405 `METHOD_FORBIDDEN` `POST required`.
  6. The body, at most `maxBodyBytes`.
  7. Then `events`, `result`, or a mounted method. Anything else is 403
     `METHOD_FORBIDDEN` `Browser method is unavailable`.
- **Results and failures:**
  - a result is `{"ok":true,"value":…}`;
  - a failure is `{"ok":false,"error":{"code","message","details":{}}}`;
  - `forbidden` and `CHAT_FORBIDDEN` are 403 `gateway/forbidden`;
  - `BAD_REQUEST` is 400 `gateway/bad-request`;
  - anything else is 500 `gateway/internal` `Browser operation failed`.
- **The methods** take the owner from the signed claims:
  - `applicationAgents`: the agents, filtered to `browserAgentIds`;
  - `applicationCreate`;
  - `applicationPrompt`;
  - `applicationHistory`: the raw stored events, not projected;
  - `applicationCancel`;
  - `applicationFollow`: SSE of `{ok, value}` frames.

  Their bodies are the SDK schemas without `tenantId` and `userId`,
  strict, so an owner field is 400.
- **`authorizeBrowser`** (controller), called by `prepare` for every
  browser request:
  - the caller's signed chat must be the target, and its owner the
    address's (`Browser credential does not authorize this chat`);
  - a known owner must be the caller (`Chat is owned by another caller`);
  - a requested preset must be allowed (`Browser Agent preset is
    unavailable`);
  - the stored and live headers must be a root of an allowed preset
    (`Browser target is not an allowed root chat`);
  - another preset is `session/conflict`.
- **Follow frames** are `application.ts`'s `FollowFrame`:
  - `{ type: 'snapshot', header, hasMore: false, projections: { asOfSeq,
    values: {} }, cursor, records: [{ type: 'event', event }] }`;
  - `{ type: 'event', event }`;
  - `{ type: 'text-delta', cursor, text }`.

  Events are their stored v4 JSON, and the header is dsh's in-memory
  shape with `version` (open ends: its key order).
- **Interactions:**
  - With `browserEvents`, the transport is an approval answerer and a
    question answerer, registered before the backend one, as Karaka
    prepends them.
  - A request from a root of an allowed preset with an application owner
    goes to that owner's channels on that chat:
    - `{ type: 'interaction', eventId, chatId, event, request }`;
    - an approval's request is `{ agent: { id }, toolName, reason?, callId?
      }`;
    - a question's is `{ agent: { id }, questions }`.
  - With no recipient it goes down the chain. A recipient's `result`
    either answers (an approval outcome, or a strict answer), or
    delegates, and once every recipient has delegated the chain goes on.
  - However it ends, every channel of the chat and owner gets `{ type:
    'cancel', eventId }`.
  - A cancelled request is `Interaction cancelled`.
  - A channel that leaves stays out of `recipients`, and a pending
    interaction replays to the same owner and chat when they join again.
- **`result`** checks, before and after authorizing the chat:
  - the channel by `clientId`, its owner and chat the caller's;
  - the interaction's chat and owner;
  - that the channel is a recipient.

  Else 403 `CHAT_FORBIDDEN` (`Interaction is unavailable to this caller`).
  An invalid value is 400. It answers `{"ok":true,"value":null}`.
- **`events`**: SSE of the channel's events, opening with `{ type:
  'ready', clientId, host: { home } }`, where `home` is `$HOME`, as
  `os.homedir()` reads it.
- **The socket** at `<browserPath>/socket`:
  - **Refusals:** 503 while starting; 403 for an unlisted or missing
    origin, both with `connection: close`; then ws's handshake checks.
  - **Authentication:**
    - the first message must be `hello` within two heartbeats, else 4401
      `Authentication timed out`;
    - a bad credential is 4401 `Invalid browser credential`;
    - a refused admission is 4403 `Chat access is forbidden` or 4500
      `Browser operation failed`;
    - then `ready` with `heartbeatMs`, and pending interactions.
  - **Messages** are checked strictly:
    - `hello`, `follow { id, chatId }`, `stop { id }`, `pong`;
    - a binary frame, bad JSON or an unknown type is 4400 `Invalid
      message`;
    - another message before or during authentication is 4400
      `Authenticate first`;
    - a second `hello` is 4400 `Already authenticated`;
    - a reused follow id is 4400 `Duplicate follow id`.
  - **Follows** send `{ type: 'frame', id, result: { ok, value } }` frames
    from the snapshot on, failures as `result: { ok: false, error }`. Then
    `{ type: 'end', id }`, which `stop` also produces. A disabled
    `applicationFollow` is a `gateway/forbidden` frame.
  - **Heartbeat.** Every `browserHeartbeatMs` the server sends `{ type:
    'ping' }`. A client that sent no message during the interval is
    terminated. The timers are polled first, so a hello timer due with a
    heartbeat wins, as Node fires the earlier-made one.
  - **Expiry** closes with 4401 `Browser credential expired`.
  - A socket closed during admission never becomes a recipient: its
    admission is dropped with it.

### The binary

- **A `browser-auth` row** (or `@karaka-ai/browser-auth`) takes Karaka's
  config, PEM included, and its keys import when the file is read.
- **The `application-http` row's browser fields** are read, checked and
  mounted. The step 3 warning is gone.
- **`browserPath` needs a `browser-auth` row.** This is checked when the
  file is read. Karaka would instead answer each browser request 500
  (`Browser authentication is not configured`).
- **The usage text** describes both.

### Tests

- **22 new.**
- **`karaka-browser-auth`, 7**, from `authentication.spec.ts`:
  - the owner, chat and expiry;
  - the 13 denied claims, plus `nbf`, a non-number `iat`, and an audience
    array;
  - the exact chat;
  - malformed tokens, an unknown kid, another key's signature, no kid,
    `alg: none`, an unknown `crit`, an unencoded payload, an array
    payload;
  - duplicate ids and invalid keys;
  - RS256, Ed25519 and a kid for another algorithm;
  - the row config.

  RS256 uses a token signed once offline. Its private key was not kept
  (`tests/fixtures/README`).
- **`karaka-transport-http`, 14**, over loopback HTTP and a real
  WebSocket (the client is the same codec, masking):
  - origins, preflight, credentials, POST only, and an unknown method;
  - signed owners: refused owner fields, another chat, another preset,
    prompt, raw history, cancel, `result` for a missing interaction, a
    foreign user;
  - the HTTP follow's full snapshot frame;
  - a disabled method, over HTTP and the socket;
  - the config's checks;
  - socket refusals while starting and from other origins;
  - first messages, credentials, a repeated hello, and a forbidden chat;
  - 1009;
  - follows through a live prompt, stop, and a duplicate id;
  - ping and pong, and a silent client terminated;
  - the hello timeout and expiry;
  - a question delivered, replayed after reconnecting, a bad answer, a
    foreign user, answered once, cancelled; then an approval in an open
    turn, an invalid outcome, `allowed-once`, cancelled;
  - a question waiting until both `events` channels delegate;
  - the socket's client-message parse.
- **CLI, 1:** `karaka serve` with a `browser-auth` row and an ES256 key.
  A browser creates its chat over HTTP, follows it over the socket,
  prompts, and reads the text deltas to `turn/end`.
- **Skipped,** with reasons in each file's header:
  - `browser.spec.ts`, the browser's client;
  - disposal;
  - the controller-stub failures;
  - the absent Node request URL;
  - a JSON operation cut at expiry.

### Where it differs from Karaka

- **Ed448 keys aren't taken** (open ends).
- **A short RSA key fails at import.**
- **A JSON browser operation runs to its end** past expiry (open ends).
- **A missing `browser-auth` row fails the start.**
- **Unknown methods or events in the config are refused** when the file
  is read.

## Session storage in Postgres

This step ports Play This Life's own `session-postgres` plugin
(`karaka/plugins/session-postgres`: `index.mjs`, `store.mjs`,
`provision.mjs`) as `karaka-session-postgres`. The tables are the ones
Play This Life's declarative schema and migrations make
(`supabase/schemas/public/tables/karaka_sessions.sql` and
`karaka_events.sql`; `20260923000000_add_karaka_postgres_sessions.sql`
and `20260924000000_karaka_alpha5_inherited_events.sql`). The handle
contract is dsh's `session-persistence` (`storage-contract.ts`). In
production, Play This Life keeps its sessions here, so a Node runtime
and this one can read the same tables during a switchover.

### Dependencies

- **tokio-postgres `=0.7.18`** (2026-06-12), without default features
  but `runtime`. It brings postgres-protocol 0.6.12 and postgres-types
  0.2.14 (same day).
- **No rustls connector crate.** tokio-postgres-rustls 0.14 pulls in
  `x509-cert` for channel binding, which postgres.js doesn't do. The
  connector is about 80 lines in `tls.rs`, on what is already in the tree:
  rustls `=0.23.46` (aws-lc-rs), tokio-rustls `=0.26.6` and
  rustls-native-certs `=0.8.5`, pinned to the locked versions. ring gives
  SHA-256 and the random password.
- **Cost: 38 new crates in the lock, 30 compiled on Linux.** They are:
  - RustCrypto's `sha2`, `hmac`, `md-5` and `digest` stack, for SCRAM and
    MD5 auth;
  - `stringprep` with three unicode crates;
  - `whoami`, `phf`, `parking_lot`, `async-trait`, `byteorder`,
    `fallible-iterator`, and `base64` 0.22 (0.23 is already in the tree).

  The other eight are other platforms' `whoami` dependencies.
- **Two crates pinned back to clear the two-week rule:** `sha2` 0.11.1
  (0.11.2 is from 2026-11-25) and `const-oid` 0.10.2 (0.10.3 is from
  2026-11-10). Every other new crate was published before 2026-11-14,
  checked through the crates.io API.
- **Binary:** the release `karaka` grows from 22.3 MB to 24.9 MB.

### The store (`store.rs`, from `store.mjs`)

- **The checks before connecting**, in the plugin's order and words:
  - `Use a Postgres connection URL.`;
  - `Karaka requires verified TLS outside loopback.` (`localhost`,
    `127.0.0.1`, `[::1]`);
  - `Karaka requires a direct connection or the Supabase session pooler on
    port 5432.` (`.pooler.supabase.com` on 6543);
  - `Invalid Postgres storage identifier.`, for schema, prefix and role,
    each against `/^[a-z][a-z0-9_]{0,39}$/`.

  The URL's parts are taken as WHATWG's `new URL` gives them for a
  non-special scheme: the host as written, the port as a number.
- **One connection**, with `application_name` `karaka-session-postgres`
  and a 15 s connect timeout. `statement_timeout` 30000 and
  `lock_timeout` 10000 are set as soon as it connects (see the
  differences below).
- **The login check:** `pg_roles` for `current_user` must be the
  configured role, and not super, bypassrls, createdb or createrole.
  Otherwise: `Karaka requires its restricted database login, not
  application or administrator credentials.`
- **The probe:** `select … limit 0` on both tables, naming every column
  the store reads. Nothing is installed. A missing table fails the start
  with the server's message.
- **The handover:**
  - `pg_try_advisory_lock(hashtextextended($1, 0))` with
    `schema.prefix_sessions`, the text the plugin passes, so Node's
    runtime and this one take the same lock;
  - polled every 250 ms;
  - `Another Karaka runtime owns the session store; waiting for it to
    stop.` once, and `Karaka took over the session store.` after waiting.

  Start returns before the lock is held, and every operation waits for
  it. Closing while waiting fails what waits with `Karaka session storage
  closed before taking ownership.`
- **The lost connection:** when the connection ends while the store is
  open, every later operation fails with `Karaka lost its database
  ownership connection; restart the runtime before continuing.`
- **Transactions:** one queue (a FIFO async lock), and each operation is
  `begin isolation level repeatable read`, the work, then `commit`, or
  `rollback` on failure. A closed store says `Karaka session storage is
  closed.`

  Statements go through tokio-postgres's `query_typed`, which, like
  postgres.js with `prepare: false`, uses unnamed statements with the
  parameter types given.
- **Reads:**
  - the session row, then the events from `seq >= from`;
  - the count against `next_seq`, and each row's `seq` and its event's
    `seq` against its place. Otherwise: `Karaka's stored event sequence
    is not contiguous.`;
  - from an offset, a count, min and max over the prefix. Otherwise:
    `Karaka's stored event prefix is not contiguous.`;
  - the header's `id`. Otherwise: `Karaka's stored session identity does
    not match.`
- **Appends:**
  - `select header, next_seq … for update`;
  - the stored header equal to the handle's, keys in any order, as
    `isDeepStrictEqual`. Otherwise: `Karaka session metadata is missing or
    does not match.`;
  - the seqs continuing `next_seq`, within 2^53 − 1. Otherwise: `Karaka
    append conflicts with the stored event sequence.`;
  - inserts of 1000 rows at a time;
  - `next_seq` and `revision + 1`, in the same transaction.

  An empty batch runs no transaction.
- **Create** inserts the header, and a unique violation (23505) is
  `AlreadyExists`, as `index.mjs` maps it.
- **Revisions:** `sha256(host/user + path/schema/prefix)` in hex, `:`
  incarnation `:` revision. Stat and list read them; list is ordered by
  id.

### JSON, and what a switchover sees

- **The columns are `json`**, written with parameter type `json` (OID 114),
  never `jsonb`. Postgres keeps a `json` value's text as written. So an
  escaped `\u0000` survives (tested; `event::jsonb` refuses it), and so do
  key order and number text. `JsonText` writes a value's text as the
  parameter, and `RawJson` reads a column's text. serde_json reads it with
  `preserve_order`.
- **What Node writes is read faithfully here.** Keys come back in their
  order, and numbers as they were written. One exception: a lone
  surrogate, which `JSON.stringify` writes as `\udXXX`, isn't a Rust
  string, so such a row doesn't read. It is corruption, never a silent
  change.
- **What Rust writes, and how it compares with Node's text.** Node writes
  `JSON.stringify` of its in-memory header and event.
  - **The header**, in `SessionStore.prepare`'s order: `version`, `id`,
    `createdAt`, `cwd`, `parentSession`, `isSeeded`, `origin`,
    `delegationDepth`, `agentPreset`. `delegationDepth` is left out at 0,
    as Node leaves it out of a session nobody delegated.
  - **The envelope**, in `Session.append`'s order: `type`, `seq`, `time`,
    `data`, then `sourceEventSeqs` before `surfaceOp`. Karaka's own
    envelope has them the other way, so they are reordered for the row.
  - **What may differ:**
    - key order inside a typed event's `data`, which follows Karaka's
      structs, not the order Node's producer built it in;
    - floats, which serde_json writes in Rust's shortest form: `1.0`,
      `-0.0`, `1.2345678901234568e+20`, where `JSON.stringify` writes `1`,
      `0`, `123456789012345680000`. Exponents match (`1e+21`, `1e+300`).

    Both runtimes read either the same, since each parses the text. Only
    a comparison of the raw text would differ. Nothing rewrites a stored
    row; each runtime appends only its own.
  - **The header check is by value:** the handle keeps the stored header
    whole, unknown keys and all, and an append compares the row with
    that. A header Node wrote therefore matches however it is ordered, and
    keys Karaka's `SessionHeader` doesn't model stay in the row.
- **A switchover hasn't been run with Node.** Running dsh's TypeScript
  wasn't allowed, so the lock key and the JSON were checked against the
  plugin's source, not against a live Node runtime (open ends).

### The persistence (`persistence.rs`, from `index.mjs`)

- **create:**
  - dsh's `materializeCreateHeader` check;
  - `Invalid inherited event count.` for a count over 2^53 − 1, or nonzero
    on an unseeded header;
  - `AlreadyExists` while the id has a writer;
  - the insert.

  The header is stored at once: unlike JSONL, a created session is
  visible to other runtimes, and closing it unwritten leaves it stored
  and empty.
- **open:**
  - a write open claims the id first: `AlreadyOwned`;
  - `NotFound`;
  - dsh's `assertStoredId`, then `assertVersion`, as a format refusal;
  - dsh's header checks (`validateSessionHeader`'s messages);
  - `validate_stored_events` over the whole log.

  A failed or dropped open gives its claim up.
- **The handle:**
  - one operation at a time;
  - `HandleClosed` and `ReadOnly` before anything waits;
  - read: `Invalid session read range.` past 2^53 − 1. A read from an
    offset is checked row by row (the new seam function
    `validate_stored_rows`, which is dsh's `validateStoredEvents` without
    a log restore, since a slice isn't a log);
  - append validates the batch before it waits its turn, so an unknown
    event type is refused at once, as the plugin refuses it;
  - flush is a transaction that does nothing, the plugin's barrier;
  - close waits, runs the barrier for a write handle, and gives up write
    ownership;
  - dropping a handle gives up ownership too.
- **The live path.** The plugin's handle buffers live events and drains
  them on the next microtask. Karaka's seam writes that path once, in
  `LiveWriter`, with a window. A handle now says its own window
  (`SessionHandle::live_window`, by default dsh's 200 ms). This one says
  zero, so an event is written as soon as the write before it is done.
- **flush** waits for the store's queue, then flushes every write
  handle. A handle that is closing counts as flushed once closed. The
  failures come together as `Karaka session flush failed.`
- **close** (the plugin's disposer) flushes, then closes the store, which
  lets the lock go.

### TLS

- `ssl: false` is allowed only on loopback, by the check above.
  Otherwise the connection requires TLS, verified. The roots are:
  - the CA given: `caEnvironment` (default `KARAKA_DATABASE_SSL_CA`), a
    PEM in which each written-out `\n` becomes a newline;
  - else `caFile`;
  - else the system's.

  An empty CA counts as none, as in the plugin.
- There is no channel binding, as postgres.js has none.
- Tested through a TLS front in the test: a CA and a leaf for `localhost`
  and `127.0.0.1`, made with `openssl` in a temp dir, the keys deleted at
  once. It covers:
  - both host names;
  - the CA from its variable with `\n` written out;
  - `UnknownIssuer` without the CA;
  - `server does not support TLS` against the plain server.

### provision (`provision.rs`, `karaka provision-postgres <out.env>`)

Small and exact, so it is ported.
- It needs `DATABASE_URL` and the path, else `Supply DATABASE_URL and a
  new output .env path.`
- The CA is `KARAKA_DATABASE_SSL_CA`, else the file in
  `KARAKA_DATABASE_SSL_CA_FILE`, with no `\n` unescaping, as
  `provision.mjs` has it.
- The connection is always verified TLS.
- The steps:
  - `The Karaka login already exists; this command does not rotate
    credentials.`;
  - 32 random bytes in hex;
  - the `postgres.<ref>` pooler suffix;
  - `KARAKA_DATABASE_URL=<url>` written to a new file with mode 0600,
    before the role, so an unknown commit still leaves the credential;
  - in one transaction: `CREATE ROLE karaka_runtime … CONNECTION LIMIT 6`
    and the three grants;
  - `Inherited privileges would expose unrelated tables.` and `The public
    schema permits unrelated table creation.`
- On success: `Created the restricted Karaka login. Credentials saved to
  <path>.` On failure: the plugin's two lines, the second `Database error
  code: <code>` for a database error, or the message otherwise.
- The password is printed nowhere. The test checks that the output
  doesn't hold it.

### The binary

- **The row:** `session-postgres`, `session-persistence-postgres` (Play
  This Life's id) or `@play-this-life/session-postgres`, with the
  plugin's config: `urlEnvironment`, `caEnvironment`, `caFile`, `schema`,
  `prefix`, `role`, `ssl`.
  - An unknown key is refused.
  - `ssl` must be a boolean.
  - Only one row may be given.
  - Play This Life's own row names the plugin by its path in `name`, which
    isn't taken; nor are its `!!js` tags.
- **Storage:** `loop_plugins` now returns where the sessions are kept
  (`Storage`: memory, JSONL or Postgres).
  - A `session-postgres` row in place of `KARAKA_SESSIONS` mounts
    `PostgresSessionsPlugin` and `DurableSessionsPlugin`, at the same place
    in the list.
  - Both at once fail every command: `…: keeps the sessions in Postgres, so
    KARAKA_SESSIONS (<dir>) must not be set too`.
  - `ask` keeps nothing, so it mounts neither (since changed: see "`ask`, as dsh's headless runner").
  - The `application-http` row's message now names the row too.
- **Closing:** `chat` and `serve` end with `Storage::close`, which closes
  `DurableSessions`, then the Postgres store. A second `serve` waiting
  for the lock takes over when the first stops. The handover log lines go
  to stderr, prefixed `karaka:`.

### Tests

- **Without `KARAKA_TEST_POSTGRES_URL`**, every database test says it was
  skipped and passes, as the inotify tests do. The workspace passes both
  ways: 1518 passed and 1 ignored (the lease holder child), with the
  variable and without.
- **Each test** makes its own schema, with Play This Life's DDL (copied
  into `tests/fixtures/tables.sql` with the schema, prefix and role as
  placeholders), and its own login with `provision`'s grants. It drops
  both in a `Drop` that runs even on a panic. The server was left with no
  test schema, role or connection.
- **`karaka-session-persistence`, 1:** `validate_stored_rows` takes a
  slice that `validate_stored_events` refuses.
- **`karaka-session-postgres`, 12 unit tests:**
  - the URL parts, the checks, the revision source, `with_login`;
  - the config and environment;
  - the CA;
  - header and event order, dsh's header checks, and Node's floats and
    surrogates;
  - provision's error text.
- **`karaka-session-postgres`, 19 integration tests** (18 need the
  database):
  - the refusals before connecting;
  - the restricted login: the admin, another name, bypassrls, createdb,
    createrole;
  - a missing table, with nothing installed;
  - create, append, read and reopen, with the stored header, an event's
    text, the cursor, revisions, and a closed store;
  - seeded counts;
  - contiguity breaks, made by the admin: a row past the cursor, an
    event's own seq, a prefix gap, a moved cursor, non-continuing seqs, a
    changed header, and a reordered header that still matches;
  - the handover: the second starts, waits and logs, then takes over when
    the first closes; the lock is checked in `pg_locks` by its key; a
    third closed while waiting gives up;
  - a lost connection;
  - an escaped NUL;
  - the live path through `DurableSessions` (written at once, the store
    flush as the barrier, close draining 50 more), and a `LiveWriter` of
    its own;
  - flush and close of the persistence;
  - TLS;
  - seven contract cases: six from the JSONL suite that hold here, and
    a newer format refused on open.

  Left out, because the plugin differs on purpose: lazy materialization,
  erasing on close, torn tails, and permissive appends of unknown types.
- **`karaka` CLI, 3, and 1 unit test:**
  - two chats carrying on in Postgres, with the rows checked by dsh's
    stream rule; `ask` storing nothing; the conflict with
    `KARAKA_SESSIONS` for `chat` and `ask`; and an admin URL refused at
    start;
  - two `serve`s handing the store over on SIGTERM;
  - `provision-postgres` through the TLS front: the usage error, the
    file and its mode, the password only in the file, the role's flags
    and grants; a `chat` signing in as the provisioned login with the
    plugin's defaults over verified TLS; a second run refused with no
    file; and a database error shown only by its code, with the file
    kept;
  - `provision-postgres`'s arguments (unit test).

  The provision test is the only one that uses `public` and the
  cluster-wide `karaka_runtime` role, and it drops them again.

### Where it differs from the plugin

- **`statement_timeout` and `lock_timeout`** are set with `SET` once
  connected. postgres.js sends them in the startup message, which
  tokio-postgres can't send. They apply the same for the whole session.
- **The URL is read by tokio-postgres to connect.** It refuses query
  parameters it doesn't know, which postgres.js would pass on as startup
  parameters. WHATWG's percent-encoding of raw characters in the user
  name or path isn't redone, which changes only the revision source.
- **The default roots** are the system's, not Node's bundled list.
- **A seeded create without a count:** the plugin refuses it, but
  `CreateOptions` can't tell "not given" from 0 (open ends).
- **Snapshots** carry no `eventCount`: the seam's `SessionSnapshot` has
  no field for it. `format_status` and `size_bytes` are `None`.
- **The background and final drain failures** aren't logged (`Karaka
  session background drain failed; buffered events retained.`, `Karaka
  session final drain failed.`). The seam's `LiveWriter` keeps the batch
  for the next drain, as it does for JSONL. There is no `session/disposed`
  to close one session's handle early (open ends).
- **`flush` skips a write open's claim.** The plugin would call `flush` on
  it and fail.
- **A transaction runs to its end** once its turn has come, even if the
  caller stops waiting, so the connection is never left inside one.
- **The handover's first log line** says "waiting" before the second
  runtime says where it listens, or after. The plugin logs from a
  background promise too.

## Application run policy

This step ports Play This Life's own `application-run-policy` plugin
(`karaka/plugins/application-run-policy`: `index.mjs`,
`usage-outbox.mjs`) as `karaka-application-run-policy`, with its row from
`karaka.cordis.yml`. It needed four things in the seams first.

### What the seams gained

- **Tool guards** (`karaka-tools`, `guard.rs`; dsh: `ToolGuard`,
  `tools.guard()`, `guardReason`, `tools/src/index.ts:725-1162`).
  - `ToolRegistry::guard(scope, guard)` returns a `GuardRegistration`
    that `remove` takes out.
  - A guard is synchronous, `Some(reason)` denies, and it can't allow.
  - Guards run only when the `tools/pre-execute` chain, and an `ask`'s
    approval, allowed, as dsh computes a denial reason from the guards
    for an allow alone. They also run when the chain is empty.
  - The denial is `Error: <reason>`, as a listener's denial is (dsh
    renders both as `materializeFinalResult` with that text).
  - Order: global first, then the chain's scopes, farthest first, each
    in the order added.
  - Guards are read live, as dsh's `AnonymousEntries` iterates its `Map`.
    A guard added by an earlier guard of the same call runs in that call.
    A layer whose last guard is removed starts a new table (dsh replaces
    its `Map` when it empties), so a replacement added then waits for the
    next call. Each table has a generation here. The lock is released
    before each guard runs, so a guard may change the guards.
  - Ported from `scoped.spec.ts`: "applies scoped guards after
    pre-execute…", "composes global guards monotonically…",
    "live-iterates a guard registered by an earlier guard", "defers a
    scoped guard that replaces the last guard in its generation", the
    guard half of "shares one token…", and one more case for presets and
    a listener's denial. Not ported: execution tokens and frozen
    arguments, which Rust's ownership covers.
- **A cancel with a reason** was already there: `Agent::cancel(
  CancelCause::Hook { reason })`. dsh logs it as `turn/end` with
  `{ kind: "aborted", cause: { kind: "hook", reason } }`, which
  `TurnEndReason::Aborted` already writes.
- **Front answerers.** `UserQuestions::answerer_first` and
  `ApprovalService::answerer_first` insert at the front of the chain. A
  later one goes before an earlier one, as Cordis's `prepend: true`
  unshifts. A browser's or terminal's answerer, added before or after,
  runs behind it. One test in each crate.
- **`KarakaIdentity::owner_of_cached_header`**, for a session listener,
  which has the session's header, not the session.
- **`ServiceCredentials`** (`karaka-server-auth`, `service.rs`): `sign(
  service, purpose)`, the token a call to a service carries.
  - `FixedServiceCredential` is the **stand-in**: one credential
    reference's value, resolved at every use, for every purpose.
  - `ServiceCredentialsPlugin::fixed(reference)` or `::with(signer)`
    provides it.
  - Play This Life's signer (`signServiceCredential("karaka", "usage")`, a
    60-second ES256 `karaka-service+jwt`) waits on the service-token
    decision, and will fill this seam (open ends).

### The plugin's hooks, here

| The plugin | Here |
| --- | --- |
| `ctx.tools.guard` | a global `ToolGuard` |
| `agent/pre-step` | a global `PreStepListener` |
| `session/event` (`turn/start`, `turn/end`) | `SessionListener::event` |
| `session/flush` | `SessionListener::flush`, for owned sessions only |
| `approval/request`, `user-questions/request`, `prepend: true` | front answerers |
| `session/disposed` | none: sessions are never disposed |
| the effect's disposer | none: plugins never unload (open ends) |
| `setInterval(5000)`, `unref` | a task, which never holds the process |

"Owned" is the plugin's `owns`: the cached owner's `applicationId` is the
configured one. A cyclic lineage, which the plugin's guard would throw
on, denies with the identity's message in the guard and counts as not
owned elsewhere.

### Behaviour, branch by branch

- **Config** (`config.rs`), in `apply`'s order and words:
  - `Application policy configuration is incomplete.` (`applicationId`,
    `usageUrl`: non-empty strings);
  - `Invalid maxSteps.` and `Invalid maxDurationMs.` (safe integers, at
    least 1; `1.0` passes, as in JavaScript);
  - `Explicit application and request-bound tools are required.` (both
    arrays).

  A list's entries that aren't strings name no tool, so they are left
  out.
- **`toolDecision`** (`decision.rs`) reads the log as JSON, with the
  plugin's JavaScript semantics (`findLast`, truthiness, strict equality):
  - tools outside `applicationTools` are allowed;
  - `Tool calls require an active turn.`;
  - `Use the current request identifier as batchId.`: the open turn's
    last user prompt's `rpcId`, which must be truthy and equal
    `arguments.batchId`;
  - `Tool call must be recorded in the active turn.`: a `tool/call` of
    this turn, id and name;
  - `This tool invocation has already ended or is ambiguous.`: the turn
    ended, the call recorded other than once, or a `tool/result` of the
    turn with a `tool-result` content block naming the call.

  That last check is dormant on dsh v4 logs: a v4 result names its call
  on the message, `message.toolCallId` (`core/session/src/index.ts:378`),
  and has no such block. It is ported as written, and a test shows it
  (open ends).
- **Dispatched once:** after an allow, every call of an owned session
  (application tool or not) is keyed `turn:callId`. A second dispatch is
  `This tool invocation was already dispatched.`
- **Steps:** before each step, the `step/start`s of the turn are counted.
  At `maxSteps` the step is rejected and the turn ends `blocked`.
  Otherwise usage is delivered beside the step, and a failure logs
  `Application usage delivery will retry.`
- **Time:**
  - `turn/start` starts a budget of `maxDurationMs`; `turn/end` clears it.
  - When it runs out, the agent is cancelled with `Application run time
    limit reached.`
  - While any question or approval of the session waits behind the front
    answerer, the clock is stopped and the time used is taken off.
  - When the last wait ends, it starts again with what is left. A
    dropped wait counts as ended.
  - The clock is `tokio::time`'s, so tests run it paused.
- **Usage** (`usageRecords`): one record per assistant message with
  `usage`, and per `compaction/summary` with `usage`, with the turn of its
  `compaction/start` when that is a number. Compaction isn't ported, so
  that branch is dormant.
  - The keys, in order: the owner's `applicationId`, `tenantId` and
    `userId`, then `chatId`, `eventSequence`, `sourceKind`, `turn`, `step`
    and `usage`.
  - A key JavaScript would hold as `undefined` isn't written.
  - Only identity and accounting go out, never content.
- **Delivery:**
  - beside each step;
  - at every flush of an owned session, as part of that flush;
  - at `turn/end`, which flushes the session (`Application usage
    checkpoint failed.` on failure), which delivers;
  - every 5 s, a retry of the outbox (`Application usage delivery will
    retry.`).

  Each session's last handed-over sequence is remembered, so a record
  goes to the outbox once per runtime. A restarted runtime sends a chat's
  whole history again, as the plugin says it does.
- **The outbox** (`outbox.rs`):
  - records are keyed `chatId:eventSequence`; a repeat replaces itself in
    its place;
  - a flush posts each in order, with `content-type: application/json`,
    `authorization: Bearer <token>` (a token signed per request), no
    redirect followed, and a 10 s timeout;
  - a status that isn't 2xx is `Usage delivery failed.` and stops the
    flush, keeping the rest.

### The binary

- **The row:** `application-run-policy` or
  `@play-this-life/application-run-policy`, with the plugin's six keys,
  plus `usageCredential`, the variable whose value each delivery sends as
  its bearer: the stand-in's reference, required, a credential reference.
  Unknown keys are refused, and the plugin's errors come with the row's
  place.
- It mounts `CredentialsPlugin` (once, shared with `server-auth`),
  `ServiceCredentialsPlugin::fixed` and `RunPolicyPlugin`. The policy's
  lines go to stderr, prefixed `karaka:`.
- `chat` flushes each turn, so its usage is delivered before the answer
  shows. `ask` didn't flush, so the process could end before the turn's
  spawned checkpoint delivered. It now ends with a flush, as dsh's
  headless runner does ("`ask`, as dsh's headless runner").

### Tests

- **`karaka-tools`, 6:** the guard cases above.
- **`karaka-user-questions` and `karaka-user-approval`, 1 each:** front
  answerers wrap the chain, the later first.
- **`karaka-server-auth`, 1:** the stand-in resolves its reference at
  every use, and says when it isn't configured.
- **`karaka-application-run-policy`, 11:**
  - config, 2: Play This Life's row, and each message in order;
  - `toolDecision` and `usageRecords`, 5: other tools, an open turn,
    recorded or not, an earlier turn's call, ended, answered (as the
    plugin reads it), recorded twice, a v4 result unseen, `batchId`
    against the latest prompt, and the exact record JSON with no
    content;
  - over the real loop with a scripted model, 4:
    - the guard: a recorded call runs; of two calls sharing an id, the
      first runs (the loop logs each call as it starts) and the second
      is ambiguous; a tool that runs its own call again gets `already
      dispatched`; an unowned chat is left alone;
    - `maxSteps` 1: the second step is rejected and the turn ends
      `blocked`, with one model call;
    - the time budget, on paused time: 2000 ms of work in a 1000 ms
      budget is cancelled with the reason; a 5 s answer then 800 ms of
      work completes; the answer then 1200 ms is cancelled; an unowned
      chat has no budget;
    - usage to a loopback endpoint: refused (500) beside the step and at
      the turn's end, then the 5 s retry delivers once the endpoint takes
      it. Every request has the exact JSON, the content type and the
      bearer. Two later flushes send nothing, the next turn sends only
      its own, and no content goes out.
- **`karaka` CLI, 1:** `karaka chat` owned by the application, with an
  `application-run-policy` row. One POST to the usage endpoint, with the
  stand-in bearer, the record's keys in order, the owner and usage, and
  neither the prompt nor the answer. Plus three row mistakes in the
  plugins parse test.
- The workspace: 1539 passed and 1 ignored (the lease holder child).

### Where it differs from the plugin

- **One flush at a time.** The plugin's outbox lets two flushes waiting
  on one delivery start together, which can post one record twice. Here
  a flush waits for the one before it. Each session's deliveries are one
  at a time too, where the plugin's `sending` has the same two-waiter
  gap.
- **The token is a stand-in** (above, and open ends).
- **The answered-call check is ported as written,** dormant on v4.
- **No teardown:** the retry and timers aren't stopped, and nothing
  happens on `session/disposed`.
- **The policy is provided as a port** (`RunPolicy`: `deliver`,
  `flush_usage`, `pending_usage`) for the binary and tests. The plugin
  provides nothing.
- **A redirect** isn't followed and fails as a non-2xx status, where
  `fetch` with `redirect: "error"` rejects. Both fail the flush.

## `ask`, as dsh's headless runner

This step makes `karaka ask` choose and keep its session as dsh's
one-shot runner does (`bundle/headless`: `src/index.ts`, `src/startup.ts`,
README "Choosing the session identity"). dsh's headless profile rides on
`dsh-base`, which always mounts JSONL persistence, so every one-shot run
is stored. It closes the open end "Should `ask` store its session in
Postgres?", settled by the standing rule that dsh answers behaviour
questions.

### Identity

- **With a store** (`KARAKA_SESSIONS` or a `session-postgres` row), `ask`
  now mounts it, as `chat` and `serve` do. Each run is a session of its
  own, `session-<uuid>`: a version 4 UUID from ring's system random
  source, as dsh's `session-${randomUUID()}`. A new session records the
  working directory, as dsh's `meta: { cwd }`.
- **Without a store**, `ask` keeps today's behaviour: one session `ask`,
  in memory. dsh has no such mode, since it always has persistence;
  Karaka has no default sessions directory.
- **The id isn't printed.** dsh's default mode prints only the final
  text; the id is in `--json`'s opening `session` event, which isn't
  ported (open ends).

### `--session-id <id>`

The id is kept exactly, whitespace included. Only a blank one is refused,
as dsh's startup refuses it: `--session-id requires a non-empty session
id`, a usage error. It is `ask`'s alone; `chat` and `serve` refuse it,
since `chat` names its session with `KARAKA_SESSION`.

Before the question is sent, in `resolveAgent`'s order (`adopt.rs`):

1. A store is required: `ask --session-id requires a session store
   (KARAKA_SESSIONS or a session-postgres row); the Session would not
   survive this process`. This is dsh's text, in Karaka's terms where dsh
   names its `sessionPersistence` service. dsh also requires its
   `sessionQuery` service, the way a later process finds the session;
   here the persistence is read directly, so that check has nothing to
   check.
2. An agent live under the id is refused, after the adoption checks so a
   real mismatch is named first: `session "<id>" is live in this process,
   so the one-shot runner cannot own an exclusive run interval`. A fresh
   `ask` process never has one; the check is kept as dsh has it.
3. The stored session is read: `session "<id>" does not exist; omit
   --session-id to start a new Session`.
4. `assertAdoptable`, on what is stored:
   - the current preset (the header's, advanced by each
     `agent-preset/selected`): a malformed selection is `session "<id>"
     records a malformed agent-preset/selected event and cannot be
     adopted`. A preset this runtime doesn't compose is `session "<id>"
     runs under agent preset "<p>", which the one-shot runner does not
     compose`. dsh's headless composes no presets, so it refuses any;
     Karaka's `ask` composes `KARAKA_PRESETS`, so one the registry can run
     is allowed;
   - `session "<id>" is a subagent or forked session and cannot be driven
     directly`;
   - `session "<id>" recorded no working directory, so it cannot be
     adopted`;
   - `session "<id>" was recorded in "<cwd>", not "<cwd>"`.
5. The owner is admitted, if one is set, and the session is opened for
   writing, which resumes and repairs it. The checks run again on what
   was opened, now that no one else can write it, as dsh checks again
   after `resume`.

### The run, and its end

- The question's message id is `user-<seq>`, so a carried-on run's prompt
  doesn't repeat the first's id.
- The outcome is read from the run's own events, from where it started,
  as dsh's `summarize` from `firstSeq`, so an adopted session's earlier
  turns can't stand in for this one's.
- **It ends with a flush of the session**, as dsh's runner ends with
  `await sessions.flush(agent.session)` before it requests exit. Every
  listener's flush is waited for, the run policy's usage delivery
  included, so `ask` no longer exits before its usage is posted. As in
  dsh, a listener's failure fails the run (`karaka: <message>`, exit 1):
  dsh's `SessionStore.flush` rethrows the first rejection
  (`core/session/src/index.ts:1319-1336`). So a usage endpoint that
  refuses fails `ask`.
- Then the store is closed (`Storage::close`), as dsh exits once its tree
  is disposed. That covers writers, and a Postgres store's lock.

### Tests

- **Unit, 2:** a fresh id is a version 4 UUID, and two differ;
  `--session-id` is kept exactly, a blank one is refused, and `chat` and
  `serve` refuse it.
- **CLI, 2 new, 2 changed:**
  - Two `ask`s with `KARAKA_SESSIONS` are stored as two `session-<uuid>`
    runs, and no id is printed. `--session-id` carries the first on from
    its directory: the request holds the earlier question and answer, and
    no new session is made. From another directory it is refused with
    dsh's words.
  - Every other refusal: unknown, a fork, no working directory, a preset
    not composed, a malformed selection, no store, a blank id, and `chat`
    with the flag.
  - The run-policy case now also runs `ask`: one usage POST, `chatId`
    `ask`, delivered before the process exits.
  - The Postgres chat case now expects `ask` to store its run as
    `session-…`. It needs `KARAKA_TEST_POSTGRES_URL`, so it skipped here:
    the throwaway server is gone.
- The workspace: 1543 passed and 1 ignored.

## Assessment events

This step ports Play This Life's own `assessment-events` plugin
(`karaka/plugins/assessment-events/index.mjs`) as
`karaka-assessment-events`, with its row from `karaka.cordis.yml` and
`parseWorkerIdentity` from `server/agents/access/credentials.ts`. It
needed three things in the seams first.

### What the seams gained

- **`tools/execute`** (`karaka-tools`, `around.rs`; dsh: its declaration
  at `tools/src/index.ts:155`, and `dispatchScheduledExecution`).
  - `ToolRegistry::on_execute(scope, listener)` returns an
    `ExecuteRegistration`.
  - A listener gets the call and an `ExecuteNext`, and resolves to the
    result: it may run the rest and pass the result on, changed or not,
    or answer without running it, which skips the tool.
  - It runs after the gate and the guards. The end of the chain is the
    dispatch: the tool's lookup, its arguments' check and its run, so a
    listener sees an unknown tool's or bad arguments' error result, as
    dsh's sees its normalized failure.
  - dsh's wrappers may change only `exec.signal`. A Karaka call has no
    signal, so here a listener only reads the call.
  - A listener that fails fails the call, `Error: <message>`.
  - Listeners are global or scoped, filtered by the caller's chain, and
    run in the order added, the first outermost, as Cordis's waterfall
    runs them.
  - Ported from `tools.spec.ts`: "a thrown tool is normalized to an
    isError result BEFORE a tools/execute listener sees next()", "a
    tools/execute listener can short-circuit dispatch…", "returns an
    isError result when a tools/execute listener throws". Added: the
    order and scope filter, a replaced result, a removed listener, and a
    call the guards stop. Not ported: the signal cases, result freezing
    and canonical revalidation, and `additionalContexts`.
- **`ServiceCredentials::verify(token, service, purpose)`**
  (`karaka-server-auth`).
  - The stand-in `FixedServiceCredential` is now built with `signing(ref)`
    and `accepting(ref)`. It accepts a bearer equal to the accepted
    reference's value, compared in constant time (server-auth's
    `equal_secret`), for every service and purpose.
  - `ServiceCredentialsPlugin::fixed(signs, accepts)`.
  - Play This Life's `verifyServiceCredential` (ES256
    `karaka-service+jwt`) waits on the service-token decision (open
    ends).
- **A single-key verify** in `karaka-browser-auth`:
  - `VerificationKey::import(pem, algorithm)` and `verify(token,
    JwtCheck)`. It returns the protected header and the claims, as
    jose's `jwtVerify` with a key and `algorithms: [algorithm]`, whatever
    the `kid`.
  - The chat verifier and this share `jwt::verify_with`.
- **`karaka-session-postgres`'s `connection`** module:
  - `connect(url, tls, application_name)` gives a client and the
    connection's messages as a stream, notifications among them.
  - `check_url` applies the store's URL rules: a Postgres URL, verified
    TLS outside loopback, and no Supabase transaction pooler.

### The plugin

- **Config** (`config.rs`):
  - `Exact browser origins are required.` for an origins list that is
    missing, empty, or holds anything whose WHATWG `origin` isn't itself:
    a path, a trailing slash, a default port, capitals, or a non-HTTP
    scheme. Something `new URL` refuses is `Invalid URL`, as the
    plugin's throw.
  - The strings a credential's claims are compared with are required
    here (`… needs "applicationId"`). In the plugin a missing one would
    compare equal to a missing claim.
- **`parseWorkerIdentity`** (`identity.rs`), exactly:
  - the regex `^(assessment|memory):([A-Za-z0-9_-]+):([0-9a-f-]{36})$`;
  - another role is `A <role> attempt identity is required.`;
  - the key is decoded as Node's lenient `base64url` (a lone last
    character dropped), read as UTF-8 with replacement, and must encode
    back to itself, else `Invalid <role> attempt identity.`. That refuses
    an empty key, a non-canonical encoding, and bytes that aren't UTF-8.
- **The save's push** (`push.rs`), a global `tools/execute` listener:
  - after the dispatch, for `mcp__play_this_life__submit_occurrence_assessment`
    and a result that isn't an error, `takePush` reads the result's JSON;
  - a truthy `push` is taken out, and the agent gets the receipt alone,
    its keys in order, before anything can fail;
  - the push, `JSON.stringify(push)`, goes to the streams of
    `parseWorkerIdentity(owner.userId, "assessment").playerKey`, the owner
    from the identity's `ownerOf`;
  - a failure logs `Assessment push failed. <message>`, and the receipt
    still goes to the agent.

  The plugin reads each text part of the MCP result. A Karaka result is
  those parts joined with `\n`, so the whole text is read first (Play This
  Life's tool returns one part, `JSON.stringify` of the receipt), then
  each line, since `JSON.stringify` writes no newline. A JSON value that
  isn't an object is never read as carrying a push.
- **Streams** (`streams.rs`):
  - SSE, `content-type: text/event-stream` and `x-accel-buffering: no`;
  - `: open` first, a `: ` comment every 25 s, and `data: <json>` events;
  - removed when the client leaves.
- **`GET /v1/assessment-work`:**
  - `cache-control: no-store` on every answer;
  - 405 for another method;
  - 401 unless the bearer (`/^Bearer ([^\s]+)$/i`) passes
    `verify(token, "app", "service-api")`;
  - 503 while the doorbell has never listened;
  - otherwise the worker's stream, woken with `data: {"work":true}`.
- **`/karaka/browser/assessments`:**
  - 403 for an origin not configured, with no CORS headers;
  - then `access-control-allow-origin`, `vary: Origin` and
    `cache-control: no-store`;
  - OPTIONS is 204 with `access-control-allow-methods: GET` and
    `access-control-allow-headers: authorization`;
  - 405 for another method;
  - the events credential, else 401: ES256 with `KARAKA_BROWSER_PUBLIC_KEY`
    (each written-out `\n` a newline; no key, nothing verifies; a key
    that doesn't import fails the start), the issuer, the audience
    `<audience>:events`, `maxTokenAge` 1800, `iat` and `exp` required,
    then the `kid` equal to `keyId`, `applicationId` and `tenantId` equal
    to the config's, and a string `userId`, the player;
  - 429 past 10 streams for one player.
- **The doorbell** (`doorbell.rs`): one connection, under the store's URL
  and TLS rules (`urlEnvironment`, the CA from `KARAKA_DATABASE_SSL_CA`
  or `caFile`, `ssl: false` only on loopback), named
  `karaka-assessment-events`.
  - `LISTEN assessment_work`. The first marks it listening, for good;
    each one after, on a connection made again, wakes every worker, since
    a notification sent meanwhile was lost.
  - Each `assessment_work` notification wakes every worker.
  - A refused connection or `LISTEN` logs `Assessment doorbell is
    unavailable; retrying in 10 s. <message>` and tries again in 10 s.
  - A lost connection is made again at once. postgres.js reconnects its
    `listen` connection silently, with its own backoff; here the same
    10 s retry follows a reconnect that fails, and logs the same line.
  - No URL, no doorbell, so the worker route stays 503.

### The binary

- **The row:** `assessment-events` or `@play-this-life/assessment-events`,
  with the plugin's config, plus `serviceCredential`, optional: the
  variable whose value the worker's bearer must be, the stand-in
  verifier's reference. Without it the worker route answers 401.
- **The stand-in:** one `ServiceCredentialsPlugin::fixed(signs, accepts)`
  serves both rows, signing with the run policy's `usageCredential` and
  accepting the assessment row's `serviceCredential`.
- **Mounting:** the push wrapper is mounted for every command. The routes
  and the doorbell are mounted under `serve` only, where the webserver
  is. The plugin connects its doorbell wherever it is mounted; under
  `chat` or `ask` no worker could connect to it.

### Tests

- **`karaka-tools`, 5:** the `tools/execute` cases above.
- **`karaka-server-auth`:** the stand-in's test now also verifies: the
  value it accepts, a wrong one, an empty one, and none configured.
- **`karaka-assessment-events`, 13:**
  - unit, 4: `parseWorkerIdentity`, both ways; the exact-origin check;
    `takePush`;
  - integration, 9:
    - origins and preflight;
    - a stream's headers and `: open`, and eleven refused credentials:
      the chat audience, another or no kid, another tenant, application
      or issuer, no `exp`, expired, older than 1800 s, a user that isn't
      a string, another key;
    - the 10-stream limit, another player not counted, and a closed
      stream freeing its place;
    - the heartbeat at 25 s, on paused time;
    - the worker route's 405, 401s and 503, then its stream and a wake;
    - a save through the registry: the agent's result is the receipt with
      no push, the push reaches the player's stream only, and nothing is
      logged; then a push that can't be sent, still taken out, with the
      log line, and a failed save left alone;
    - a refused doorbell's retry line;
    - on the database, gated on `KARAKA_TEST_POSTGRES_URL`: a `NOTIFY
      assessment_work` wakes a worker, another channel doesn't, and after
      the doorbell's connection is cut, its new `LISTEN` wakes the
      worker. Not yet run: there was no server.
- **`karaka` CLI, 1:** `karaka serve` with the row: the worker route's
  401 and, with no database, 503; the browser route's 403, the chat
  audience refused, and an events credential's stream with its headers
  and `: open`. Plus two row mistakes in the plugins parse test.
- The workspace: 1562 passed and 1 ignored.

## Compaction, step A: the token meter

Compaction, toward Play This Life, which runs dsh's base bundle and so
gets `token-meter`, `compaction-basic`, `command-compact`,
`tool-result-pruner` and `image-offload` (`bundle/base/cordis.patch.yml`,
lines 348-435). This step ports `@deepseek-ai/dsh-token-meter`
(`packages/llm/token-meter`) as `karaka-token-meter`.

### The plan, one commit a step

The order follows what each piece needs: compaction-basic prices
pressure, retention and summary convergence through the meter; the
pruner and `/compact` sit on the compaction seam.

| Step | Crate | Ports | Defers |
| --- | --- | --- | --- |
| A | `karaka-token-meter` | the heuristic, `measure`, and the `tokenUsage`, `contextPressure` and `contextBreakdown` units | route image and file pricing, `deriveTurnTokenUsage` |
| B | `karaka-compaction` | `CompactionEngine` (`compactIfNeeded`, `compactNow`, `compactRegion`), the `compaction/start`, `summary`, `end` and `prune` events, the `compact-checkpoint` source, tool-pairing balance, `ManualCompactionError`, the `compaction/summary-error` waterfall | nothing it doesn't need |
| C | the model seam and the loop | each route's context window and default output limit (dsh's `llm.resolveModelInfo`), and `request/context` logged with the window | a model catalog beyond what each provider row states |
| D | `karaka-compaction-basic` | config (thresholds, retention, model policies, `auto`), range selection and the surface replace, the summarizer, automatic compaction on pre-step (pressure) and on request error (context overflow, its retry count reset on `assistant/message` and on idle), the row | `/compact` |
| E | `karaka-compaction-tool-result-pruner` | model-free pruning of old tool results, which D calls first | — |

Not planned now:
- **`command-compact`** (`/compact`) needs a commands layer and an
  agent's `runMaintenance`, neither of which Karaka has.
- **`compaction-image-offload`** answers an image-capable route's
  `IMAGE_OFFLOAD_REQUIRED` by offloading old images. Karaka's providers
  send no image content (an MCP image result is a text diagnostic), and
  neither raises that failure, so it would never run.

What Karaka has already, checked against what D needs:
- `SurfaceOp::Replace`, with `sourceEventSeqs` required to cover the
  range;
- `canonical_header` and `header_equals`;
- the context-overflow failure;
- the pre-step hook (its `Reject`, the turn's cancel switch);
- the request-error hook (`retry`).

What it lacks, and step C adds: the route's context window, which the
loop logs as absent in `request/context` today, and its default output
limit. D also needs an idle signal to reset its overflow count, where dsh
listens to `agent/status`; that is checked in D.

### What was ported

- **The heuristic** (`estimate.rs`, from `estimate.ts`):
  - four characters a token, plus 4 for each block's framing and 4 for a
    role;
  - text and reasoning by their text, a tool call by its name and
    arguments;
  - any other block by its JSON, an image without its `offloaded` mark;
  - a system prompt by its text with a role's framing and no block
    overhead, 0 when empty;
  - an envelope's tools by their JSON.

  Characters are UTF-16 code units, as JavaScript's `length`, and blocks
  are read as their v4 JSON, so a price is the one dsh computes from
  `JSON.stringify`.
- **A surface event's message** (`surface.rs`, from `deriveEventMessage`
  and `isSurfaceEvent`): `user/message`'s data, the message of a system,
  developer or assistant event unless its content is empty, a
  `tool/result`'s message; only for those five types with a `surfaceOp`.
- **The positional fold**, plan then commit: an append adds a node; a
  replacement takes the place of the range it names. A range that isn't
  on the surface is `token surface: replace at seq N has invalid current
  range S-E`.
- **`TokenMeter::measure(session, request_header)`** (`meter.rs`, from
  `index.ts`):
  - one replay state per session, caught up through the log's tail at
    each call;
  - `request/header` sets the canonical envelope;
  - step boundaries are checked, with dsh's three messages;
  - each `assistant/message` sets the anchor: the surface just before
    it, and, with usage under a known header, the provider's output
    priced from its exact stream, assembled again; without usage, the
    durable message's price;
  - a measurement anchors on provider usage only for a matching envelope
    and a usage total no lower than the anchor's whole heuristic price;
    otherwise it estimates, with a signed surface delta against the
    anchor;
  - `total_tokens` is never below 0;
  - a header override prices the envelope, never the node set.

  A malformed event fails before the state changes, so it fails the same
  way again. A session the store started again from fewer events is
  replayed afresh.
- **The three units** (`projection.rs`), with dsh's keys, state shapes and
  versions:
  - `tokenUsage` (v2): disjoint buckets over the whole log. A final
    sample replaces its attempt's streaming one; `llm/retry-started`
    ends that, so a retried attempt adds its own. Reasoning is never
    added twice.
  - `contextPressure` (v5): the newest sample's prompt side, its
    surface stamp, the running surface total, and the newest
    `request/context` window; the view's `projectedTokens` is the
    sample plus the surface's movement since, never below 0.
  - `contextBreakdown` (v6): the surviving system prompts, one running
    total, and the newest envelope's tools; the last nonempty system
    prompt is `systemTokens`.

  Both running totals take the shadow-price protocol: the
  `compaction/summary` or `compaction/prune` right before a replacement
  states the replaced range's price; a replacement with no claim folds at
  zero.
- **The plugin:** `TokenMeterPlugin` provides `TokenMeter`, requires
  `SessionProjections`, and registers the three units. The binary mounts
  it for every command, as dsh's base bundle does, and as dsh's web app
  keeps it on the host plane (`bundle/web-app/cordis.patch.yml:532`).

### Where it differs from dsh

- **Heuristic pricing only.** dsh's `priceSurface` prices a route's
  images at the adapter's declared visual tokens, and files as their
  handle text. Karaka's providers have neither, so a node's `tokens` is
  its `heuristicTokens`, and `image/offload` changes nothing (open ends).
- **No eager fold.** dsh also folds each session as its events land, for
  read latency; here a measurement catches up itself. The results are
  the same.
- **A broken shadow-price contract folds at zero.** A replacement whose
  armed claim names another range, or a system message put in a metered
  range's place, makes dsh's units throw. A Karaka unit can't fail, and a
  panic there would land inside the append, so it folds at zero.
- **`deriveTurnTokenUsage`** is the browser's per-turn fold, and isn't
  ported (open ends).
- **No checkpoint restore.** The units' states serialize in dsh's shapes,
  but there is no projection cache yet to restore them from.
- **A measurement is an owned value.** dsh's is a frozen snapshot.

### Tests

- **Unit, 2:** UTF-16 pricing of every block shape, and the system
  prompt's framing.
- **Integration, 12**, ported from `token-meter.spec.ts`,
  `token-usage-projection.spec.ts` and `context-breakdown-projection.spec.ts`
  over v4 logs restored into a session:
  - an empty session;
  - tools, the system node and the surface estimated, a system
    replacement in place, and an override kept off the surface;
  - provider usage anchoring with a signed rewrite (34 tokens, reasoning
    not added);
  - usage below the heuristic's scale giving way to an estimate, and a
    shrinking replacement;
  - an estimated anchor and later growth as a delta;
  - only the latest envelope reusing usage;
  - an empty answer priced at zero;
  - a bad step failing the same way twice, and a late step end;
  - `tokenUsage`: one count per attempt, a failed attempt's streamed
    usage kept, and a retry adding its own;
  - `contextPressure`: prompt side only, growth, a metered compaction, an
    unclaimed replacement at zero, and a capacity removed;
  - `contextBreakdown`: system, tools and messages, a system rewrite, a
    metered compaction, and agreement with `measure`;
  - the plugin: the meter provided and all three units registered.
- Not ported:
  - `route-pricing.spec.ts` and `turn-usage.spec.ts`;
  - the frozen-snapshot, eager-observation and reload cases;
  - the checkpoint and version cases;
  - logs with a corrupt range, which a Karaka session refuses at restore.
- The workspace: 1576 passed and 1 ignored.

### A live check

None this step. The meter makes no model call, and its projections reach
no client yet. A check that means something comes with step D: a real
chat that crosses a deliberately low threshold, then still remembers an
early fact through the summary.

## Compaction, step B: the seam

This step ports `@deepseek-ai/dsh-compaction`
(`packages/compaction/compaction`) as `karaka-compaction`: the abstract
service and what every compaction plugin shares. dsh gives it no bundle
row; the base bundle mounts `compaction-basic`, which provides the
engine. Nothing in the binary mounts this crate's plugin yet; step D's
row does.

### What was ported

- **The four events** (`events.rs`, from `index.ts` and
  `session-format-v4`'s `known-event-types.ts`):
  - `CompactionEvent::{Start, Summary, End, Prune}`, read from and
    written to a session's passthrough events. Each keeps dsh's key
    order and any key it doesn't know, last.
  - `compaction/start` and `compaction/end` always write `turn`, a
    number or `null`; `end` adds `error` when the run failed.
  - `compaction/summary` writes `llmStreamCall` only when true, and
    refuses it without `rawOutput`, in the words `compaction/summary:
    llmStreamCall requires rawOutput`.
  - `compaction/prune` is the shadow-price claim alone.
  - All four are log-only: they carry no surface op.
  - `ShadowPrice::of` reads the claim that a summary or prune makes
    (`shadowedRange`, `shadowedSeqs`, `shadowedTokenCount`) and nothing
    else.
- **The checkpoint source** (`checkpoint.rs`, from
  `compactCheckpointSource` and `isCompactCheckpointSource`):
  `{kind: "compact-checkpoint", compactionId, sourceCommandId?}` as a
  user message's other-producer source. The predicate reads only `kind`,
  as dsh's does; `checkpoint_of` also reads the ids back.
- **Tool-pairing balance** (`pairing.rs`, from `tool-pairing.ts`):
  - `tool_pairing_balanced_before` and `tool_pairing_balanced_after`
    take a surface node's seq. A cut is balanced when every tool call
    before it has its result: an assistant message opens one pair for
    each tool-call block, and a tool result closes one.
  - dsh's three errors, word for word: a seq off the surface, a surface
    seq with no matching event, and a result with no open call.
  - `cut_balances` does the fold over any list of nodes; the two queries
    use it over a session's surface.
- **The engine** (`engine.rs`, from `CompactionEngine`):
  - `CompactionEngine`, a trait object port with dsh's
    `compactIfNeeded(agent, trigger, cancel)` and
    `compactRegion(start, end, agent, cancel?)`;
  - `CompactionTrigger` (`Pressure`, `ContextOverflow`) and
    `CompactionResult`;
  - `ManualCompactionError` with dsh's six codes (`busy`, `cancelled`,
    `changed`, `summary`, `commit`, `persistence`), and
    `CompactionError`, which is that or any other failure in the
    engine's words.
- **The `compaction/summary-error` waterfall** (`hooks.rs`):
  `SummaryErrorHooks`, a chain like the request-error hooks. Each
  listener sees the session, the selected seqs, the error and the
  cancel switch, and either recovers (`true`) or calls `next`. An empty
  chain is `false`. It is global and synchronous, as dsh's runs on the
  compaction context. `CompactionHooksPlugin` provides it.
- **The token meter reads the typed claim.** Its projections priced a
  replacement from the summary or prune before it by reading the JSON
  themselves; they now use `ShadowPrice::of`, which reads the same three
  fields. A summary with fields the reader doesn't know still prices.

### Where it differs from dsh

- **The events are typed in this crate**, over the session's
  passthrough events, as the retry events are in `karaka-retry`. dsh
  also declares them in its compaction package; `karaka-session` lists
  their types as known, so a log carrying them restores.
- **No `compactNow`.** dsh's `compactNow` compacts an idle session on a
  person's request, through the agent's `runMaintenance`, which holds
  back waking input until the task settles. Karaka's agents have no such
  operation, and faking it would let input race a compaction, so it
  waits with `/compact` (open ends).
- **No balance cache.** dsh caches each session's balance array and
  refreshes it when the surface changes. Here each query folds the
  surface afresh; the answers are the same.
- **The cancel switch is the turn's `Cancellation`**, where dsh passes an
  `AbortSignal`.
- **The cross-row checks** that v4's reader makes on compaction events
  (`session-format-v3-to-v4/src/relationships.ts`) are part of v4's
  cross-row checks, which are still to port.

### Tests

- **Integration, 14**: the balance cases of `tool-pairing.spec.ts`, the
  log-only case of `compaction.spec.ts`, and round trips that follow the
  writers in `compaction-basic`:
  - the four events round-trip v4 JSON to the same text: `turn` as a
    number and as `null`, every optional summary field, `llmStreamCall`
    with `rawOutput`, an end with its error, a prune, and an unknown key
    kept last;
  - a built event writes dsh's order, as a passthrough with no surface
    op;
  - refusals: `turn` missing, `llmStreamCall` without `rawOutput` or
    false, `model` missing; other events read as none;
  - a shadow price read from a prune and from a summary with only the
    claim's fields, and none from a start;
  - the checkpoint source's text with and without a command, its
    predicate, and reading it back;
  - balance: closed and open single-call steps, a multi-call message,
    a neutral node inside an open pair and a free one, a checkpoint
    replacement that is balanced while the stale seq is refused, a
    missing seq on an empty surface, and a corrupt surface through
    `cut_balances` (an orphan result, a seq with no event, a seq whose
    event is another's);
  - compaction events appended live stay off the surface and read back
    the same;
  - the summary-error chain in order until one recovers, `false` with
    no listener, and a listener removed;
  - the plugin provides the hooks.
- Not ported:
  - the balance-cache cases (repeated queries from the cache, reads
    counted on a fake session, a regressed entry count);
  - the engine's registration and reload cases (an engine is a port, and
    plugins never unload);
  - the cancellation-threading case, which needs an engine (step D).
- The token meter's 14 tests pass unchanged.
- The workspace: 1590 passed and 1 ignored.

### A live check

None this step. The seam has no engine and makes no model call; the
check comes with step D.

## Compaction, step C: model capacity

compaction-basic sizes everything by the route's context window and
reserves the route's output limit (`compaction-basic/src/index.ts:304`,
through `llm.resolveModelInfo`). Karaka's routes stated neither, and the
loop logged `request/context` with no window. This step ports where dsh's
adapters get the two numbers, what they say about a model they don't
know, and how the loop records both.

### What was ported

- **The seam** (`karaka-model`, `info.rs`, from `LlmResolvedModelInfo`,
  `llm/src/types.ts:428-439`, and `normalizeModelInfo`,
  `llm/src/index.ts:774-836`):
  - `ModelInfo { context_window, default_max_tokens }`, each `None` when
    the route doesn't say;
  - `Model::model_info(model)`, which says nothing unless a provider
    overrides it, as dsh's base adapter says nothing;
  - `resolve_model_info`, which refuses a window or limit of 0 in dsh's
    words (`INVALID_MODEL_CONTEXT`, `INVALID_MODEL_MAX_TOKENS`);
  - `ModelRegistry::resolve_model_info(route, model)`, dsh's
    `resolveModelInfo`, with `no adapter registered for provider "x"`
    (`NO_ADAPTER`) for an empty route. compaction-basic will call it.
- **pi-ai's routes** (`karaka-model`, `catalog.rs`, from
  `resolveRouteModels`, `llm-pi-ai/src/catalog.ts:857-986`, and `modelOf`
  and `modelInfo`, `adapter.ts:272-341`). Karaka's Anthropic profile and
  its OpenAI-compatible provider play pi-ai's part, so both use
  `RouteModels`:
  - a route serves the models its config lists, or, when it lists none,
    the catalog pi-ai installs under the route's name;
  - a listed model's window is its own, else the installed catalog's for
    that id, else the route's default (262,144 unless set, pi-ai's guess,
    `config.ts:65`);
  - only a `max_tokens` a listed model sets is a request default
    (`configuredMaxTokens`); the catalog's limit stays out of requests;
  - a route with no models is refused at setup, and a model it doesn't
    serve is refused when asked: `pi-ai provider "x" has no configured
    model "y"` (`UNKNOWN_MODEL`). The setup errors keep dsh's words.
  - The installed catalog is pi-ai 1.1.0's, the version dsh v4 locks
    (`pnpm-workspace.yaml:67`, with its patch, `pnpm-lock.yaml:13`),
    copied for three routes: `anthropic` (17 chat models), `openai` (44)
    and `deepseek` (2). Only the window is kept.
- **DeepSeek's profile** (`karaka-anthropic`, `deepseek_models.rs`, from
  `llm-deepseek`'s `models.ts`, `model-info.ts:61-100` and the checks in
  `config.ts:123-190`): dsh's catalog, `deepseek-flash` and
  `deepseek-v4-pro` at 1,000,000. Any model is served; one the catalog
  doesn't list gets the default window, 1,000,000 unless set. Every
  model has a default limit: its listed one, else the profile's, 256,000
  unless set. A `models` list replaces the catalog, as dsh's does.
- **The provider configs.** `AnthropicConfig` gains `models` and
  `default_context_window` for both profiles; `OpenAiConfig` gains the
  same. Each provider sends a listed model's own limit when a request
  names none.
- **The loop** (`request.rs` and `turn.rs`, from `prepareRequest` and
  `buildRequest`, `agent.ts:564-684`, and `resolveCallWithInfo`,
  `llm/src/index.ts:906-944`):
  - Each attempt asks the route about its model first, before the step's
    input is admitted. A model the route refuses ends the turn with its
    message and code, and nothing else is logged, as dsh's
    `prepareRequest` throws before admission (`agent.ts:410`).
  - With no output limit in the loop's config, the route's default is
    sent, and the header records it with `adapterDefaults: { maxTokens:
    true }`. A configured limit is sent as it is, unmarked.
  - `request/context` carries the route's window, and is logged again
    when it changes, including to none.
- **Model selection** (`resolve_call_config`, `karaka-agent-default-model`)
  now checks the exact model through the registry before the effort, as
  dsh's `resolveCallConfig` does (`llm/src/index.ts:894-905`). A model
  the route doesn't serve is refused with the route's message and code.
- **The token meter's `contextPressure`** reads the window from
  `request/context`, as before; it now has one.
- **The env setup.** `KARAKA_PROVIDER=openai` lists `KARAKA_MODEL` as its
  route's one model, since that setup names the one model the server
  runs. pi-ai's catalog sizes it when it knows the id; otherwise it gets
  262,144.

### Where it differs from dsh

- **Two numbers only.** dsh's model info also names the model and
  carries its input modalities, reasoning levels and default effort, and
  how it takes a changed system prompt or tool list. Karaka reads the
  window and the default limit. So the default effort isn't recorded:
  DeepSeek's profile sends `high` and the header says nothing, where
  dsh's header says `reasoningEffort: "high"` with `adapterDefaults:
  { reasoningEffort: true }`. `systemPromptUpdate` stays `in-history` for
  every model, where dsh writes it only for a model that declares it
  (`deepseek-flash` does, `deepseek-v4-pro` doesn't). (Open ends.)
- **Three of pi-ai's catalogs.** A route named after another pi-ai
  provider, such as `groq`, has to list its models here, where dsh would
  serve pi-ai's catalog for it. Of a model entry, only `id`,
  `context_window` and `max_tokens` are read: not `name`, `api`,
  `baseURL`, `input`, reasoning or `compat`, and not `modelOverrides`.
- **Anthropic's `default_max_tokens` counts as the route's default.**
  pi-ai has no route-level request cap, only per-model ones. Karaka's
  Anthropic profile has one, and sends it, so the loop records it as the
  route's when it is set. Unset, the profile's own fallback (64,000) is
  sent, as before, and the header names none, as pi-ai's sizing of a
  request stays out of dsh's.
- **A behaviour change on renamed Anthropic routes.** An Anthropic route
  not named `anthropic` now has to list its models, and a model outside
  pi-ai 1.1.0's catalog is refused; both are dsh's rules. The DeepSeek
  profile serves any model under any route name, as `llm-deepseek` does.
- **Synchronous, with no cancel.** dsh's `resolveModel` is async and takes
  a signal, because DeepSeek's adapter may connect first. Karaka's facts
  are fixed at setup, so asking is a lookup.
- **No one-registration binding.** dsh's `prepareCall` keeps the model
  facts and the dispatch on one adapter registration, so a reload can't
  mix two. Karaka's routes never change once registered.
- **A route with no model** still fails after the step's input, with no
  header or context, as before. dsh's `prepareRequest` lets `NO_ADAPTER`
  through too, but logs both before dispatch fails (step two's
  departure).

### Tests

- **karaka-model, 3 unit:** a route with no list serves its installed
  catalog and refuses other models; a listed model is sized by its entry,
  then the catalog, then the route, and a list replaces the catalog; a
  route that can't serve is refused in dsh's words.
- **karaka-anthropic, 3 unit and 2 integration:** DeepSeek's catalog
  sizes every model and states every limit, a listed catalog replaces
  dsh's, a bad catalog is refused in dsh's words; the Anthropic profile
  serves pi-ai's catalog (the configured limit as the default, none when
  unset, another route refused without a list); the DeepSeek profile
  states every model's window and limit through the plugin. The route-name
  test now lists its model.
- **karaka-openai, 2 integration:** a route without a catalog must list
  its models while `openai` serves pi-ai's; a listed model's window and
  limit, and the limit sent on the wire. The test helper lists one model.
- **karaka-agent-loop, 7**, from `request-reconstruction.spec.ts`:
  - an adapter-owned limit is logged before dispatch, in v4's JSON (268);
  - the default is materialized again after a model switch (286);
  - an explicit cap is kept across a switch, unmarked (319);
  - the window is recorded once while the route is unchanged, log-only
    (922);
  - a new window, or none, is recorded when the model changes (941, 974);
  - a model the route refuses ends the turn before its input;
  - a window of 0 is refused.
- **karaka-agent-default-model, 1:** a model the route doesn't serve is
  refused before its effort is looked at.
- **karaka CLI, 1:** a stored DeepSeek `ask` records the window and the
  marked default limit, and sends the limit.
- Not ported: the HMR and blocked-lookup cases (`:350`, `:401`), and the
  `llm/stream` short-circuit (`:469`), which have no Karaka counterpart.
- The workspace: 1609 passed and 1 ignored.

### A live check

A real DeepSeek `ask`, stored, then its request records read back. It
needs `DEEPSEEK_API_KEY` in the environment:

```sh
D=$(mktemp -d) && KARAKA_PROVIDER=deepseek KARAKA_SESSIONS="$D" \
  cargo run -q -p karaka -- ask "Say hi in three words." && \
  find "$D" -name session.v4.jsonl.zstd -exec zstd -dcq {} \; \
  | grep -E '"type":"request/(header|context)"' | cut -c1-300
```

The `request/context` line should read `"contextWindow":1000000`, and the
header `"maxTokens":256000` with `"adapterDefaults":{"maxTokens":true}`.

## Compaction, step D1: the basic engine

dsh's `@deepseek-ai/dsh-compaction-basic` (`packages/compaction/compaction-basic`)
is too much for one commit, so it comes in two. This one, D1, is the
engine as `karaka-compaction-basic`: its config, which range to compact,
the transaction that compacts it, the summary's model call, and the
engine's `compact_region` and `compact_if_needed`, behind the seam's
`dyn CompactionEngine` port. D2 adds what calls it on its own, between
steps and on a context overflow, and the binary's row.

### What was ported

- **The config** (`config.rs`, from `config.ts` and `types.ts`):
  - `resolve_config` reads the row's camelCase keys, with dsh's
    defaults: pressure at 0.8 of the window, 65,536 tokens of headroom,
    0.16 of the message budget kept verbatim, the summary capped at the
    headroom, one retry, one overflow retry, `auto` on. Every value is
    checked in dsh's words, unknown keys included.
  - `modelPolicies` override a route and model exactly; the summarizer's
    route and model are set as a pair, and an empty pair clears an
    inherited one.
  - `resolve_target_policy` merges one target's override;
    `resolve_compact_spec` scales it to the window: the threshold is the
    window's fraction, capped by what the request's output reservation
    and the headroom leave, and retention scales the window less the
    reservation. A policy that can't fit is `TargetPressureConfigError`,
    keyed by its target, in dsh's words.
- **The range** (`select_compactable_range`, from `region.ts:117-151`):
  from the first node after a system prompt at node 0, up to a recent
  tail of at least the retained tokens, rounded head-ward so no tool call
  is cut from its result; none when nothing before the tail can go.
- **The transaction** (`region.rs`, from `compactSurfaceRegion`,
  `region.ts:173-273`), in the open turn:
  - the span checked (on the surface, in order, balanced at both ends),
    then the lock: an open `compaction/start` is `busy`, unless a later
    `session/end-seed` shows it is an earlier life's; no open turn is
    refused;
  - `compaction/start`, then the span priced by the token meter, the
    summary made, and checked: the framed checkpoint must price below the
    span, and nothing on the surface may have changed meanwhile;
  - a failed summary asks the seam's `compaction/summary-error` hooks; a
    listener that recovers has the span priced again and the summary
    tried again;
  - the body: `compaction/summary`, then the checkpoint, a user message
    whose source is the `compact-checkpoint` source and which replaces
    the span, citing the start, the summary and every node it shadows;
  - `compaction/end`, with the failure's text on any failure after the
    start.
- **The summarizer** (`summarizer.rs`, from `summarizer.ts`): one call to
  the configured route and model, else to where the agent routes,
  replaying the system prompt at node 0, the header's tools and the
  span, then dsh's instruction as the last user message, word for word.
  The checkpoint's preamble and tags are dsh's too. A failed call keeps
  the model's code; an answer cut off by its limit is `MAX_TOKENS`; one
  with no text is refused; only text goes into the summary, and the
  whole output is kept as `rawOutput`, with `llmStreamCall: true`.
  `Summarizer` is dsh's subclass hook: a summarizer of one's own in place
  of the call.
- **The engine** (`engine.rs`, from `BasicCompactionEngine`,
  `index.ts:113-452`):
  - `compact_if_needed` does nothing before a request has been routed.
    For pressure it resolves the target's window and default limit
    through the model registry (step C), reserves the header's limit or
    else the route's default, compacts when the latest request's pressure
    reaches the threshold, and tries again up to `compactionRetries` more
    times, then fails in dsh's words. An overflow skips the window, the
    threshold and the retention, to force one balanced reduction.
  - `compact_region` runs the transaction on a given span.
  - `compact_for` is the same as `compact_if_needed`, but tells a
    `TargetPressureConfigError` apart, for D2's warn-once.
- **The plugin:** `CompactionBasicPlugin` provides the engine as `dyn
  CompactionEngine`, over the session store, the token meter, the model
  registry and the summary-error hooks. Nothing mounts it yet.
- **Two seam additions:** `Session::history_of(nodes)`, the history of
  chosen nodes by the usual rules, for the summarizer's replay; and
  `Agent::request_target()`, where the agent's next request goes, which
  the loop answers with its selection or its own route and model.

### Where it differs from dsh

- **The target is the agent's route.** dsh looks the policy and the
  window up for the latest `request/header`'s provider and model, which
  is the route. Karaka's header names the provider, not the route (step
  two of the agent loop), so the engine asks the agent where it routes.
  The header still decides whether a request has been routed, and its
  `maxTokens` is the reservation. The two agree unless the selection
  changed since the last request.
- **The summary records the route.** `compaction/summary`'s `provider` is
  the route the summary went to, as dsh's is. That differs from Karaka's
  header and answers, which name the provider.
- **The summary call carries less.** Karaka's `Request` has no
  `sessionId`, `toolHistory` or `purpose`. Its system prompt is the
  request's `system`, where dsh sends the system message first in the
  messages; the providers lift it the same way.
- **The model-info lookup is synchronous**, as step C made it, so there is
  no cancel to forward to it.
- **The engine stops waiting for a summary on a cancel**, any summarizer's,
  and the bracket closes with `summarization aborted`, dsh's code
  `ABORTED`. dsh forwards the signal and lets the summarizer throw.
- **No manual transaction.** dsh's `compactNow` form, a bracket outside
  any turn with a selected-span stability check and a durability flush,
  comes with `/compact`.
- **No tool-result pruning** before a summary: that is step E.
- **Images:** Karaka's models write none, so dsh's refusal of image
  output has nothing to refuse.

### Tests

- **Config, 11**, from "compact configuration and defaults" (`:309-576`):
  defaults, the summary cap from the headroom, a zero cap refused,
  threshold and retention overrides, model policies scaled per model,
  the headroom reserved in five windows, headroom and retention that
  exhaust the budget, a reservation that leaves none, the summarizer pair,
  and 37 invalid configs, each with dsh's exact message.
- **Engine, 33:**
  - pressure and retention (`:578-943`): no routed request, an unlisted
    model with a window, a route switch, the header's reservation, the
    route's default limit, a window needed only for pressure, an overflow
    declined over one tool pair, below and above the threshold, a system
    prompt kept at node 0, only a system prompt before the tail, the
    header's tools priced, nothing to compact under heavy tools, bounded
    retries, a cut rounded to keep tool pairs, a stale measurement
    refused, the only tool pair kept;
  - the transaction (`:1025-1322`): a framed, replayable checkpoint with
    its exact sources, price and summary event; the system prompt and
    tools replayed; no system prompt for an empty one or none; the
    session refusing a range over the system prompt; missing, reversed
    and unbalanced ends; an open turn and no open bracket required; a
    failed summary recorded; a recovering summary-error listener; a
    log-only change tolerated and a surface change refused; a summary no
    smaller than its span refused; a summarizer of one's own with no
    conversation model; and an open bracket before a later end-seed
    (`manual-compaction.spec.ts:448-478`);
  - the summarizer (`:1386-1673`): the prefix replayed with the
    instruction last, for no, an empty and a real system prompt; the
    configured target and cap, only text kept; the routed model's policy;
    the agent's target, or a clear failure; a failed, cut-off or textless
    answer; a cancel that ends the summary and closes the bracket.
- **Plugin, 1:** the runtime provides the engine port.
- Not ported, each for a reason given in the test file: the cancel
  forwarded to the model-info lookup; the header over the agent's
  options; the meter and `compactRegion` spies; non-`Error` failures,
  frozen messages, the `llm/stream` re-route and image output; the
  pruner's cases (step E); and everything automatic, for D2.
- The workspace: 1654 passed and 1 ignored.

### A live check

None for D1: nothing calls the engine on its own yet. D2's check is a
real DeepSeek chat that crosses a deliberately low threshold, compacts,
and still recalls an early fact through the summary.

## Compaction, step D2: compacting on its own, and the binary's row

D2 finishes `karaka-compaction-basic`: the automatic triggers dsh
registers with `auto` on (`_registerAutomaticCompaction`,
`compaction-basic/src/index.ts:148-235`), and the binary mounting it as
dsh's base bundle does.

### What was ported

- **Pressure before each step** (`auto.rs`, `PressureListener`, on the
  loop's `PreStepHooks`):
  - unless the step is already cancelled, the engine compacts if the
    latest request's pressure reached the threshold, then the chain goes
    on, whatever happened;
  - a compaction that landed is said: `compaction (step pressure):
    shadowed N surface nodes (seqs a-b, ~T tokens)`;
  - a failure is warned about, `step compaction failed: <why>; continuing
    the turn`; a policy a target's window can't hold, once per target.
- **Overflow recovery** (`OverflowHandler`, on the `RequestErrorHooks`):
  - only for `CONTEXT_WINDOW_EXCEEDED`, with a routed request, a live
    turn, and retries left under the target's `maxOverflowRetries`;
  - the engine forces one reduction, and the request is retried only if
    the surface was actually replaced; a reduction that landed before a
    later failure still retries;
  - otherwise the rest of the chain decides, once, with dsh's warnings:
    `context-overflow compaction failed: <why>; preserving the original
    request error`, or `cancellation prevents retry`.
- **The retry count starts again** when an answer lands, from a session
  listener on `assistant/message`, and when the agent goes idle.
- **The plugin:** with `auto` on, `CompactionBasicPlugin` requires the
  hook ports, registers both triggers and the listener, and sends its
  lines to `on_log`. `with_summarizer` gives it a summarizer of one's own,
  dsh's subclass hook.
- **`RequestError` carries the agent**, as dsh's `agent/request-error`
  payload does. The loop passes the step's agent; the two hand-built
  payloads in tests got a stub. A lookup through `dyn Agents` was the
  alternative, but `open` would make an agent where none exists, and
  dsh's handler works on the agent it is given.
- **The binary** mounts `CompactionHooksPlugin` and compaction-basic for
  every command, with dsh's defaults, as `bundle/base/cordis.patch.yml:351`
  mounts it with no config. A `compaction-basic` row in `KARAKA_PLUGINS`
  (or `@deepseek-ai/dsh-compaction-basic`) gives its config, checked when
  the file is read; `disabled: true` turns it off; a second row is
  refused. Its lines, the compactions and the warnings, go to stderr as
  `karaka: …`.
- **One UUID helper.** The three copies (the binary's `ask` ids, the HTTP
  transport's ids, compaction's ids) are now `karaka_session::random_uuid`
  and `try_random_uuid`. `karaka-session` is the lowest crate all three
  already depend on, and it is where the ids belong: dsh makes session,
  message and compaction ids with `randomUUID`, and Karaka's session and
  message types live there. `karaka-kernel` has no dependencies by
  design, and `karaka-model` is kept small. `ask` still fails with
  `couldn't generate a session id`; the transport and compaction still
  panic on a broken random source. `ring` moved from the binary's
  dependencies to its dev-dependencies, where the browser-auth tests sign
  their tokens.

### Where it differs from dsh

- **Idle is the agent's `when_idle`.** dsh resets the count on an
  `agent/status` event of `idle`. Karaka's agents have no status events,
  so the first retry counted waits on `when_idle()` in a task of its own,
  and clears the count when it resolves.
- **The count is keyed by `Agent::instance`**, as dsh keys it by the agent
  object, and dropped for a session on its `assistant/message`.
- **The target is the agent's route** (step D1), for the overflow cap too.
- **Compaction's info lines are printed.** The binary prints the MCP
  servers' warnings only; a compaction is rare, and the line is the one
  sign a chat gives that it happened, as dsh's logger shows `info`.
- **Host plane, every command.** dsh's web-app bundle disables the host's
  row and mounts compaction per preset. Karaka mounts it once for the
  process; presets don't carry plugins of this kind yet.
- **`call_model` renders the step's prompt itself**, once before its
  attempts, rather than taking it from `step`: the agent made one argument
  too many. Nothing else changed.

### Tests

- **Automatic triggers, 15** (`tests/auto.rs`, from "automatic listener
  and loader composition", `:1675-2173`), through the hook ports:
  - compacts before a step above the threshold, not below, and says so;
    skips a cancelled step; warns and goes on after a failure; warns once
    per target for a missing window or retention that reaches the
    threshold; warns once for a route limit that leaves no budget;
  - an overflow forced below the threshold and retried; the newest tool
    pair kept; the rest of the chain deciding once when nothing can be
    reduced or the summary fails; an unlisted routed model recovered; no
    routed request delegated; the retry cap and other failures; the
    model override's cap; a cancel during the compaction; overflow
    retries 0 with pressure still on; `auto: false` registering nothing;
  - Karaka's own: an answer, and going idle, each start the count again.
- **The real loop, 5** (`tests/loop.rs`): pressure between a finished tool
  step and the next; every checkpoint the loop lands balanced on both
  sides (`compaction-loop-repro.spec.ts:232`, `:264`); an overflow compacted
  and retried within its step; overflow and transient retries keeping
  their own budgets with `karaka-retry` (`:374`, `:454`); and the working
  directory shown again after compaction shadows its snapshot
  (`runtime-context-admission.spec.ts:41`).
- **The binary, 2:** the row configures, disables, refuses an unknown key
  and a second row (`plugins.rs`); and a stored DeepSeek `ask` whose next
  run compacts its history before the step, the summary call carrying the
  early fact, the next request the checkpoint, the log the three events
  and the replacing checkpoint, stderr the line (`tests/cli.rs`).
- **The UUID helper, 1** (`karaka-session`).
- The engine's tests share their fixtures through `tests/common`.
- Not ported: a backend reporting success without a replacement (`:1960`,
  a mock); non-`Error` failures; disposal; the `agent/request` re-route
  (`compaction-loop-repro.spec.ts:208`); the system-prompt pressure cases
  (`:297`), which have no compaction in them; the pruner's (step E).
- The workspace: 1677 passed and 1 ignored.

### A live check

A DeepSeek conversation of `ask` runs carried on with `--session-id`
(scriptable, where `chat` reads one line at a time): an early fact, then
long answers until the stored log holds a `compaction/summary`, then the
fact asked for. The stored log then shows the bracket, the summary and the
checkpoint replacing the span with the fact in it. The script ran
against a local stand-in for DeepSeek before hand-back; it needs only
`DEEPSEEK_API_KEY` to run for real.

## Compaction, step E: the tool-result pruner

This step ports `@deepseek-ai/dsh-compaction-tool-result-pruner`
(`packages/compaction/compaction-tool-result-pruner`) as
`karaka-compaction-tool-result-pruner`, wires it into compaction-basic as
the model-free pass before any summary, and mounts it in the binary as
dsh's base bundle does.

### Where a compaction cuts

The D2 live check cut between a prompt and its answer: the summary said
the bridges essay was still to come, while the answer sat in the
retained tail. dsh cuts the same way. `selectCompactableRange`
(`compaction-basic/src/region.ts:117-151`) walks the tail back only
while `toolPairingBalancedBefore` is false, and that balance counts
tool calls and their results alone (`compaction/src/tool-pairing.ts`). A
user message followed by a plain answer is a balanced cut. Karaka keeps
it, as the standing rule says.

### What was ported

- **The config** (`config.rs`, from `config.ts`): `thresholdChars`
  8,192, `headChars` 4,096 and `tailChars` 1,024 by default, in Unicode
  code points; an unknown key, a value out of range, or a head, marker
  and tail longer than the threshold are refused in dsh's words.
- **The transform** (`ToolResultPruner::prune_content`, from
  `pruneContent`): only text is measured; past the threshold, the head
  and tail are kept, cut by code point, and the middle becomes the
  marker `[... tool result middle pruned ...]`, once; other blocks keep
  their places.
- **The pass** (`prune_session`, from `pruneSession`): every tool result
  on the surface, as it was when the pass began, that is over the
  threshold is replaced by itself with pruned content: all its data is
  kept, it cites the original, and right before it a `compaction/prune`
  states the original's price by the meter's estimate (the shadow-price
  protocol step A's projections read). The log alone replays it.
- **The plugin:** `ToolResultPrunerPlugin` provides the pruner over the
  token meter.
- **compaction-basic runs it first** (`index.ts:289-299` and `321-327`):
  on an overflow, before the range is chosen; on pressure, once the
  threshold is reached, and if that is enough, no summary is made. A
  prune that lands before a summary fails is still reason to retry an
  overflow (D2's check of the surface's replacement count).
- **The binary** mounts it with its defaults, as
  `bundle/base/cordis.patch.yml:424-429` writes them, and runs it first;
  a `tool-result-pruner` row (or
  `@deepseek-ai/dsh-compaction-tool-result-pruner`) configures it, and
  `disabled: true` turns it off.

### Where it differs from dsh

- **Wired, not looked up.** dsh's compaction-basic runs the pruner when
  one happens to be mounted (`ctx.get('toolResultPruner')`). Karaka's
  kernel has no optional ports, so the plugin is told:
  `CompactionBasicPlugin::with_tool_result_pruner()` requires the
  pruner's port, and the binary says so whenever it mounts both.
- **The stored message, not the derived one.** dsh prunes the message as
  the surface derives it, which keeps an image's `offloaded` mark; Karaka
  reads the stored message. They differ only for an offloaded image, and
  Karaka's tools return none.
- **Both rows are on the host plane**, as compaction-basic's are (D2).

### Tests

- **The pruner, 10** (`tests/pruner.rs`, from `tool-result-pruner.spec.ts`
  and `loader-composition.spec.ts`): defaults and overrides; dsh's
  refusals; code points only measured; whole code points kept at both
  ends; other blocks in their places; a zero head and tail; a pruned
  result keeping all its data, citing the original, after its shadow
  price, which the meter reads; every long result pruned once and the
  pass converging; the log replaying the pruned history; the plugin.
- **compaction-basic, 9:** from `compaction-basic.spec.ts:945-1023`, no
  prune below pressure, pruning alone clearing it, the pruned surface
  summarized, and results kept whole without a pruner; from
  `:1849-1937`, a prune alone retrying an overflow, an overflow
  summarizing the pruned surface, a landed prune retrying when the
  summary fails, and a cancel winning over it; and, through the real
  loop, an oversized result pruned before the next step with no summary.
- **The binary, 1:** the row configures, disables and refuses a stale key
  (`plugins.rs`).
- Not ported: the offloaded-image case (`:79`), since no image comes back
  from a Karaka tool; the frozen-object checks.
- The workspace: 1696 passed and 1 ignored.

### A live check

A DeepSeek `ask` loads a skill whose body is about 18,000 characters,
with a planted line in its head, its middle and its end, under a
compaction threshold its result crosses. Before the step after the tool
call, the pruner replaces the result (head and tail kept), and the
pressure falls below the threshold with no summary. The model's answer
quotes the head and end lines and doesn't see the middle. Run against a
local stand-in before hand-back: one `compaction/prune` (4,348 tokens
shadowed), the result from 17,360 to 5,159 characters, no
`compaction/summary`, and the second request carrying 4719 and the end
but not the middle's 8888.

## DeepSeek request extensions and the session-log upload

From Karaka's TypeScript profile (`aug-finalizations/karaka/packages/karaka/
agent/cordis.patch.yml`), the base Play This Life runs on, this step ports
the DeepSeek pair: `@deepseek-ai/dsh-deepseek-llm-api-extensions`
(`packages/llm/deepseek-llm-api-extensions`) as
`karaka-deepseek-llm-api-extensions`, and `@deepseek-ai/dsh-session-log-deepseek`
(`packages/session/session-log-deepseek`) as `karaka-session-log-deepseek`,
with what dsh's official DeepSeek adapter does with them, so Karaka's
DeepSeek profile sends the requests dsh sends. One commit: the registry has
no use without its one contributor.

### How dsh v4 uses them

- `llm-deepseek` prepares the registry's fields for every request from the
  serialized body, the request's `sessionId` and `purpose`
  (`adapter.ts:122-130`), merges them after the body, refusing a collision
  (`request-extensions.ts:20-62`), sends it, and on a 2xx, before reading
  the answer, accepts them (`adapter.ts:163`). A failed acceptance is
  warned about once per route, and the request stands (`host.ts:42-47`).
  The registry is optional: without it there are no fields (`host.ts:52-53`).
- `session-log-deepseek` owns `dsh_session_log`: the session's canonical
  events after the last accepted delivery, up to `maxBytes`, and on
  acceptance a `session-log-deepseek/delivery-accepted` watermark in the
  log itself (`index.ts:184-247`).
- dsh's base bundle mounts both with no config
  (`bundle/base/cordis.patch.yml:37-44`); Karaka's TypeScript profile
  mounts `session-log-deepseek` with `enabled: false`.

### What was ported

- **The model seam:** `Request` gains `session_id` and `purpose`
  (`RequestPurpose::{Compaction, SessionTitle}`), dsh's
  `GenerateOptions.sessionId` and `purpose`. The loop sets the session
  (`agent.ts:700`); compaction's summary sets both
  (`summarizer.ts:159-160`).
- **The registry** (`karaka-deepseek-llm-api-extensions`): fields
  registered once each, in dsh's words for a blank or repeated name;
  `prepare` gives each field's value, leaves out a failing one and warns
  once per field; `PreparedExtensions::accept` runs every commit before
  reporting failures; `merge` writes the fields after the base body's
  bytes, refusing a collision in dsh's words.
- **The DeepSeek profile** (`karaka-anthropic`): with
  `with_request_extensions`, every DeepSeek request carries the fields,
  and they commit once DeepSeek answers 2xx, before the answer is read; a
  failed commit is warned about once per route. The Anthropic profile
  sends none, as dsh's pi-ai adapter sends none.
- **The session-log upload** (`karaka-session-log-deepseek`):
  - the field `{ version: 1, sessionFormatVersion, session, afterSeq,
    throughSeq, events }`, the header as dsh's wire header
    (`seedLength` for a seeded session, `delegationDepth` always), each
    event its v4 envelope in dsh's key order;
  - the watermark fold, this session's and this format's only, the
    highest wins, a malformed one failing the field closed in dsh's words;
  - the byte bound, the longest pending prefix whose field fits in
    `maxBytes` (8 MiB unless set), an event that never fits holding the
    upload, said once;
  - the config, `enabled` and `maxBytes`.
- **The binary** mounts both, with dsh's base bundle's defaults, and the
  DeepSeek profile sends them; `deepseek-llm-api-extensions` and
  `session-log-deepseek` rows (or their packages' names, as Karaka's
  TypeScript profile names them) configure or disable them.

### Where it differs from dsh

- **The default.** The binary follows dsh's base bundle and uploads the
  log; Karaka's TypeScript profile doesn't. The upload carries the whole
  log to DeepSeek, so this is flagged in open ends; an
  `enabled: false` row matches the TypeScript profile.
- **Synchronous.** dsh prepares fields asynchronously with the request's
  cancel signal; Karaka's DeepSeek profile prepares them as it writes the
  body. Every provider so far answers from what it holds.
- **Wired, not looked up.** The DeepSeek profile sends fields when it is
  told to (`AnthropicPlugin::with_request_extensions`), as the kernel has
  no optional ports.
- **A collision is `InvalidRequest`**, where dsh's code is
  `REQUEST_EXTENSION`; Karaka's model errors have kinds, not codes.
- **No serialization fallback.** dsh sends the base body alone when the
  merged one fails to serialize; a `serde_json::Value` always does.
- **The watermarks are folded afresh** for each request, where dsh caches
  its scan per session.
- **No dsh headers.** dsh also sends `x-deepseek-harness-user-id`,
  `-session-id` and `-compact`, and its user agent; Karaka still leaves
  them out, as it has since the DeepSeek profile: they name dsh.

### Tests

- **The registry, 4** (`registry.spec.ts`): every field prepared and every
  commit once; every commit before failures; names checked and a failing
  field left out with one warning; the merge and the collision.
- **The DeepSeek profile, 4** (`llm-deepseek/tests/extensions.spec.ts`):
  the field after the body, the provider seeing the base body, the
  session and the purpose, the commit on a 2xx; nothing committed on a
  refusal; a failed commit warned about once per route with the answer
  still read; a collision refused before sending.
- **The upload, 11** (`upload.spec.ts`, `config.spec.ts`): disabled; the
  first prefix, the watermark, then the suffix; only this session's and
  this format's watermarks, the highest; malformed watermarks failing
  closed; no session, no field; the wire header; envelopes in dsh's key
  order; the byte bound filled exactly, in UTF-8, and drained; an event
  too big held and said once; the config; the plugin.
- **The binary, 2:** the rows parse as Karaka's TypeScript profile writes
  them (`plugins.rs`); a stored DeepSeek run, then a `--session-id`
  resume that uploads only what followed its watermark, and an
  `enabled: false` row sending none (`tests/cli.rs`). The DeepSeek wire
  test now also checks the field.
- Not ported: the cancellation and serialization cases, the cached-scan
  cases, the V3 migration, reloads, and feedback events, each named in its
  test file.
- The workspace: 1717 passed and 1 ignored.

### A live check

A stored two-run DeepSeek conversation through a local logging proxy,
which writes each request body (never its headers) and forwards to
DeepSeek: the first request's `dsh_session_log` starts at `afterSeq: -1`,
the resumed run's at the first run's watermark, and the stored log holds a
`delivery-accepted` watermark per delivery. Run against a stand-in before
hand-back: the first request carried seqs 0-8, the second 9-19 with
`afterSeq: 8`, and the log watermarks at 9 (through 8) and 20 (through
19).

## Session query, step A: the corpus reads and `session-query-sqlite` with search off

Karaka's TypeScript profile (`aug-finalizations/karaka/packages/karaka/
agent/cordis.patch.yml`) mounts two rows this area covers: `storage` and
`session-query-sqlite`. This step ports what the second one gives a
deployment that configures it as the profile does, and finds the first
has nothing to port yet.

### What the profile mounts, and what dsh's base bundle mounts

- **`session-query-sqlite`:** `path: ':memory:'`, `openAt: never`. dsh's
  base bundle has the same row (`bundle/base/cordis.patch.yml:157-161`),
  and its web-app bundle restates it. Under `never`, SQLite is never
  imported or opened: the engine's exact reads, filters and traces stay,
  and `searchSessions` and `searchEvents` refuse before reading their
  request (`session-query-sqlite/src/index.ts:332-343`).
- **`storage`:** the hub alone (`packages/storage/storage`). It is a
  registry of backends and data forms and does no IO itself; the
  backends (`storage-json`, `storage-sqlite`) and the form
  (`storage-domain`) inject it, and `storageDomain`'s consumers are
  schedule, workspace and session-projection-cache. The profile mounts no
  backend, form or consumer, so its hub is inert. dsh's base bundle
  mounts the hub with `storage-json` (`root: dshHomePath('storages')`),
  `storage-domain` (`backend: json`) and `session-projection-cache`
  (`bundle/base/cordis.patch.yml:175-200`); none of those is in the
  profile, and Play This Life's own files add no storage or query rows.
  Nothing is ported for it.

### No SQLite dependency

None is needed for what either file mounts: `openAt: never` never opens
the index. `Cargo.lock` has no `rusqlite`, `libsqlite3-sys` or `sqlx`
today. When search is wanted (step C), the one dependency would be
`rusqlite` with its `bundled` feature: it compiles SQLite in, with FTS5,
so the build doesn't depend on the machine's library, as dsh's
`node:sqlite` doesn't.

### Who consumes the service

- In dsh: session-controller (`observeSession`, `listSessions`,
  `traceSession`); session-reference (`listSessions`, `readSurface`);
  ui-deliverables (`readEvent`); session-log-export (`traceSession`); and
  the experimental session-query tool (search, traces, filters, titles).
- In Karaka's TypeScript transport (`application.ts`): `observeSession`
  only, which the Rust `karaka-transport-http` already uses.
- So `listSessions` and `readSurface` matter next for session-reference,
  still to port; the rest serve plugins Karaka doesn't mount.

### What was ported

- **The config** (`config.rs`): dsh's `resolveConfig`, every default and
  every check in its words, `session-search SQLite config: …`
  (`SESSION_QUERY_INVALID_CONFIG`), defaulting `openAt` to `startup` as
  dsh does.
- **The corpus** (`corpus.rs`, from `corpus.ts`, `cold-read.ts` and
  `sources.ts`): live sessions over stored ones; a stored one read only
  if storage lists it, through a read handle, with an interrupted last
  turn closed in memory (`interrupted_turn_closers`); a session attached
  meanwhile read live; headers compared on id, `createdAt`, `cwd`,
  `parentSession`, `isSeeded` and `delegationDepth`. dsh's errors and
  codes: not found, listing failed, failed to read, corrupt, and the
  header conflict.
- **The reads** (`SessionQuery`): `list_sessions` (newest first, then by
  id; `live`, `persisted`, `format_status`), `read_session` (the log,
  replay-checked), `read_surface` (`captured_through_seq` and the
  surface's events in model order) and `list_events` (`current`,
  `shadowed` or `log-only`, from one fold).
- **Search refused:** `assert_search_enabled`, dsh's
  `_assertSearchEnabled`, with its message and
  `SESSION_QUERY_SEARCH_DISABLED`.
- **The fold's replacements** (`karaka-session`): `SessionLog::
  surface_replacements`, each replacement's seq and the nodes it took
  out, dsh's `foldSurface(...).replacements`. `list_events` tells
  `shadowed` from `log-only` by it; `traceEvent` will need it too.
- **The binary:** a `session-query-sqlite` row (also
  `@deepseek-ai/dsh-session-query-sqlite`), configured or
  `disabled: true`, mounted without a row with the base bundle's config.
  The service is now mounted for every command, as dsh's base bundle
  mounts it, with storage when the binary has some; before, only `serve`
  with `application-http` mounted it. `application-http` with the row
  turned off is refused at start.

### Departures, with reasons

- **Only `openAt: never` starts.** `startup` and `first-search` need the
  index; Karaka refuses them when the row loads, after dsh's own checks,
  rather than accept a row it can't honour. dsh's default is `startup`,
  so a row without `openAt` is refused too; the binary's no-row default
  is the base bundle's `never`.
- **Unknown keys are refused**, as every Karaka row does; Cordis's schema
  would drop them.
- **A log that doesn't replay**, in `read_session`, carries
  `SESSION_QUERY_INVALID_SURFACE` with the log's own words. dsh lets
  `Session.create`'s plain error through, which has no code; Karaka's
  error always has one, and this is the nearest in dsh's list.
- **Ids sort by their bytes** where dsh uses `localeCompare`; they agree
  for the ASCII ids Karaka makes.
- **No cancellation signals**, no batch reads (`projectMany`, which
  `persistedReadConcurrency` bounds) and no cache of cold preparations
  (`preparedSessionCacheSize`): the config keeps both numbers for when
  they are ported. Reads are one at a time.
- **`list_events` and `read_surface` replay the log** to fold it, a live
  one included, as dsh's `foldSurface` refolds the events it was given.

### Tests

- **The config, 4** (`tests/config.rs`): the base bundle's row is dsh's
  defaults; every key kept; each refusal in dsh's words; unknown keys and
  the `openAt` values that need an index.
- **The corpus, 10** (`tests/corpus.rs`, over storage faked in memory):
  live over stored, newest first then by id, without storage only live;
  a live header conflicting with the stored one; a failed listing; a cold
  read with its interrupted turn closed and nothing made live or
  written; a live read that never asks storage; not found with and
  without storage; corrupt and failed reads; a stored header that differs
  from the listing; `current`, `shadowed` and `log-only` with the surface
  in model order and an empty log's `None`; search refused.
- **The fold, 1** (`karaka-session/tests/store.rs`): a replacement names
  the nodes it took out, and a refused one records nothing.
- **The binary, 1** (`plugins.rs`): the profile's row parses to the base
  bundle's config; `disabled`, a second row, `first-search`, and
  `application-http` without the service are refused.
- The workspace: 1733 passed and 1 ignored.

### A live check

None that shows more than the tests: no command reads through the new
calls yet. Every `ask`, `chat` and `serve` the CLI tests start now mounts
the service, and `serve`'s history route reads through `observe_session`
as before.

### Next steps

- **B:** `traceSession`, `traceEvent`, `readEvent`, the filters and the
  titles, from `tracing.ts`, `filters.ts` and the title fold.
- **C, when search is wanted:** the SQLite index under `startup` and
  `first-search`, its cursors and generations, with `rusqlite` (bundled).

## Session query, step B: traces, `readEvent`, filters and titles

The rest of the engine's exact reads (`session-query/src/index.ts`),
which every backend inherits: the traces, `readEvent`, the filters, the
titles, and the batch reads the titles use.

### What was ported

- **One fold** (`tracing.rs`, dsh's `analyzeEventLog`): the log replayed
  once, its records classified `current`, `shadowed` or `log-only`, and
  each replacement's shadowed nodes, from `SessionLog::
  surface_replacements` (step A). `list_events` and `read_surface` now use
  it too.
- **`trace_event`** (`traceEvent`): the target's record, the replacement
  that took it out and the chain of replacements after it, the nodes it
  took out itself, the events it cites, and the later events citing it.
  A seq the log lacks is refused before the fold, in dsh's words
  (`session "x" has no event at seq N`, `SESSION_QUERY_EVENT_NOT_FOUND`).
- **`trace_session`** (`traceSession`): from one listing, the known
  parents outward, the descendants as a tree with each level ordered by
  `createdAt` then id, and either the root or the first parent the corpus
  lacks (`Lineage::Complete`/`Partial`, dsh's `complete` flag). A loop in
  the parent chain is refused (`session lineage contains a cycle at "x"`,
  `SESSION_QUERY_INVALID_LINEAGE`).
- **`read_event`** (`readEvent`): the whole event and up to `before` and
  `after` raw events around it, clamped to the log. A window wider than
  `readWindowMax` is refused before the read (`before must be an integer
  between 0 and 50`, `SESSION_QUERY_INVALID_WINDOW`).
- **The filters** (`filters.rs`, `filters.ts`): `filter_sessions` over the
  listing (id, cwd, created-at, parent, availability) and `filter_events`
  over the event documents (seq, time, type, surface, text). A filter list
  is ANDed and each filter's values are ORed. Ranges are checked before
  any read; blank text is checked after it, as dsh compiles the pattern
  only then. The text match is dsh's `compileSessionTextFilter`: trimmed,
  split on whitespace, each word literal, joined by runs of whitespace,
  case-insensitive. JavaScript's `\s` set is spelled out exactly, since
  Rust's `char::is_whitespace` differs in U+0085 and U+FEFF.
- **The event text** (`event_text`, `extractSessionEventText`): user and
  assistant text with tool-call blocks; a tool call's name and arguments;
  a tool result's text and its error's name and code; `todo/write`'s
  statuses and contents; `turn/end`'s `error` and message, `aborted`,
  `max-tokens` or `interrupted`. Everything else has none, and events
  without text get no document (`buildSessionEventSearchDocuments`).
- **The titles** (`title.rs`, `foldSessionTitle`): the last
  `session/title` event's title, message seqs and source (fallback,
  provider with its optional model, or user), with its seq and time.
  `read_title`, `read_title_snapshot` and `read_title_snapshots`.
- **The batch reads** (`corpus::project_many`, `projectMany`): unique ids
  in first-seen order; live sessions projected first; one storage
  listing for the rest; at most `persistedReadConcurrency` stored reads
  at once (`futures-util`'s `buffered`, which keeps the order); a session
  attached meanwhile read live; each failure kept with its session, a
  failed listing given to every session that needed it.

### What consumes these

- dsh's session-reference uses only `listSessions` and `readSurface`
  (step A). Its candidate labels come from the title and subagent
  projections and the projection cache (`index.ts:255-266`), not from
  `readTitle`.
- `traceSession` serves dsh's session-controller and session-log-export;
  `readEvent` serves ui-deliverables; the filters and titles serve the
  experimental session-query tool. None of these is ported or mounted by
  Karaka's TypeScript profile, so nothing in the binary calls the new
  reads yet.

### Departures, with reasons

- **The filters' shapes are types.** dsh checks at run time that values
  are arrays of strings and that kinds and values are known
  (`materialize…Filters`); Rust's enums make those cases unwritable, so
  only the range and text checks remain. A JSON form would bring the
  rest back when a consumer reads filters from a request.
- **Ranges are `f64`**, as dsh's numbers are, so its finiteness checks
  stay; seqs, times and `createdAt` compare exactly below 2^53.
- **A text filter too large for the `regex` crate** is refused as
  `session text filter is too large: …`. JavaScript's `RegExp` has no such
  limit.
- **A malformed `session/title` event** is refused as `stored session
  title at seq N is malformed: …` (`SESSION_QUERY_CORRUPT_SESSION`), kept
  with its session in a batch. dsh doesn't check the event; its copy of
  the source throws on an unknown kind (`assertNever`).
- **`todo/write`** stays a passthrough event in Karaka, and its text is
  read from the raw data the same way.
- **An ignorable unknown event's `sourceEventSeqs`** counts only if it is
  a list of seqs; dsh's `includes` would see whatever was there.
- **Children sort by id bytes** where dsh uses `localeCompare`, as in the
  listing.
- **No cancellation** and **no cache of cold preparations**, as in step
  A.

### Tests

- **Traces, 5** (`tests/traces.rs`): an event's replacement chain,
  citations and derived events, and a missing seq; a session's ancestors
  and its descendants ordered by creation, live and stored; a partial
  lineage, a loop, and a missing target; a window clamped to the log, and
  a missing seq; a window wider than the config refused before the read.
- **Filters, 5** (`tests/filters.rs`): session filters ANDed and ORed
  over live and stored sessions; bad ranges refused before a failing
  listing is reached; text matched literally, ignoring case and spacing,
  with surface, type and seq filters, and blank text refused only after
  the session is found; any run of whitespace alike; the event text dsh
  extracts.
- **Titles, 4** (`tests/titles.rs`): the last title wins, with its source,
  seq and time; a malformed source refused and a rename read; a batch in
  first-seen order with duplicates dropped, a missing and a broken
  session kept apart, one listing and one read per stored session; a
  failed listing failing only the stored sessions.
- The shared storage fake moved to `tests/common/mod.rs`, which now
  counts listings and opens.
- The workspace: 1747 passed and 1 ignored.

### A live check

None. No command reads through these calls: Karaka's profile mounts none
of their consumers.

## Credentials, step A: the `.env` layers

`credentials-local` is the last row of Karaka's TypeScript profile not
ported (`packages/karaka/agent/cordis.patch.yml:7-8`, with no config; dsh's
base bundle mounts it the same way, `bundle/base/cordis.patch.yml:113-126`).
Its value comes in four layers, highest first: its own store,
`$DSH_HOME/.credentials.yaml`; the inherited process environment; the
invoking directory's `.env`; and the harness home's `.env`. The last
three aren't the provider's: dsh's CLI reads them when it starts a
profile (`loadLayeredEnv`, `boot/app-boot/src/index.ts:136-259`, called
from `apps/cli/src/bin.ts:36`), and the provider reads them from that
snapshot. This step ports that launcher half.

### Steps

- **A (this one):** the harness home and the `.env` layers, which the
  binary reads before it starts a run.
- **B:** the store, read with dsh's checks, and `resolve`/`describe` in
  dsh's order with each layer's source; the model keys and server-auth's
  references resolved through it.
- **C, when something writes credentials:** `set`/`unset`, the records'
  writes, the cross-process lock and atomic `0600` write, and the
  watcher. dsh's writer is its Models page; Karaka's profile has none.

### What reads credentials in what is ported

- **The model keys:** `ANTHROPIC_API_KEY`, `DEEPSEEK_API_KEY` and
  `OPENAI_API_KEY`, read from the environment once at start
  (`karaka/src/config.rs:124,173,224`). dsh's adapters resolve their
  `apiKeyEnv` through `ctx.credentials` on each request
  (`llm-deepseek-api-key/src/index.ts:19-34`, `llm-pi-ai/src/index.ts:190-210`).
- **server-auth:** each application's `chatCredential` and
  `toolCredential`, through the `Credentials` port (`EnvCredentials`, the
  environment only), as Karaka's `server-auth` resolves them through
  `ctx.credentials` (`packages/karaka/server-auth/src/index.ts:107,123`);
  `mcp-application` sends the tool credential it resolves.
- **The stand-ins** for Play This Life's service tokens
  (`ServiceCredentials`, `usageCredential`, `serviceCredential`), also
  through the port.
- **Not through credentials:** browser-auth's public keys and the
  assessment events' key are config values (Play This Life's file fills
  them from `!!js` environment reads); Postgres reads its URL variable
  directly (`session-postgres`'s `urlEnvironment`), as Play This Life's
  plugin does.

After this step all of these see a `.env` value, because the launcher
copies the files' values into the process environment, as dsh's does.
Until B, a value from a `.env` reports the source `env`, where dsh's
provider would say `project-env` or `user-env`.

### What was ported

- **`karaka-launch-environment`**, a new crate with no dependencies:
  - **The homes** (`home.rs`, dsh's `home-paths`): `resolve_dsh_home` and
    `resolve_agents_home` (configured, else the variable unless blank,
    else `~/.dsh` or `~/.agents`), `expand_home` and `absolute`. They
    moved here from `karaka-skill-filesystem`, which now uses them, so
    there is one copy.
  - **`parse_env`** (`dotenv.rs`): Node's `util.parseEnv`, which dsh's
    CLI uses: `\r` dropped, blank and `#` lines skipped, `export `
    stripped, double quotes with `\n` expanded, single quotes and
    backticks kept as written, each spanning lines; unquoted values cut
    at `#` and trimmed; a later key replacing an earlier one in place.
  - **The snapshot** (`layered.rs`, dsh's `createLaunchEnvironmentSnapshot`
    and `loadLayeredEnv`): `get` and `get_from` by source (`process`,
    `project-env`, `user-env`), each file value with its path. Both
    files are read and checked before either is used; one that sets a
    bootstrap-only name (dsh's 49 names and four prefixes, in any case)
    refuses the launch in dsh's words, except a proxy in the home's own
    file; one that can't be read is warned about (`failed to load .env:
    …`) and skipped; an absent one is skipped quietly; a home that is
    the invoking directory is read once, as the project's.
- **The binary** (`main.rs`): `main` is no longer `#[tokio::main]`. It
  parses the command line, then, for `ask`, `chat` and `serve`, loads
  the layers and sets the files' values in the process environment where
  it has none, while it is the process's only thread (the one `unsafe`:
  `std::env::set_var`), and only then starts the runtime.
  `provision-postgres` doesn't read them: dsh reads them only for a
  profile run.

### Departures, with reasons

- **The parser is Node's, recalled.** It can't be diffed against Node
  here; the open end asks for one check of its edge cases.
- **An unreadable file's warning** carries Rust's I/O error text, not
  Node's `String(error)`.
- **The harness home is `DSH_HOME`, else `~/.dsh`**, as dsh resolves it;
  Karaka's TypeScript CLI sets `DSH_HOME` to `KARAKA_HOME` or
  `<project>/.karaka` (`packages/karaka/agent/src/bin.ts:23-28`). Kept as
  an open end with the setting that matches it.
- **Names are exact**, as on POSIX; dsh folds them on Windows.

### Tests

- **The launch environment, 12** (`karaka-launch-environment/tests/`):
  dsh's `loadLayeredEnv` cases: user under project under inherited, and
  what the process gains; each bootstrap case refused before anything
  applies; the home's proxy below an exported one, and the home still
  refusing a CA path; the project's proxy naming the home file as the way
  out, and the plain remedy; a home that is the invoking directory; each
  value's layer and path; an unreadable layer warned about and an absent
  one not. The parser's plain lines, comments and `export`; quotes;
  malformed lines and a later key. The homes' resolution, and the path
  helpers moved from skill-filesystem.
- **The binary, 2** (`tests/cli.rs`): a key from the home's `.env`, then
  the project's over it, then an exported one over both, each sent to a
  stand-in Anthropic; a `.env` that sets `PATH` stops the run with dsh's
  message.
- The CLI tests' harness now refuses to run when a `.env` sits in the
  test's own directory, so no test reads a real one; every run's
  `DSH_HOME` was already a directory that doesn't exist.
- The workspace: 1760 passed and 1 ignored.

### A live check

None is needed beyond the CLI tests, which run the binary against
stand-ins with `.env` files in temporary directories. A real run must not
point at a real `.env` or `~/.dsh` for a check.

## Credentials, step B: the store, and keys through it

The provider half of `credentials-local`
(`credentials/credentials-local/src/index.ts`), read-only, and the
binary resolving through it what dsh resolves through `ctx.credentials`.

### What was ported

- **`LocalCredentials`** (`karaka-credentials/src/local.rs`):
  - **The store's path** (`resolveSpec`): `path`, else `<harness
    home>/.credentials.yaml`, the home from `dshHome`, `$DSH_HOME` or
    `~/.dsh`.
  - **The load** (`loadInitial`, `assertOwnerOnly`,
    `parseCredentialsDocument`). A store with group or other permission
    bits is refused before it is read, and an absent one must sit under
    a directory. An absent, empty or comment-only store is empty.
    Otherwise it must be a mapping with `version: 1` (a flat mapping gets
    dsh's message for the pre-release layout, another version dsh's
    version message). `refs` maps reference names to non-empty strings.
    `records` maps `<scope>/<id>` keys (`[a-z][a-z0-9-]*` each) to an
    `api-key` record (optional `key`, optional `env` of reference names
    to non-empty strings) or a `grant` record (a payload that JSON can
    hold, so `.inf` and `.nan` are refused). Unknown fields, kinds and
    empty values are refused in dsh's words. Other top-level keys are
    warned about by name and resolve nothing. No message quotes a value:
    a YAML error gives the parser's phrase and its position, and a
    duplicate key dsh's code, `DUPLICATE_KEY`.
  - **`resolve` and `describe`** (dsh's): the store's `refs` (`file`),
    then the inherited process environment (`env`), then the project's
    and the home's `.env` (`project-env`, `user-env`), the first
    non-empty value winning. The environment is the launch snapshot's
    process layer, so a `.env` value copied into the process still
    reports its file.
  - **The records' reads**: `read_record` and `list_records` (dsh's
    `readRecord`, `listRecords`); nothing in Karaka reads them yet.
- **The binary** (`karaka/src/launch.rs`): `main` loads the `.env` layers
  and then the store, before the runtime starts; a store it can't trust
  stops `ask`, `chat` and `serve` with the provider's message, as dsh's
  activation does. The three model keys (`ANTHROPIC_API_KEY`,
  `DEEPSEEK_API_KEY`, `OPENAI_API_KEY`), which dsh's adapters resolve as
  their `apiKeyEnv`, are read through it; the `Credentials` port every
  credential reference resolves through (server-auth's chat and tool
  credentials, the service-token stand-ins) is now the local provider.
  Every other setting is read from the process environment as before.

### Departures, with reasons

- **Read-only.** `set`, `unset`, `modifyRecord`, `deleteRecord`, the
  comment-preserving patch, the lock, the atomic write and the watcher
  are step C, which waits on something that writes credentials. So
  `describe` says `writable: false`, and the model keys are read once,
  at start (open ends).
- **The flat layout is refused, not upgraded.** dsh rewrites it in place
  once; Karaka never wrote one.
- **The YAML parser is `yaml-rust2`**, as skill-filesystem's is: its
  error phrases and positions stand in for the `yaml` package's codes,
  except a duplicate key's. Several documents in one file are refused as
  `MULTIPLE_DOCS`, the `yaml` package's code.
- **No row.** The provider is always mounted with dsh's defaults, as the
  profile mounts it; a row with config is refused (open ends).
- **The missing-key messages** stay the binary's (`ANTHROPIC_API_KEY is
  not set…`); dsh's adapters name the credentials service.

### Tests

- **The local provider, 7** (`karaka-credentials/tests/local.rs`): the
  four layers in order with each source, and an empty value as none;
  absent, empty and comment-only stores; the store's path from the
  config, `DSH_HOME` and `~`; a store others can read, and one under a
  file; every document refusal in dsh's words, none quoting a value, and
  names outside the grammars; malformed YAML and a duplicate key with a
  position and no line; records read, a foreign top-level key warned
  about by name.
- **The `.env` parser against Node, 1**
  (`karaka-launch-environment/tests/dotenv.rs`): the coordinator's 36
  cases with Node 24.19.0's `util.parseEnv` output, as Rust literals.
- **The binary, 1 new and 1 changed** (`tests/cli.rs`): the store's
  model key wins over an exported one, and a store others can read stops
  the run with the provider's message; the application chat test now
  keeps `APP_CHAT` in the harness home's store, which server-auth
  resolves through.
- The workspace: 1769 passed and 1 ignored.

### Running Play This Life

The gap list from step A now lives in `running-play-this-life.md`, its
own document, a checklist of Play This Life's rows, `.mjs` modules and
variables, each ticked when the binary can express it. This step ticks
`credentials` and the `.env` files.

### A live check

None that needs a real key: the CLI tests run the binary with a store in
a temporary harness home. A real check must not use the real `~/.dsh`.

## The gap list, 1: `tool-todo`'s row

dsh's `tool-todo` takes one key, `allowParallelInProgress`, which its
schema requires (`todo/tool-todo/src/index.ts:41-43`); dsh's base bundle
mounts it globally with `true` (`bundle/base/cordis.patch.yml:437-440`),
and Play This Life's file sets `false`.

- **The row** (`plugins.rs`): `tool-todo` or `@deepseek-ai/dsh-tool-todo`,
  `Row<TodoRow>`, whose default is the base bundle's `true`. Its one key
  is required (`… needs "allowParallelInProgress", true or false`);
  another key is refused; `disabled: true` takes the tool away; a second
  row is refused.
- **The binary** (`chat.rs`) mounts the tool from the row.
- **Tests:** the row's parse (`plugins.rs`), and a CLI run each way: the
  single-task description with `false`, the parallel one without a row,
  no `todo_write` when disabled.

## The gap list, 2: the question tool in one preset

dsh's base bundle and Karaka's TypeScript profile don't mount
`tool-ask-user` at all. dsh's web-app presets carry it as a row of each
preset, with no config (`bundle/web-app/presets/standard.patch.yml:110-111`),
and Play This Life's main-agent mounts it through `./tools.mjs`, which
calls `agent.ctx.plugin(…)` on `agent/created`. Either way it lives in
each agent's own context, where no restriction reaches; main-agent's
allow list doesn't name it ("Questions are agent-local").

- **`AskUserPresetPlugin`** (`karaka-tool-ask-user`): the tool filed in
  the preset's scope, with dsh's config (`mode`, `timeout`) checked by
  `resolve_config`.
- **The preset row** (`presets.rs`): `tool-ask-user` or
  `@deepseek-ai/dsh-tool-ask-user`, with `mode` and `timeout`.
- **The process-wide mount** (`chat.rs`): only without a presets file,
  where every session is as dsh's standard preset's. With presets, only a
  preset's row mounts it, as Karaka's profile mounts it nowhere else.
- **The registry** (`karaka-tools`): a scope's restriction now masks what
  that scope inherits, never the tools filed in it. dsh files a preset's
  plugins, its tool policy among them, in each agent's own context, where
  `view` leaves the context's own tools outside every restriction
  (`core/tools/src/index.ts:1186-1217`); Karaka files them in the
  preset's layer, so the same rule has to cover that layer. Before, a
  preset's allow list hid the preset's own tools from its sessions, and
  naming them was refused as unknown global tools. A session's own
  restriction still masks what it inherits from its preset.
- **Tests:** the new registry rule (`tests/scoped.rs`); the row's
  refusals (`presets.rs`); a CLI run with two presets, where only the one
  with the row offers `ask_user_question`, with neither policy naming it.

Considered and dropped: filing the tool in each agent's session scope
from `AgentOpenHooks`, as `tools.mjs` does. The CLI opens an agent under
the default preset and selects `--preset` afterwards, before the first
turn, so a session-scoped tool would stay with the wrong preset; the
preset's layer follows the selection.

## The gap list, 4: the owner variables

Karaka's TypeScript identity reads none of `KARAKA_APPLICATION_ID`,
`KARAKA_TENANT_ID` or `KARAKA_USER_ID`; the CLI owner is the Rust
binary's own (HTTP ingress, step 3). Play This Life's environment sets
the first two for its rows, and the binary refused to start without the
third. Now only `KARAKA_USER_ID`, which only the binary reads, asks for
an owner, and it needs the other two (`KARAKA_USER_ID names the owner of
the run's session with KARAKA_APPLICATION_ID and KARAKA_TENANT_ID, so it
needs both; … not set`). The config and CLI tests changed with it.

## The gap list, 3: several model providers (proposed, not built)

dsh mounts each LLM adapter as its own row, and each registers routes:
`llm-deepseek-api-key` registers `deepseek-official` (config `apiKeyEnv`,
`thinking`, `reasoningEffort`, `maxTokens`, …;
`llm/llm-deepseek-api-key/src/config.ts`), and `llm-pi-ai` registers one
route per `providers` entry (`apiKeyEnv`, `reasoning`, `models` with
`contextWindow` and `maxTokens`, and compat settings;
`llm/llm-pi-ai/src/config.ts`). `agent-default-model` (`provider`,
`model`, `reasoningEffort`, all required but the last) picks the default
route. Play This Life's file has both adapters and defaults to
`anthropic`/`claude-haiku-5-5`; Karaka's profile has DeepSeek alone.

The binary already holds several routes in one `ModelRegistry`
(`tests/routes.rs` runs Anthropic and DeepSeek side by side); what's
missing is the configuration. A plan, three commits:

1. **Provider rows.** `KARAKA_PLUGINS` rows named as the profile names
   them: `llm-deepseek` (`@deepseek-ai/dsh-llm-deepseek-api-key`) with
   dsh's keys, and `llm-pi-ai` (`@deepseek-ai/dsh-llm-pi-ai`) whose
   `providers` entries become Anthropic or OpenAI-compatible routes by
   their pi-ai API, each with `apiKeyEnv` resolved through the
   credentials and `models` added to the route's catalog. A key a row
   takes that the binary's adapters can't honour is refused, not
   ignored.
2. **`agent-default-model`.** The row's `provider`, `model` and
   `reasoningEffort` choose the default, checked against the registered
   routes at start; `KARAKA_MODEL` and `KARAKA_EFFORT` stay as they are
   when no row is given.
3. **Coexistence with `KARAKA_PROVIDER`.** With no provider rows the
   binary works exactly as now. With rows, `KARAKA_PROVIDER` and the
   provider variables (`KARAKA_ROUTE`, `*_BASE_URL`, `DEEPSEEK_THINKING`,
   `ANTHROPIC_CACHE`) are refused rather than merged, so one place says
   where requests go; or, if mixing is wanted, `KARAKA_PROVIDER` adds one
   more route named as now. That choice is yours.

Open questions for the plan: whether a route's display name and
`settingsNs` (dsh's Models page) matter without a settings service
(probably not); how `maxTokens` per model interacts with
`KARAKA_MAX_TOKENS` (the row's wins for its route); and whether pi-ai
compat settings beyond `apiKeyEnv`, `reasoning` and `models` are needed
by any deployment Karaka runs (Play This Life uses none).

## Model providers, step 1: the `llm-deepseek` row

The plan (see "The gap list, 3") with the coordinator's decision: with a
provider row, the rows say where requests go, and the variables that say
it otherwise are refused.

### What dsh does

`llm-deepseek-api-key` registers one route, `deepseek-official`
(`llm-deepseek-api-key/src/index.ts:15`), with the protocol fields of
`llm-deepseek` (`llm-deepseek/src/config.ts:91-110`) and `apiKeyEnv`
(`DEEPSEEK_API_KEY` unless set). Its key resolves through the
credentials on each request, and a request that finds none fails with
`MISSING_CREDENTIAL` (`index.ts:19-34`); the route stays registered. Its
endpoint is `baseURL`, else `DEEPSEEK_BASE_URL`, else DeepSeek's
(`config.ts:300`).

### What was ported

- **`providers.rs`** (new, in the binary): the row's parse into a
  `RouteRow` (route, `apiKeyEnv`, adapter, endpoint, effort, output
  limit, window, models), and its `Provider`, the key resolved through
  the credentials.
  - Honoured: `apiKeyEnv`, `baseURL`, `thinking`, `reasoningEffort`
    (`off` only with thinking disabled, as dsh says; Karaka's profile
    turns reasoning off by turning thinking off), `maxTokens`,
    `defaultContextWindow`, `models` (`id`, `contextWindow`,
    `maxTokens`).
  - Refused with `… is dsh's, but Karaka's DeepSeek adapter can't
    honour it; remove it`: the image and file limits,
    `streamIdleTimeoutMs`, and `retryPolicy` (open end). `protocol` gets
    dsh's message; other keys are unknown.
- **A route without a key** (`karaka-model`'s `MissingCredential`,
  `with_missing_credential` on both adapters): registered, sized by its
  catalog, and each call refused before anything is sent, with dsh's
  message (`llm-deepseek: no API key for provider route
  "deepseek-official"; store DEEPSEEK_API_KEY through the credentials
  service …`), naming Karaka's store where dsh names its Models page.
  The kind is `AUTH`; dsh's code is `MISSING_CREDENTIAL`.
- **The config** (`config.rs`): `from_env_with(lookup, credential)` reads
  the plugins file once (it now lives in `Config::global`, which
  `loop_plugins` takes). With a provider row, the binary's own routing
  variables are refused (`X is set, but <row> configures the model
  providers; with provider rows only the rows say where requests go, so
  unset X`): `KARAKA_PROVIDER`, `KARAKA_ROUTE`, `KARAKA_MAX_TOKENS`,
  `KARAKA_MAX_RETRIES`, and Karaka's coinages `ANTHROPIC_CACHE`,
  `ANTHROPIC_THINKING_DISPLAY` and `DEEPSEEK_THINKING`, which neither dsh
  nor pi-ai nor the vendors' SDKs read. Vendor names are left as dsh
  leaves them: `DEEPSEEK_BASE_URL` is the DeepSeek row's fallback
  endpoint; `ANTHROPIC_BASE_URL` and `OPENAI_BASE_URL` are ignored, since
  no dsh row reads them (pi-ai 1.1.0 always passes the route's own
  `baseURL` to its SDK clients, `api/anthropic-messages.js:756`, and its
  provider data lists no base-URL variable for `anthropic` or `openai`,
  `llm-pi-ai/src/provider-data.generated.ts:12`). The first row's route
  is the default, with `KARAKA_MODEL` or its own model; `model_plugins`
  mounts the registry and every route.
- **The binary** (`main.rs`, `launch.rs`): `launch::credential` resolves
  any reference through the store over the launch environment.

### Departures, with reasons

- **Only the binary's own names are refused.** A first cut refused the
  vendors' base-URL variables too, and an ambient `ANTHROPIC_BASE_URL`
  stopped a DeepSeek-only run; the vendor names now follow dsh, read
  where its row reads them and ignored where it doesn't.
- **Keys are read once, at start**, as before; a missing one no longer
  fails the start for a row's route, as in dsh.

### Tests

- **The row, 3** (`providers.rs`): the keys honoured and the provider
  built with the resolved key; a row without a key (the default
  reference, the default model, dsh's message, and the endpoint from
  `DEEPSEEK_BASE_URL`); each refusal, and `off` with thinking disabled.
- **The binary, 4** (`tests/cli.rs`): an ask through the row's route
  with its key reference, output limit and effort and no
  `KARAKA_PROVIDER`; three of the binary's variables refused, naming the
  row; an ambient `ANTHROPIC_BASE_URL` and `OPENAI_BASE_URL` ignored; a
  row without a key failing the turn with dsh's message, nothing sent.
- The workspace: 1780 passed and 1 ignored.

### A live check

The step 3 live check covers it: a real DeepSeek ask through the row.

## Model providers, step 2: the `llm-pi-ai` row

### What dsh does

`llm-pi-ai`'s config is `providers`, a dict keyed by route
(`llm-pi-ai/src/config.ts:347-350`); each profile names an `apiKeyEnv`,
an `api` and a `baseURL` (else pi-ai's catalog's for the route's
models), `models`, defaults, `reasoning`, `cacheRetention` and many
compat and transport settings (`config.ts:323-345`). A profile that
names a key resolves it through the credentials per request and fails
loud without it; one that names none defers to pi-ai's own environment
discovery (`index.ts:190-210`). pi-ai 1.1.0's catalog gives `anthropic`
`anthropic-messages` at `https://api.anthropic.com`, `deepseek`
`openai-completions` at `https://api.deepseek.com`, and `openai`
`openai-responses` (`providers/data/*.json`).

### What was ported

- **`pi_ai`** (`providers.rs`): a route per `providers` entry.
  - `anthropic-messages` is served by the Anthropic crate's Anthropic
    profile, `openai-completions` by the OpenAI-compatible crate. Another
    API is refused (`… uses api "x", which Karaka's adapters don't speak`).
  - Without `api` or `baseURL`, the catalog's, for the three routes above;
    else dsh's messages (`… needs an api; the installed catalog does not
    describe it …`, `… needs a baseURL; …`).
  - Honoured: `apiKeyEnv`, `displayName` (nothing shows it), `models`
    (`id`, `contextWindow`, `maxTokens`), `defaultContextWindow`,
    `reasoning` (`low` to `max`), and, for Anthropic routes,
    `defaultMaxTokens` and `cacheRetention`.
  - Refused as unhonoured: `compat`, `modelOverrides`, `defaultInput`,
    `headers`, `thinkingBudgets`, the transport and timeout settings, the
    image limits and `retryPolicy`; `reasoning` `off` and `minimal`; and
    `cacheRetention` and `defaultMaxTokens` on an OpenAI-compatible
    route. dsh's removed fields (`provider`, `maxRetries`,
    `maxRetryDelayMs`) and an array of profiles get dsh's messages.
  - A named key nothing supplies: the route registers and refuses each
    call with dsh's message (`llm-pi-ai: no credential for provider route
    "x"; its profile resolves X, which is not set — …`). An unnamed one is
    read from the process environment, the provider's own variable
    (`ANTHROPIC_API_KEY`, `DEEPSEEK_API_KEY`, `OPENAI_API_KEY`), as pi-ai's
    discovery would; an OpenAI-compatible route with neither needs no
    key, as a local server doesn't.
- **The rows together** (`plugins.rs`): `llm-pi-ai` or
  `@deepseek-ai/dsh-llm-pi-ai` (Play This Life's id is `llm-anthropic`,
  its name the package). A route a second row registers is refused,
  naming both rows, as dsh's registry refuses a second adapter on one
  route.

### Departures, with reasons

- **pi-ai's environment discovery** is the provider's one API-key
  variable; pi-ai's also tries OAuth and workspace tokens
  (`provider-data.generated.ts:12`), which Karaka's adapters don't send.
- **The message for an unnamed key nothing supplies** is Karaka's
  (`llm-pi-ai: no credential for provider route "x"; pi-ai's environment
  discovery found no X`): pi-ai would fail inside its SDK.
- **An Anthropic route shows reasoning summaries**, as
  `KARAKA_PROVIDER=anthropic` does, for the answer printer.

### Tests

- **The row, 2** (`providers.rs`): two routes, Anthropic and a local
  OpenAI-compatible one, with their keys, models, efforts and endpoints,
  a named key missing, and `deepseek` from the catalog; each refusal.
- **The binary, 1** (`tests/cli.rs`): Play This Life's `anthropic` route
  beside an `llm-deepseek` row, answering with the row's key, model,
  output limit and effort; a second row on `deepseek-official` refused.
- The workspace: 1783 passed and 1 ignored.

### A live check

Step 3's.

## Model providers, step 3: the `agent-default-model` row

### What dsh does

`agent-default-model` (`core/agent-default-model/src/index.ts:51-55`)
holds `provider` (a registered route) and `model`, both required, and an
optional `reasoningEffort`; an agent uses it until a session selects
another. Karaka's profile sets `deepseek-official`; Play This Life's file
sets `anthropic` and `claude-haiku-5-5`.

### What was ported

- **The row** (`plugins.rs`): `agent-default-model` or
  `@deepseek-ai/dsh-agent-default-model`, with the three keys, the two
  required (`… needs "model"`), others refused, one row at most.
- **The selection** (`config.rs`): the row's route must be one the
  provider rows (or `KARAKA_PROVIDER`) register; otherwise the start
  fails with the registry's own words, `no model is registered under the
  route "x"; the routes are: …`, at the row. That route becomes the
  loop's default and its provider moves to the front; the row's model
  and effort replace `KARAKA_MODEL` and `KARAKA_EFFORT`, which are
  refused beside it (`X is set, but <row> names the default model; unset
  X`).
- Without the row, everything is as in steps 1 and 2.

### Tests

- **The row, 1** (`plugins.rs`): dsh's three keys, a missing `model`, an
  unknown key.
- **The binary, 2** (`tests/cli.rs`): the row picking DeepSeek though the
  Anthropic row comes first, with its model and effort; `KARAKA_MODEL`
  and `KARAKA_EFFORT` refused beside it; a route no row registers
  refused. And `serve` with both routes: a chat on the default answers,
  a chat that selects `anthropic` through the application route
  (`POST /v1/chats/<id>/model`) is refused there, its key unset, and the
  DeepSeek chat answers again; DeepSeek gets exactly two requests.
- The workspace: 1786 passed and 1 ignored.

### A live check

`scratchpad/live-two-routes.sh` (outside the repository) runs `karaka
serve` with an `llm-deepseek` row, an `llm-pi-ai` `anthropic` route
whose key is a deliberately invalid literal, and `agent-default-model`
on `deepseek-official`, in a fresh scratch directory with `DSH_HOME`
inside it. Over the application routes it creates two chats, prompts the
DeepSeek one, selects `anthropic` for the other and prompts it, then
prompts the DeepSeek one again, printing each answer and turn end. A
rehearsal with dummy keys reached both providers: DeepSeek refused the
dummy key, Anthropic answered `invalid x-api-key` for the Anthropic chat
only.

## Patch files, step A: `--patch` over the built-in rows

### What dsh does

- **A patch file** is a top-level YAML list of patch entries, parsed with
  js-yaml's JSON schema plus `!!js` (`vendor/include/src/index.ts:9-25`);
  a file that isn't a list of mappings fails the boot
  (`boot/app-boot/src/index.ts:564-583`). Rows an `insert` names by a
  relative or absolute path are anchored beside the patch file
  (`index.ts:550-560`) and imported as modules.
- **Composition** (`applyEntryPatches`, `include/src/index.ts:57-118`): an
  `insert` appends its rows at the root, or with an `id` to that group's
  rows, indexing them for later patches; any other patch needs an `id` and
  sets each of its fields on the row, whole; a `name` that differs from
  the row's, or a missing row, is warned about and skipped.
- **Layers**: the profile's bundle patches, then the user's, then each
  `--patch`, as one list over an empty root (`composeEntries`,
  `profile.ts:816-823`). Play This Life's `karaka.cordis.yml` is a
  `--patch` over Karaka's profile (`@karaka-ai/agent`'s `bin.ts` runs
  `dsh --profile karaka --patch <file>`).

### Steps

- **A (this one):** the file, the patch algorithm, the built-in rows,
  and turning the composed rows into the binary's settings: global rows
  by package name, agent presets inline, the registry's default, the
  `sessions`, `system-prompt` and `webserver` rows.
- **B:** `cordis:include` in a preset, with dsh's path resolution, and a
  preset plugin row's `disabled`.
- **`!!js` and rows named by a file path** stay refused: design questions
  for Play This Life, listed below.

### What was ported

- **`patch.rs`** (new):
  - `load`/`parse`: the list of mappings, with dsh's messages; every
    `!!js` scalar refused with its line and column (`… the !!js value `…`
    needs a JavaScript engine, which Karaka doesn't have; write the value
    it computes`), found from the parser's tagged events before the
    document is read.
  - `apply`: dsh's algorithm, its warnings in dsh's words, printed as
    `karaka: --patch <file>: …`.
  - `builtin_rows`: Karaka's profile's 27 rows, ids, names, `inject` and
    configs, each `!!js` computed in Rust from the variables it reads
    (`KARAKA_MODEL`, `KARAKA_MCP_*`, `KARAKA_APPLICATIONS`,
    `KARAKA_BROWSER_*`, `KARAKA_HOST`/`PORT`, `KARAKA_SYSTEM_PROMPT`,
    `KARAKA_PRESET_TOOL_ALLOW`, and `$DSH_HOME/sessions`).
  - `compose`: rows named by a path refused; Karaka's engine rows
    (timer, credentials, llm, session, tools, agent, loop, identity,
    fs-local, skill, tool-skill, approval, user-questions) accepted, but
    not turned off or configured; `working-directory` without config;
    `sessions` (root, `compression`, or off), `system-prompt`
    (`includeHarnessIdentity`, `includeRuntimeContext`, `personaPrefix`),
    `webserver` (`host`, `port`), `agent-preset-registry` (`default`) and
    `agent-preset` rows; every other row through the `KARAKA_PLUGINS`
    parser by its package name (`plugins::parse_rows`).
- **The binary**: `--patch <file>` for `ask`, `chat` and `serve`. With it,
  `KARAKA_PLUGINS`, `KARAKA_PRESETS`, `KARAKA_PRESET`, `KARAKA_SESSIONS`
  and `KARAKA_SYSTEM` are refused (`X is set, but --patch <file> says what
  runs; …`), so one source says what runs. Presets come from the rows
  (`presets::from_rows`), sessions from the `sessions` row (raw lines, as
  the profile writes them), the prompt from `system-prompt`, `serve`'s
  address from `webserver`. The built-in `agent-default-model` reads
  `KARAKA_MODEL`, as the profile does, so the variable is refused only
  beside a row the file wrote.

### Departures, with reasons

- **No JavaScript**: `!!js` is refused rather than evaluated; the
  built-in rows compute the profile's own expressions in Rust.
- **No module rows**: a row named by a path is refused.
- **Karaka's engine rows can't be turned off or configured**, since the
  binary is built of them.
- **YAML's core schema** reads the file, not js-yaml's JSON schema
  (open end).
- **One patch file**, where dsh takes several `--patch` flags.

### Play This Life's rows these two refusals block

`!!js` values (each needs a literal, or a Karaka-side mapping):

- `llm-deepseek.maxTokens` (`KARAKA_MAX_OUTPUT_TOKENS ?? 393216`);
- `agent-default-model.model` (`KARAKA_MODEL ?? 'claude-haiku-5-5'`);
- `sessions.disabled` (`Boolean(KARAKA_DATABASE_URL)`);
- `browser-auth`: `applicationId`, `issuer`, `audience`,
  `maxTokenAgeSeconds`, `keys[0].id`, `keys[0].publicKey`;
- `application-http.browserOrigins`;
- `working-directory.defaultDirectory` (`process.cwd()`, the binary's
  default anyway);
- `llm-anthropic.providers.anthropic.reasoning` and its model's
  `maxTokens`;
- `delegated-access.admissionUrl`, `.origins`;
- `session-persistence-postgres.disabled`, `.caFile`;
- `assessment-events`: `tenantId` and its other environment-filled keys;
- `play-this-life-tools.applicationId`, `.url`;
- `application-run-policy.usageUrl`, `.maxSteps`, `.maxDurationMs`;
- completion-assessment's `skill-filesystem.customSkillDirs`
  (`process.cwd() + '/agents/completion-assessment/skills'`).

Rows named by a file path, and what each would map to:

- `./plugins/delegated-access/index.mjs`: nothing; not ported.
- `./plugins/session-postgres/index.mjs`: `@play-this-life/session-postgres`
  (ported).
- `./plugins/assessment-events/index.mjs`:
  `@play-this-life/assessment-events` (ported, stand-in token).
- `./plugins/application-run-policy/index.mjs`:
  `@play-this-life/application-run-policy` (ported, stand-in signer).
- `./persona.mjs` and `../persona.mjs` (three agents):
  `@deepseek-ai/dsh-persona`; main-agent's `guides` wrapper isn't ported.
- `../skill-filesystem.mjs` (two agents): `@deepseek-ai/dsh-skill-filesystem`.
- `./tools.mjs` (main-agent): a `tool-ask-user` row in its preset.

### Tests

- **The engine, 3** (`patch.rs`): dsh's algorithm (a field replaced
  whole, root and group inserts, a later patch on an inserted row, a
  name mismatch, a missing row, a non-group insert, a patch without id);
  `!!js` refused with its line and column, a non-list file and a
  non-mapping entry; a path-named row and a disabled engine row.
- **The binary, 2** (`tests/cli.rs`): a file shaped like Play This
  Life's, with literal values, written fresh: the DeepSeek row patched by
  id, `agent-default-model` on `anthropic`, the registry's default, the
  built-in preset off, an inline `main-agent` preset with a persona and a
  tool policy, `fs-local`, an `llm-pi-ai` `anthropic` route and a
  `tool-todo` row inserted; the ask reaches the Anthropic stand-in with
  the row's key, model, output limit and effort, the persona alone (the
  profile's prompt rows), `todo_write` single-task, and the run stored
  under the harness home. And the refusals: a `!!js` value at its line,
  a path-named row, `KARAKA_PLUGINS` beside the file.
- The workspace: 1791 passed and 1 ignored.

### A live check

The CLI fixture is the check: a real run needs Play This Life's own file,
which `!!js` and path-named rows still block.

## Patch files, step B: `cordis:include` in a preset

### What dsh does

- **A preset's plugins** are mounted in a context extended with the base
  of the registry's own context (`agent-preset-registry/src/index.ts:
  82-109`), and the registry is a row of the profile, so that base is the
  root include's: the profile's directory (`app-boot/src/index.ts:1222`),
  `$DSH_HOME/profiles/<profile>` (`profile.ts:169-176`). Karaka's launcher
  runs dsh with the profile `karaka` and `DSH_HOME` set to `KARAKA_HOME`,
  else `DSH_HOME`, else `./.karaka` (`packages/karaka/agent/src/bin.ts:
  23-28`), which is why Play This Life writes `../../../agents/…`.
- **`cordis:include`** (`vendor/include/src/index.ts`): `config.path`
  resolved as a URL against the tree's base, nothing checked about where
  it leads; `.json`, `.yaml` or `.yml` only (`extension "x" not
  supported`); a missing file is `config file not found: <file>` unless
  `initial` is given, which dsh writes; the file must be a top-level list
  of entries (`config file must be a top-level array of entries:
  <file>`); its `patches` applied with the same algorithm; and its rows'
  base is the file's own directory, so a nested include is read from
  there.

### What was ported

- **The home and the profile** (`main.rs`, `patch.rs`): with `--patch`,
  the binary sets `DSH_HOME` as Karaka's launcher does before it reads
  anything, so the `.env` layers, the credential store, the sessions and
  the includes all agree; `profile_dir` is `$DSH_HOME/profiles/karaka`,
  the profile the built-in rows stand for, and a preset's rows are read
  from there.
- **`expand`** (`presets.rs`): a preset's plugin rows, each
  `cordis:include` (or `@deepseek-ai/cordis-plugin-include`) read in its
  place with dsh's checks and messages, its `patches` applied, its rows
  expanded from its own directory; a row with `disabled: true` left out,
  an include too; a row named by a path refused naming the file and row;
  an include that includes itself refused.
- **`entry_list`** (`patch.rs`): an included file, YAML or JSON, `!!js`
  refused at its line.

### Departures, with reasons

- **`initial` is refused**: dsh writes the missing file; Karaka reads
  only.
- **An include that includes itself** is refused; dsh would recurse.
- **Includes outside a preset**, and `cordis:group` rows, aren't read yet
  (open end).
- **Without `--patch`**, the harness home stays dsh's (`DSH_HOME`, else
  `~/.dsh`): only a patch run stands for Karaka's profile.

### Tests

- **The binary, 1** (`tests/cli.rs`): Play This Life's layout, written
  fresh: the patch file in the project, `KARAKA_HOME` at `.karaka`, a
  `main-agent` preset including `agents/main-agent/agent.cordis.yml` by
  `../../../`; that file has a persona, a disabled question tool, and an
  include of `../shared/tools.cordis.yml` with a patch replacing its tool
  policy's config. The ask sends the persona alone and `todo_write`
  alone, and the run is stored under `.karaka/sessions`. Then a
  path-named row in the agent file is refused naming the file and row,
  and a missing agent file is `config file not found`.
- The CLI tests' harness also removes `KARAKA_HOME`.
- The workspace: 1792 passed and 1 ignored.

### A live check

The CLI test is the check. A real run of Play This Life's own files still
needs its `!!js` values and path-named rows decided.

## Service tokens, step A: the tokens and the shared vectors

The contract is `service-tokens.md`; there is no dsh code for it. Play
This Life's `service-auth.ts` and `tokens.ts` were the starting point,
and the spec says where Karaka's contract differs from them.

### Steps

- **A** (this step): the tokens, signing and verifying, the replay
  cache, grants, and the shared vector file.
- **B**: wire them into the `ServiceCredentials` seam and the
  `server-auth` rows, replacing `FixedServiceCredential` for the run
  policy's usage signer and the assessment worker's verifier.
- **C**: delegated access, with the admission grant and the tools calls
  carrying it.

### How the JWS code is shared

- **`karaka-jws`**, a new crate. `base64.rs` and `spki.rs` moved there
  from `karaka-browser-auth` with `git mv`, unchanged except that they
  are now public. `uuid.rs` moved there from `karaka-session`
  (`random_uuid`, `try_random_uuid`), which re-exports it, so its callers
  are unchanged and the tokens' `jti`s use the same single copy; a
  session dependency in server-auth would have been the wrong edge.
  `signing.rs` is new: a PKCS #8 P-256 signing key
  (`SigningKey`, from PEM or DER, its SPKI PEM, a fresh test key), and
  `random_bytes` and `pem`. Its only dependency is `ring`.
- **`karaka-browser-auth`** now depends on `karaka-jws` instead of
  `ring`. Its `jwt.rs` imports the same items it used before, and its
  public `Algorithm`, `encode_standard` and `encode_url` re-export them,
  so its callers don't change.
- **`karaka-server-auth`** depends on `karaka-jws` for the token module.
  The JWS checks themselves aren't shared: the browser's are jose's,
  for RS256 or ES256 tokens, while the service tokens' are the contract's
  (ES256 only, one `typ`, no key-location headers, a fixed set of
  refusal codes).

### What was built

- **`karaka-server-auth::token`**: `Party` (`karaka:<id>`, `app:<id>`);
  `Purpose`, the six purposes, which side signs each, and which take a
  grant; `Refusal`, the eleven codes and the one 401 body.
- **`Signer`**: `sign` makes a fresh token on every call (new `jti`,
  `iat`, `exp = iat + 60`), refusing a purpose its side doesn't sign or a
  grant where none goes. `issue_grant` makes an application's grant,
  living 1 to 900 s.
- **`Keys`**: `kid` to ES256 SPKI public key. An empty or repeated `kid`
  is refused.
- **`Verifier`**: one per signer and recipient pair. `verify` runs the
  checks in the spec's table order and remembers each `jti` it accepts
  until `exp` plus the skew, then prunes it. `verify_grant` is the
  application's check of a grant it issued; Karaka only carries grants.
- The skew's bounds are inclusive: `iat` 10 s ahead and `exp` 10 s past
  are accepted. The spec now says so.

### Departures, with reasons

- **A direction mismatch is refused as `SERVICE_TOKEN_AUDIENCE`.** This
  is a verifier asked for a purpose the other side doesn't sign. It is a
  configuration mistake, and the table has no closer code.
- **Nothing uses the tokens yet.** That is step B.

### Tests

- **`tests/service_tokens.rs`**:
  - The vector file verifies as it says. Each valid token for its
    purpose; the token with a grant, and its repeat refused as replayed.
    One case per refusal code, with a check that every code has one. The
    skew's edges on both sides. Grants: valid, at 910 s, past it, living
    over 900 s, the wrong `typ`, another key.
  - Each side signs each of its purposes twice. Both tokens verify, so a
    retry gets a fresh token. A token opens no other purpose. Neither
    side signs the other's purposes, nor a grant on `usage`.
  - A grant rides a tools call unopened and verifies at the app. A
    901 s grant can't be issued, and one past 910 s is refused.
  - A verifier without keys refuses with `SERVICE_TOKEN_KEY`.
- **The vectors** (`tests/vectors/service-tokens.json`) were generated
  once by the ignored `generate_the_vectors` test: three fresh test-only
  P-256 keys, each marked as such in the file. ES256 signatures are
  randomized, so the vectors are verified, never re-signed. The skew-edge
  and missing-token cases were added by editing their `now` and `expect`
  fields; the signed tokens are unchanged.
- `karaka-browser-auth`'s tests pass unchanged after the move. They
  sign with `ring` directly (RSA and Ed25519 too), so `ring` stays there
  as a dev-dependency.
- The workspace: 1797 passed and 2 ignored (the generator is the new
  one).

### A live check

None: nothing sends or receives these tokens until step B.

## Service tokens, step B: the run policy's usage and the assessment worker

The contract is `service-tokens.md`. This step replaces the fixed-bearer
stand-in with the tokens step A built.

### What was ported

- **The seam** (`karaka-server-auth`, `service.rs`). `ServiceCredentials`
  now takes the application and a `Purpose`. `sign` takes an optional
  grant and returns a fresh token. `verify` returns `Verified` or a
  `Refusal`, so the caller can log the code. Both are synchronous, since
  the keys are already read.
- **`ServiceTokens`** is Karaka's side. It holds Karaka's signer and one
  verifier per application, each with its own replay cache.
  `FixedServiceCredential` is removed.
- **The `server-auth` row** (`ServerAuthConfig::from_json`) gains
  `karakaId`, and `signingKeyId` with `signingKeyCredential`, which must
  come together; the signing key is only ever given by reference. Each
  application gains an optional `publicKeys` list of `{ kid, publicKey }`
  (inline SPKI PEM, imported when the row is read) or
  `{ kid, publicKeyCredential }`. Any key needs `karakaId`.
  `BearerConfig::from_json` reads the same row and keeps Karaka's bearer
  part, so Karaka's own config is unchanged.
- **`ServiceCredentialsPlugin::tokens`** reads the referenced keys
  through `Credentials` at setup, restoring `\n` as Play This Life does
  (`service-auth.ts`, `pem.replaceAll("\\n", "\n")`). A missing or bad key
  fails the start, and no message quotes a key.
- **The run policy's outbox** signs `usage` to `app:<applicationId>` on
  every attempt, inside the flush loop. A retry after a 500 is a new
  token.
- **`/v1/assessment-work`** verifies `assessment-work` from its row's
  `applicationId`. Every refusal is 401 with
  `{"error":"invalid_service_token"}`, `application/json`, and
  `no-store`. The log gets `Assessment worker's service token refused:
  <code>`. A missing or unparsable `Authorization` is
  `SERVICE_TOKEN_MISSING`.
- **The binary** (`plugins.rs`, `chat.rs`, `main.rs`'s help). An
  `application-run-policy` row needs server-auth's signing key, and is
  refused without one. `usageCredential` and `serviceCredential` are
  refused with a message that names the new keys and the spec.

### Departures, with reasons

- **Keys are read once, at start.** Bearers are read at every use.
  Rotating a key means listing a new `kid`, which is a config change and
  a restart anyway (the spec's "Keys"). This also keeps the seam
  synchronous.
- **A token is spent even when the route then answers 503.** It passed
  every check, so its `jti` is remembered. A worker signs a fresh one for
  its next attempt, as the contract requires.
- **The old keys aren't supported.** You asked for none, so they are
  refused with a pointer to the new ones.

### Tests

- **`karaka-server-auth`** (unit tests in `service.rs`), on fresh keys:
  - a key by reference with escaped newlines, and one inline;
  - usage signed and verified by the application's side, two signs
    giving two tokens;
  - assessment work verified once, then `REPLAYED`, the wrong purpose
    `AUDIENCE`, an unknown application `KEY`, an empty token `MISSING`;
  - missing or bad keys refused without quoting them;
  - no signing key, no signing;
  - keys without `karakaId` refused.
- **`karaka-application-run-policy`**: the delivery test checks every
  posted token, the refused attempt included, with the application's
  verifier and its replay cache, so a resent token would fail.
- **`karaka-assessment-events`**: the worker route with fresh tokens,
  and a case per refusal: none, malformed, no `Bearer`, two spaces,
  another purpose, a forged signature. Each case checks the one body,
  `content-type`, `cache-control` and the logged code. Then 503 with a
  good token, the same token `REPLAYED`, and a fresh one opening the
  stream.
- **The binary**:
  - 10 row refusals (`plugins.rs`): the signing key missing, alone or
    without `karakaId`; the old keys; a bad inline key; both or neither
    key source; a repeated `kid`; an unknown key.
  - `tests/cli.rs`, all keys made fresh per run: the run-policy CLI test
    signs with a key read from a one-line variable and checks each
    posted token with the application's side, for `chat` and `ask`, and
    refuses `usageCredential`.
  - The `serve` test has an inline public key, and checks the 401 body,
    another purpose refused, 503 for a good token, and the logged
    `MISSING` and `AUDIENCE` codes.
- The workspace: 1798 passed and 2 ignored.

### A live check

`scratchpad/service-tokens-live/run.sh`, rehearsed with `FAKE_MODEL=1`.
It makes fresh test keys in a new work dir and runs one `karaka serve`
with server-auth, application-http, the run policy and assessment
events. A small Python endpoint, `svc_tokens.py`, checks the usage tokens
with the contract's checks. Curl got 503 for a good worker token. It got
401 and the one body for the same token again, a forged one, an expired
one, `typ: JWT`, `delegated-access` and none. These logged `REPLAYED`,
`SIGNATURE`, `TIME`, `HEADER`, `AUDIENCE` and `MISSING`. One owned chat
turn posted usage twice, the first refused with 500, with two different
`jti`s, and both tokens verified.

## Service tokens, step C1: delegated access, admission

The source is Play This Life's `karaka/plugins/delegated-access/index.mjs`,
read-only, on the contract in `service-tokens.md`.

### What Play This Life's plugin does, and where each part goes

| Play This Life | On the contract, in Karaka | Step |
| --- | --- | --- |
| `admit`: POST `admissionUrl`, the `admission` token in `X-Karaka-Service-Authorization`, the browser's credential in `Authorization`; `{ owner, toolCredential, expiresAt }` back | The `admission` token in `Authorization`, the credential in `X-Karaka-User-Credential`; the same answer | C1 |
| `saveGrant`, `grants` | `Grants`, a port | C1 |
| `/karaka/browser/applicationCreate`, `applicationPrompt` (`handleAdmission`) | Exact routes beside application-http's browser prefix, through its `ApplicationChats`, now a port | C1 |
| `/v1/delegated-access`, the `app`/`service-api` token | Behind a `delegated-access` token | C1 |
| `forExecution` and `authorizeTools`/`authorizeCallback("tools")`: the turn's grant in the tools token's `delegation` | A `tools` token with `grant`; it replaces server-auth's fixed `toolCredential` | C2 |
| `/karaka/browser/chat` (`handleChat`, `ChatStreams`, `steer`, `endsAtReply`) | A new route; application-http's browser follow is a different protocol, so this one isn't reused | C3, C4 |
| `/v1/health`, and `authenticate` for application-http's `/v1` | No purpose in the spec: open end | Later |
| `authorizeCallback("approvals")` | Nothing calls it in the current tree | None |

### What was ported

- **`karaka-delegated-access`**, a new crate:
  - `DelegatedAccessConfig`: `apply`'s checks and messages for the URL
    and the origins, through `reqwest::Url` (WHATWG).
  - `Admission::admit`: `admit` and `authorizeCallback("admission")`.
    The checks:
    - another application's caller is refused, `Tool application
      mismatch.`;
    - a fresh `admission` token is sent for each call, with a 15 s
      timeout;
    - no redirect is followed, and one is a server failure, as
      `redirect: "error"` makes it;
    - the answer is read as JSON before its status;
    - a refusal carries its `error` (else `Chat access denied.`), its
      status and its `code`;
    - then the owner and expiry checks.
  - `Grants`: `saveGrant` and `grantKey`, with `Invalid tool grant.` and
    the safe-integer check on `expiresAt`, plus a `get` for C2.
  - `Failure`: `failure`, `browserError` and `respondFailure`. An
    operation's error has a code but no status, so the browser sees 503
    with that code and the generic message, as Karaka's TS errors do in
    Play This Life.
  - `Routes`: `readBrowserRequest` (origin, CORS, preflight with
    `max-age` 7200, POST, JSON, the bearer through browser-auth, the
    256,000-byte limit, the JSON body), `handleAdmission`, and the
    probe. The probe's refusals give the contract's one 401 body, and the
    code is logged.
- **application-http** provides `ApplicationChats`, as Karaka's
  `karakaApplication` service.
- **The binary**: a `delegated-access` row
  (`@play-this-life/delegated-access`), mounted under `serve`. It needs
  browser-auth, application-http and server-auth's signing key. The help
  text and the row list say so.

### Departures, with reasons

- **The row names `applicationId`.** Play This Life reads
  `KARAKA_APPLICATION_ID`, which the binary already uses for `ask`'s one
  session.
- **A body Karaka can't read after admission is `Invalid chat
  request.` (400).** Play This Life passes it on unchecked, since the app
  validated it; Rust's `create` and `prompt` need typed values. This is
  the app's own message for such a body.
- **The 5xx log line** is Play This Life's text followed by the internal
  message, since there is no stack to print.
- **Not yet**: C2, C3, C4 and `/v1/health` (open-ends).

### Flags: what dsh doesn't answer and Play This Life doesn't settle

- **No purpose for `/v1/health` or application-http's `/v1`.** This is in
  open-ends and needs a decision.
- **The admission answer's shape.** The spec said only that the grant is
  in the response. I kept Play This Life's `{ owner, toolCredential,
  expiresAt }` and wrote it into the spec's flows table.
- **The `X-Karaka-User-Credential` value** is `Bearer <credential>`, the
  `Authorization` value moved unchanged. The spec now says so.

### Tests

- **`karaka-delegated-access`**:
  - config: the URL and origin rules;
  - failures: each status's code and message, server failures logged;
  - grants: kept per owner, chat and request until expiry, and 7 invalid
    grants;
  - admission against a stand-in application (`tests/admission.rs`):
    each request's `admission` token verified by the application's side,
    replay cache included, with the user-credential header and the body
    `{ method, body }`; a refusal with its code, a refusal without an
    `error`, an owner mismatch, an expired credential, an answer that
    isn't JSON, another application's caller, and no signing key.
- **The binary**:
  - 6 row refusals.
  - `serve_admits_browser_requests_through_the_application`: create and
    prompt admitted, then the prompt's turn runs; a refusal with its
    code and message; a forbidden origin; a preflight; the probe opened
    by a `delegated-access` token and refused, with its code logged, for
    an `assessment-work` one. Each admission carried a verified token
    and the browser's credential.
- The workspace: 1806 passed and 2 ignored.

### A live check

`scratchpad/service-tokens-live/delegated.sh` (with `svc_tokens.py`,
which now also stands in for the admission endpoint). I rehearsed it
with `FAKE_MODEL=1`:

- create and prompt got 200, and the prompt's turn answered;
- the app's 403 reached the browser with its code;
- another origin got 403 `gateway/forbidden`;
- the preflight got 204, with `max-age` 7200;
- the probe opened with a `delegated-access` token, and gave 401 with
  `AUDIENCE` and `MISSING` logged for an `assessment-work` token and for
  none;
- the stand-in app verified all three `admission` tokens.

## Service tokens, step C1b: `health`, `chats`, and the answer's `grant`

These are your decisions on C1's flags, written into the spec's purpose
and flows tables and its Decided section (5 and 6).

### What was ported

- **Two purposes** (`token::Purpose`): `health` and `chats`, both app →
  Karaka, neither taking a grant.
- **`/v1/health`** (`karaka-delegated-access`), as Play This Life serves
  it:
  - `GET` only, else 405;
  - a `health` token from the row's application, else the one 401 body,
    with the code logged as `Health check's service token refused: …`;
  - `{"ready":true}` when session storage answers a `stat` of
    `karaka-health-check`, else 503 `{"ready":false}`;
  - `no-store` throughout.
- **The chat API** (`BearerServerAuth`):
  - An application with `publicKeys` has no `chatCredential`. Having
    both is refused at start; having neither refuses the missing
    `chatCredential`.
  - When the bearer's `iss` names such an application, that
    application's verifier checks it as `chats`. The `iss` is read
    unverified, only to pick the verifier (`token::unverified_application`).
    A refusal is logged as `Chat API's service token refused: …`, and
    the request is refused.
  - Applications without keys keep the fixed-secret comparison,
    unchanged.
  - `ServerAuthPlugin::bearer_and_tokens` requires `ServiceCredentials`.
    The binary mounts it whenever an application has keys.
- **The admission answer's grant** is read from `grant`, Play This
  Life's `toolCredential` renamed. `owner` and `expiresAt` stay.

### Departures, with reasons

- **Karaka's schema requires `chatCredential`.** Here it is optional for
  an application with keys, by your decision.
- **A token naming no keyed application falls through to the
  fixed-secret comparison.** It matches no secret and is refused, but
  nothing is logged.

### Tests

- **Vectors**: a valid `health` and `chats` vector were appended, signed
  by Python's `cryptography` with the file's test app key, a second,
  independent signer (`scratchpad/add_vectors.py`). No earlier vector was
  re-signed. The vector test now also checks that every purpose has a
  valid vector.
- **server-auth**: the row's both-or-neither refusals. A keyed
  application is authenticated by its `chats` token, once (then
  `REPLAYED`), and not by a `health` token (`AUDIENCE`); both codes are
  logged. A keyless application beside it keeps its secret.
- **The binary**: the delegated-access CLI test now checks `/v1/health`
  (200 `{"ready":true}` with `no-store` for a `health` token, 401 with
  `AUDIENCE` logged for another purpose) and `/v1/agents` (200 with a
  `chats` token, 401 with the old fixed secret). The assessment and
  delegated CLI fixtures dropped `chatCredential`.

## Service tokens, step C2: the grant on tool calls

The source is Play This Life's `DelegatedServerAuth.forExecution` and
`authorizeTools`/`authorizeCallback("tools")`. The contract is the
spec's "The user grant".

### What was ported

- **The authority** (`karaka-server-auth`, `authority.rs`):
  `ToolAuthority { application_id, grant }` in a tokio task-local, with
  `with_tool_authority` and `tool_authority`. It plays the part of PTL's
  `AsyncLocalStorage`.
  - The MCP request is sent from the tool call's own future, through
    mcp-client's `post` and `resolve_headers`, so its header source runs
    inside the call's scope.
  - Concurrent calls each see their own authority (a unit test with
    `join!`), and the connection's own requests see none.
- **`tools` tokens** (`BearerServerAuth::authorize_tools`): an
  application with no `toolCredential` gets a fresh `tools` token on
  each request. It carries the current authority's grant; an authority
  of another application is `Tool application mismatch.`. With no
  authority, as for the connection's requests or a worker's call, it
  carries no grant.
  - `toolCredential` follows the same rule as `chatCredential`: an
    application with `publicKeys` has none, and giving one is refused at
    start.
- **The listener** (`karaka-delegated-access`, `tools.rs`, `ToolAccess`),
  on `tools/pre-execute` and `tools/execute`, both global and prepended
  (`on_pre_execute_first` and `on_execute_first`, new in `karaka-tools`
  for dsh's `prepend: true`). For tools named `mcp__<server>__*` of the
  row's application's MCP endpoints:
  - no session or no owner is `Application tool requires an owned
    conversation.`;
  - a worker owner (`assessment:` or `memory:` user) passes with no
    grant;
  - otherwise the turn's request is the last user message since the last
    `turn/start`, read as its `rpcId`, and its grant comes from `Grants`;
  - none, or an expired one, is `This chat request no longer has tool
    access. Send a new message.`;
  - otherwise the rest of the chain runs under that grant.
- **The binary** gives delegated access the `serverName` of each
  mcp-application row for its `applicationId`, which stands in for PTL's
  hard-coded `mcp__play_this_life__`.

### Departures, with reasons

- **The tool prefix comes from the rows**, not a literal, so another
  server name works.
- **An application with keys has no `toolCredential`.** This is your
  C1b rule, one way in per route, applied to the tool endpoint, and you
  confirmed it.

### Tests

- **`karaka-tools`**: a prepended `tools/execute` listener wraps those
  added before it, and a prepended `tools/pre-execute` listener decides
  first.
- **`karaka-server-auth`**:
  - concurrent authorities stay separate;
  - a keyed application's `tools` token carries no grant outside a call
    and the grant inside one, and another application's authority is a
    mismatch;
  - keys plus `toolCredential` are refused.
- **The binary** (`an_application_tool_call_carries_its_requests_grant`,
  `serve` with fresh keys and a stand-in MCP endpoint):
  - a browser chat's admitted prompt calls the tool with a `tools` token
    that the application side verifies, carrying `grant-1`, with
    `_meta.karaka` naming `chat-1`;
  - a worker's chat (`assessment:job-1`) calls it with a valid token and
    no grant;
  - a user's chat prompted through the chat API, never admitted, never
    reaches the endpoint, and the model reads the expired-grant message.
- The workspace: 1812 passed and 2 ignored.

### A live check

`scratchpad/service-tokens-live/tools.sh`, with `app_mcp.py` as the
stand-in MCP endpoint and `fake_tools_model.py` for the rehearsal.
`app_mcp.py` checks every request's `tools` token, and on a call checks
the grant (the app's signature, `karaka-grant+jwt`, its lifetime, and
that its delegation's tenant, user and chat equal `_meta.karaka`). It
allows no grant only for a worker. I rehearsed it with `FAKE_MODEL=1`:

- the browser chat's call carried a grant, and it checked `ok`;
- the worker's call carried none, `ok (worker, no grant)`;
- the never-admitted chat's call was never sent: its tool result is the
  expired-grant message.

## Service tokens, step C3: the browser chat, `prompt` and `attach`

The source is Play This Life's `handleChat`, `ChatStreams`, `steer`,
`endsAtReply`, `liveLog` and `openTurn`.

### What was ported

- **`POST /karaka/browser/chat`** (`karaka-delegated-access`,
  `chat.rs`):
  - `readBrowserRequest`, as for the admitted methods;
  - the request read as Play This Life's `chatRequest` schema, else
    `Invalid chat request.` (400);
  - a `chatId` other than the credential's is `Chat access is
    forbidden.` (403);
  - the chat is marked opened, for C4's pauses.
- **The stream**, `application/x-ndjson` with `no-store`, written as the
  frames arrive:
  - it opens before the operation runs, through application-http's
    `Hub`, now a port, so the events the operation appends are heard;
  - `ack`, then the log after `after`, then what arrived meanwhile, each
    event once by its `seq`;
  - text deltas are sent only once caught up, and only at or past the
    cursor; those queued before are dropped, as Play This Life drops
    them while not live;
  - a newline every 15 s;
  - `end` at the closing turn: `turn`, or for `attach` with no open turn
    `idle`;
  - a failure after the stream opened is an `error` frame with the
    browser error.
- **`prompt`**:
  - first admitted, with its grant kept;
  - steered into a running turn when the chat's live session is a
    top-level `main-agent` one with an open turn: under the chat lock,
    after `authorizeSession`, the text parts as a user message with the
    request's `rpcId`, a repeated request id a duplicate, then
    `markReady`;
  - otherwise the chat is created when neither the store nor storage
    has it, then prompted through `ApplicationChats`;
  - its stream ends at the `turn/end` after its own echo
    (`endsAtReply`).
- **`attach`**: a live session that isn't a top-level `main-agent` one
  is 403; a live one is authorized; an unloaded chat is read through the
  authorized `events` path.
- **The row** gains `chatAgentId` (default `main-agent`).

### Departures, with reasons

- **The steer checks the log's open turn only.** Karaka's agents report
  no `running` status (open-ends).
- **`chatAgentId` is a row key.** Play This Life's `main-agent` is the
  default.
- **`answer` and `cancel` answer 503 until C4.**

### Tests

- `parse_chat_request` follows the schema: each operation's keys, the
  bounds, `after` of at least -1 and an integer, and the refusals.
- **The binary**
  (`the_browser_chat_streams_a_prompt_steers_and_attaches`, with a model
  held until released):
  - the first prompt creates the chat;
  - a second, sent while the turn waits on the model, steers into it:
    both streams show one turn with both messages, both end `turn`, and
    the model's second call has the steered text;
  - the first stream got the live text delta;
  - `attach` after the last event gives `ack` then `end idle`; from -1
    it gives every event once, in order;
  - the repeated request is `duplicate: true`;
  - another chat is 403 with the browser error, and a malformed
    operation is 400.
- The workspace: 1814 passed and 2 ignored.

### A live check

`scratchpad/service-tokens-live/chat.sh` drives the stream with `curl
--no-buffer`. I rehearsed it with `FAKE_MODEL=1`. There the stub answers
at once, so r2 is queued, not steered: its stream skips r1's turn and
ends at its own reply's. The steering itself needs the real model.

## Service tokens, step C4: the browser chat, `answer` and `cancel`

The source is Play This Life's `handleChat` (its `answer` and `cancel`
branches, and `attach`'s `waiting`), `ChatStreams.pause` and `pending`,
and the prepended `approval/request` and `user-questions/request`
listeners.

### What was ported

- **Held interactions** (`karaka-delegated-access`,
  `interactions.rs`). An approval or question is held for the browser
  when it belongs to a chat a `/chat` request opened, that is a
  top-level session of the chat preset, and that has an owner. Others
  are handed on.
  - A held one is kept with a fresh `eventId`.
  - It is sent to the chat's open streams, which write
    `{"type":"interaction",eventId,event,request}` and end with `pause`.
    The request is `{agent:{id},toolName,reason?,callId?}` for an
    approval and `{agent:{id},questions}` for a question, as Play This
    Life builds them.
  - It waits for an answer or its request's signal; cancelled, it fails
    `Interaction cancelled`.
  - It is withdrawn however its wait ends.
- **Both answerers** are registered with `answerer_first`, as Play This
  Life prepends them.
- **`answer`**:
  - one not waiting, another chat's or another owner's is `This request
    is no longer waiting for an answer.` (409), checked before the
    stream opens;
  - an outcome its kind doesn't take is `Invalid answer.` (400): an
    approval takes `allowed-once` or `rejected`, and a question takes
    exactly `{answers:[{id,selected,custom?}]}`;
  - then the stream opens, the outcome settles the interaction, and the
    stream runs to the turn's end.
- **`cancel`**: the stream opens; application-http's `cancel`, which
  interrupts and keeps the queue, runs through the browser's authorized
  address. Then the agent's `cancel(User)` drops the unread messages
  too. An idle chat ends `idle`.
- **`attach`** pauses at once on an interaction its chat already waits
  on, after the catch-up.
- **The binary** lists the run policy last. Its `answerer_first` is then
  registered after delegated access's, so its clock pause stays
  outermost, as Play This Life's row order has it.

### Departures, with reasons

- **No approval reaches the browser chat under `serve` today.** Nothing
  in the binary asks for one there (open-ends). Questions do.

### Tests

- **`karaka-delegated-access`**:
  - the question outcome's checks;
  - an approval held, sent to a listening stream, shown again by
    `waiting`, refused for another owner (409) and for an outcome it
    doesn't take (400), then settled.
- **The binary** (`the_browser_chat_answers_questions_and_cancels`):
  - the model's `ask_user_question` pauses the prompt's stream on the
    interaction;
  - `attach` shows the same frame again;
  - a stale answer is 409 and an approval's outcome is 400;
  - the answer settles it, the stream runs to the turn's end, and the
    model reads the choice;
  - a second prompt's turn, held on the model, is cancelled: `turn/end`
    is `aborted` by the `user`, and both streams end `turn`;
  - `cancel` on the idle chat gives `ack`, then `idle`.
- The workspace: 1817 passed and 2 ignored.

### A live check

`scratchpad/service-tokens-live/answer.sh`. I rehearsed it with
`FAKE_MODEL=1`, using `fake_ask_model.py`: it asks when told to, and
streams slowly so the cancel lands mid-turn.

- the question paused the stream;
- `attach` showed it again;
- a stale answer got 409 and an invalid one 400;
- the answer finished the turn;
- the cancel ended turn 2 `aborted` by the `user`, and both streams
  ended;
- `cancel` on the idle chat ended `idle`.

## The approval row

### What dsh does

- **`@deepseek-ai/dsh-user-approval`'s config** is `policy: 'ask' |
  'never'`, default `ask` (`interaction/user-approval/src/index.ts:
  151-153`).
  - **dsh's base bundle** writes the row as `id: approval`, its policy
    `never` when `DSH_PERMISSION_MODE` is `danger-full-access`, else
    `ask` (`bundle/base/cordis.patch.yml:259-262`).
  - **Karaka's TypeScript profile** adds nothing.
  - **Play This Life** inserts `id: approval`, `name:
    '@deepseek-ai/dsh-user-approval'`, with no config.
- **There is no approval flag in dsh**: the row is the one place the
  policy is set, and `permission-presets` switches it per session.
- **What makes a call ask** is separate from the row: a
  `tools/pre-execute` listener answering `ask`, or the sandbox's
  escalation. The row's policy then decides whether the answerers are
  asked (`ask`) or the call is rejected (`never`).

### What was ported

- **The row** in `KARAKA_PLUGINS` (`approval`, `user-approval` or
  `@deepseek-ai/dsh-user-approval`) and in `--patch`, where it is no
  longer intrinsic, for every command:
  - `policy` is `ask` or `never`, with dsh's message for any other
    value;
  - an unknown key, a second row, or `disabled: true` is refused. Every
    agent's approvals, and the answerers browsers use, go through the
    service.
- **`--approval-policy`** stands in for the row, as before, and is
  refused when a row is present: `<row>: sets the approval policy, so
  --approval-policy can't; drop one`. This follows the rule the provider
  rows set, that a row and the binary's own setting don't both decide.
- **`--ask-before`** stays for `ask` and `chat`. It is a source of asks,
  not a policy, so it combines with the row: its tools ask, and the
  row's policy decides how they are answered.
- **Not ported: an approval source under `serve`** (open-ends). dsh's
  are the sandbox's escalation and experimental hooks, and Play This
  Life mounts none.

### Tests

- `plugins.rs`: the row's policy (`ask` by default, `never`), its four
  refusals.
- `patch.rs`: Play This Life's row with no config, one with `policy:
  never`, and one disabled, refused.
- `tests/cli.rs`:
  - `ask --ask-before working_directory` with a `policy: never` row
    rejects without asking;
  - `--approval-policy` beside the row is refused, naming the row.
- The workspace: 1820 passed and 2 ignored.

### A live check

There is none: nothing under `serve` asks for an approval. You decided
to leave approvals untested live until a deployment needs a source
(open-ends).

## Service tokens: the TypeScript side, in `@karaka-ai/sdk`

The work is commit `6206d5b` in `karaka-sdk`, on the `service-tokens` branch from alpha.7
(`2e48e37`). It isn't pushed, and the version isn't bumped.

### What was built there

- **`src/service-tokens.ts`**, exported from the index:
  - `signServiceToken`, `createServiceTokenVerifier` (a
    `ServiceTokenVerifier` whose `verify` holds the per-instance replay
    cache), `issueGrant` and `verifyGrant`;
  - the types: `ServiceParty`, `ServicePurpose`, `ServiceDelegation`;
  - `ServiceTokenError`, carrying the refusal code;
  - the constants of the contract.
  - It uses `node:crypto` only: ES256 with `ieee-p1363`, and
    `randomUUID` for the `jti`.
  - The clock can be passed as `now`, in seconds.
  - Keys are PEM (with `\n` escapes) or `KeyObject`s.
- **Its tests**:
  - the shared vectors, copied byte for byte (karaka-unchained
    `f1b9ee9`), each verified with its expected outcome;
  - round trips of every purpose;
  - a grant carried through a `tools` token;
  - the parsing edges;
  - escaped PEMs;
  - the packed-consumer check, which signs and verifies too.
- **`scripts/sign-ts-vectors.mjs`** wrote
  `crates/karaka-server-auth/tests/vectors/ts-signed.json`:
  - one token per purpose, a `tools` token with a grant, and the grant;
  - 12 hand-written edges, each with the code both sides must give.
  `the_typescript_sides_tokens_verify_here` verifies them all.

### Where TypeScript and Rust could part, and how they don't

- **Numbers**: `iat` and `exp` must be written as plain integers within
  u64, as serde_json's `as_u64` reads them. The SDK reads each number's
  source text through `JSON.parse`'s reviver context, so `1.0`, `1e3`
  and `-0` are refused as Rust refuses them. Values past 2^53 are
  compared exactly as BigInt.
- **JSON**: as serde_json reads it.
  - strict UTF-8 with no byte-order mark;
  - a lone surrogate is malformed;
  - 127 nested levels pass and 128 fail;
  - a repeated key keeps its last value.
  I checked these against serde_json before matching them.
- **base64url**: unpadded only, the URL alphabet only, no lone sixth of
  a byte, as `karaka-jws`'s `decode_url` reads it. Node's own decoder is
  more lenient.
- **A `grant: null` claim** is a grant claim, refused; only an absent
  claim is no grant, as Rust's `claims.get("grant")` sees it.
- **The order of checks** is Rust's: direction, size, shape, header,
  key, signature, issuer, audience, time and `jti`, grant, replay.

## Reading every stored chat: the cutover rehearsal

`crates/karaka/tests/read_every_session.rs` is an ignored test. It reads
every session in a Postgres session store the way `serve` reads one when
a chat is opened or its history is asked for, and reports what doesn't
read and what reads differently from the row Node's plugin wrote. It is
rerunnable at the real cutover:

```text
KARAKA_DATABASE_URL=… KARAKA_DATABASE_SSL_CA_FILE=… \
  cargo test -p karaka --test read_every_session -- --ignored --nocapture
```

- **Where it lives.** It is in `karaka` because that is the one crate
  that depends on everything the open path touches: the Postgres store,
  the transport's `project` and `application_state`, and the
  projections serve registers. It is a test, not an example, so it fails
  when a session doesn't read, and `cargo test` keeps its helpers
  checked.
- **It follows the open path, reading only.**
  - `stat`;
  - `open` with read access, then `read(0, None)`, which is what
    `observe_session` does, and what resume does with write access;
  - resume's suffix (closers, then `session/end-seed`), counted and
    never appended;
  - the restore into a fresh in-memory store with the projections serve
    registers, then `history()`, `application_state` and every view;
  - `project` for the history route.

  A second connection, with `default_transaction_read_only`, reads each
  row's text. It names the event behind a failure, finds lone surrogates
  by field path, and compares each entry Rust read, written back, with
  the stored row, key order aside.
- **Privacy.** It prints ids, counts, types, seqs, field paths and error
  kinds only. Quoted strings in errors are masked, names that don't look
  like names are masked, and panics are caught without their messages.
  It holds no data or ids from any database.
- **Its store connection takes the advisory lock**, as any runtime does.
  A `serve` started on the same store while it runs waits for it to
  finish (about 70 s for the copy below).

### The run against the restored copy of production (2026-12-01)

The copy held every chat production had stored, all written by Play
This Life's TypeScript plugin (`@karaka-ai` alpha.7).

- **Every session read.**
  - Every session listed, stat'd, opened, read and restored, with its
    history and projections built.
  - Every event parsed into a typed event or passthrough.
  - No failures and no panics. No inbox projection stopped on an
    invalid splice.
  - Every entry, written back, equals its stored row: no field
    dropped, added or changed, and no number written differently.
- **Read differently, though nothing failed:**
  - **No unknown types.** Kept as passthrough: `approval/asked` and
    `approval/decided`, `llm/retry` and `llm/retry-started`,
    `model/selection`,
    `session/end-seed`, `todo/write` and `working-directory/change`.
    `assistant/attempt` is typed and reads exactly.
  - **No lone surrogates** in this copy. The open item stands for rows
    written later.
  - **`eventCount` is in no stored header.** It was a field of Node's
    listing, not of the row, and nothing in serve reads it.
  - **`delegationDepth: 0`** is in older headers. Rust reads it as the
    default 0, and never rewrites a stored header.
  - **No seeded sessions**, no `inherited_event_count` above 0, and no
    `parentSession`.
  - **`session/end-seed`.** A few logs already end with one. The first
    open of every other session appends one, as dsh's resume does.
  - **A few sessions have a turn left open.** Their first open appends
    closers before the marker, as dsh's resume does.
- **Continuing chats.** With the app's whole stack on the copy (Next.js,
  `karaka serve` on the restored store, the assessment worker), two
  multi-turn main-agent chats of two users each took a new message
  through `/v1` with a `chats` token: the history came back whole, and
  the turn completed with a reply. The worker meanwhile ran queued
  assessment work, its usage accepted by the app.
- **How a chat maps to a session.**
  - The chat id is the session id, verbatim (`SessionId::new(chat_id)`).
  - The store holds no tenant or user. Ownership lives in
    `KarakaIdentity`'s memory. A stored root chat with no record is
    restored to the first owner the authenticated application names
    (`prepare`, then `restore`), after the browser credential's signed
    chat and owner are checked.
  - In Play This Life, that owner is `{ tenantId: KARAKA_TENANT_ID (by
    default KARAKA_APPLICATION_ID, "play-this-life"), userId: the
    assistantThreads row's playerKey }`, for the thread whose
    `karakaChatId` is the chat.
  - Not every main-agent session has such a row.

## The production cutover: Play This Life on the Rust binary

On 2026-12-01 Play This Life's production moved from Node's runtime to
`karaka serve`. The app's branch `karaka-service-tokens` was released
with its `main` merged in.

- **Neither deploy order works.** The service tokens changed format: the
  old `play-this-life:app` issuer with purpose `service-api`, against the
  contract's parties and purposes (`chats`, `tools`, `admission`…).
  Node's runtime speaks only the old one and the Rust binary only the
  new. So new web with old runtime, or the reverse, refuses every chat
  call. And the app's tool row has `failOnStartupError: true`, so a Rust
  runtime that boots against the old web refuses to start: the web must
  go first.
- **So the two switch together, with a short planned outage.** The
  app's `npm run release -- --together` runs the usual checks, backup,
  migration rehearsal and migration, then:
  1. builds the runtime image and pushes it to the host
     (`.lightsail/deploy.sh --build-only`);
  2. deploys and smokes the web candidate;
  3. promotes it, then runs `deploy.sh --swap-built` straight away.

  If the swap fails, it promotes the previous web straight back, so the
  old pair serves again. Chat was down 28.7 s, from the promote starting
  to the swap finishing; requests to the public endpoint during the swap
  all succeeded, and chats waited 0.6 s between Caddy's switch and the
  takeover.
- **The handover worked as Node's did.** The new container listened,
  logged that another runtime owned the store, and took it over the
  moment Node's exited: the advisory lock's key is the same unquoted
  `schema.prefix_sessions` text on both sides (`hashtextextended`).
- **The rows were read first, on a fresh copy.** `read_every_session`
  takes the store's lock, so it can't run on the live store beside a
  serving runtime. It ran on a read-only dump of the two session tables
  taken minutes before, restored into a local Postgres with TLS and a
  `karaka_runtime` login from `provision-postgres`: every session read,
  with no lone surrogate and no difference.
- **Settings.** `KARAKA_ID` is new on both sides, the same value in the
  web's and the host's settings. `KARAKA_BIN` needs nothing: the image
  sets it. The launcher passes the host's `PORT` on as `KARAKA_PORT`.
- **After it.** The release's live check passed: a signed-in read and
  save, and a main-agent chat that answered with a tool call. The new
  runtime's log has no error lines.

## Web search

The seam and DeepSeek's search provider, from dsh v0.2.1-rc.2's
`packages/web/`. dsh's base bundle mounts `web` with `searchProvider:
deepseek-official`, `web-search-deepseek` with `apiKeyEnv:
DEEPSEEK_API_KEY`, and `tool-web` with `searchTimeoutMs: 60000`
(`bundle/base/cordis.patch.yml:454-490`). This step ports the first
two; step C, below, ports the tool and the binary's rows.

### What was ported

- **`karaka-web`, the seam** (`web/src/types.ts`, `web/src/index.ts`):
  - the search and fetch request and result types, and the closed
    `WebFetchBody` (`Html`, `Text`). Fetch's types come too, because
    dsh keeps both in one seam;
  - `WebSearchProvider` and `WebFetchProvider`: `id`, `available` and
    an async `search` or `fetch` taking an optional `karaka_fs::AbortSignal`,
    the signal the skill and question services use;
  - `WebRuntime`: one registry per capability, refusing a taken id
    (`WEB_DUPLICATE_PROVIDER`), with a `ProviderRegistration` whose
    `remove` is dsh's disposer;
  - selection when the call runs, in dsh's words: the configured id
    (`CONFIGURED_MISSING`, `CONFIGURED_UNAVAILABLE`), else exactly one
    usable provider (`UNAVAILABLE`, `AMBIGUOUS`, its ids in
    registration order);
  - the configured id is the config's, else `DSH_WEB_SEARCH_PROVIDER` or
    `DSH_WEB_FETCH_PROVIDER`, read once when the runtime is made, as
    dsh reads them in its constructor;
  - the cut to `maxResults`, which sets `truncated`;
  - `WebError`: an open string code, dsh's message, an optional cause,
    with constants for the fifteen codes dsh's web packages use;
  - `resolve_config` for the `web` row (`searchProvider`,
    `fetchProvider`), and `WebPlugin`, which provides `WebRuntime`.
- **`karaka-web-search-deepseek`** (`web-search-deepseek/src/provider.ts`,
  `types.ts`, `index.ts`):
  - one Messages call to `{baseURL}/messages` with the server tool
    `web_search_20250305`, `max_uses` from the config, and `thinking:
    disabled`; the prompt is dsh's ("Perform a web search for the
    query: …");
  - the headers: `x-api-key` and `Authorization: Bearer` (both, as
    dsh sends both), `anthropic-version`, JSON `content-type` and
    `accept`. dsh's `user-agent`, `deepseek-harness/0.0.1`, is left
    out: it names dsh, not Karaka, as `karaka-anthropic` also decided;
  - the mapping: sources from `web_search_tool_result` blocks, once per
    URL, the first winning; snippets from the text blocks' citations;
    `page_age` as `published_at`; empty fields left out; no result block
    is `WEB_PROVIDER_ERROR`, never a prose fallback;
  - dsh's errors and their text: credential resolution failures, the
    missing key (`WEB_PROVIDER_CREDENTIAL_MISSING`), `DeepSeek API
    error (HTTP n): detail` with `error`, `error.message` or `message`
    as the detail, unprocessable bodies, and the endpoint guidance
    appended to every failure after dispatch;
  - cancellation at dsh's points: before the key, while it resolves,
    before recording, during the request and while reading either body.
    Each ends with `WEB_ABORTED`;
  - one settings snapshot per search, through the same options closure
    dsh's constructor takes;
  - redirects: reqwest is built with `Policy::none()`, as
    `karaka-anthropic`'s DeepSeek client is, and a 301, 302, 303, 307 or
    308 fails the search as a request failure, with the endpoint
    guidance. Other 3xx statuses are API errors, as `fetch` treats them;
  - dsh's defaults: `https://api.deepseek.com/anthropic/v1`,
    overridden by `DEEPSEEK_SEARCH_BASE_URL`, then by `baseURL`;
    `deepseek-v4-flash`; `2023-06-01`; 4096 tokens; 5 uses;
  - the key resolved at each search: a literal `apiKey`, else the
    `apiKeyEnv` reference through the `Credentials` port when the plugin
    is mounted `with_credentials()`, else the environment, where an
    empty value is none. This mirrors dsh's `resolveApiKey`;
  - `resolve_config` for the row (dsh's camelCase keys) and
    `WebSearchDeepSeekPlugin`, which registers the provider as
    `deepseek-official`.

### Left out, and why

- **The DeepSeek account route.** dsh sends the account token
  (`x-dsh-auth-token`) instead of the key when the asking session runs on
  `deepseek-account` (`resolveAccountToken`, `accountRejectedError`).
  Karaka has no account route, so every search uses the API key. The
  missing-key message drops dsh's last clause, which points an account
  conversation at its sign-in.
- **Recording the request on the session.** The provider keeps dsh's
  `record_request` hook and its `DeepSeekSearchLlmRequest` (serialized
  with dsh's `apiVersion`). The plugin leaves it unset: dsh appends
  `web/deepseek-search-llm-request` to the current initiator's session,
  and Karaka has no current initiator.
- **Fetch.** The seam carries fetch, but `web-fetch-http` and the
  `web_fetch` tool aren't ported.
- **DeepSeek's Search API provider** (`web-deepseek-api`, which
  registers `deepseek-search-api` and `deepseek-fetch-api` on the same
  key). The base bundle mounts it but selects `deepseek-official`.
- **The tool and the binary.** `tool-web`'s `web_search`, and the
  `web` and `web-search-deepseek` rows, came in step C.

### Departures, with reasons

- **Fixed config.** dsh's fields are volatile: a saved setting reaches
  the next search without remounting. Karaka has no live settings, so
  both rows' configs are fixed at start. The key is still resolved at
  each search.
- **No disposal.** dsh removes a provider when its plugin's fiber is
  disposed. A Karaka runtime's plugins live as long as it does, so only
  `ProviderRegistration::remove` takes one out.
- **The environment is the process's.** Karaka has no launch-environment
  port; the binary copies the `.env` layers into the process environment
  before anything starts (`karaka/src/launch.rs`). Both crates therefore
  read `std::env` through a replaceable lookup, as `karaka-assessment-events`
  and `karaka-skill-filesystem` do. `DSH_*` and `DEEPSEEK_SEARCH_BASE_URL`
  are names no `.env` may set anyway.
- **Credentials are opt-in.** dsh reads `ctx.get('credentials')` when it
  is there. Karaka's kernel has no optional ports, so
  `with_credentials()` adds the port to `requires`, as
  `AnthropicPlugin::with_request_extensions` does.
- **Rows refuse more, earlier.** An unknown key is refused, where dsh's
  schema drops it, and `apiKeyEnv` is checked as a reference when the row
  loads, where dsh checks it at each search. A bad count reads
  "`maxUses (0) must be a whole number of at least 1`", in
  `session-log-deepseek`'s wording rather than schemastery's.
- **Types rule some cases out.** Limits are `u64`, so a fractional limit
  can't be written; a key resolver can't throw synchronously; the
  recorder can't fail (a panic still stops the request).
- **A source without a URL is an error.** dsh's code fails reading
  `item.url.length` and reports an unprocessable body. Karaka says so in
  its own words: "a web_search_result has no url".
- **No client timeout,** as dsh's `fetch` has none. The tool's
  `searchTimeoutMs` bounds the call.

### What surprised me

- **The error text names dsh's own UI**: "the web Models page writes
  it", "Plugins > Built-in plugin settings > Web search", and
  `web-search-deepseek.baseURL`. The text is kept, because the
  model reads it and dsh's tests pin it, but Karaka has none of
  these pages.
- **The credential failure keeps a JavaScript prefix.** dsh renders the
  resolver's rejection with `String(error)`, so the message reads
  "DeepSeek search credential resolution failed: Error: …". The port
  writes the `Error: ` itself so the text matches.
- **Without the policy, the redirect regression hangs rather than
  fails.** reqwest follows the 307 to a target that never answers. The
  test now bounds the search at five seconds, and with the policy
  commented out all five cases fail.
- **reqwest still honours `HTTP_PROXY` and `HTTPS_PROXY`.** It does so
  without the `system-proxy` feature, because hyper-util falls back to
  the environment variables. dsh's egress test (search goes through
  the proxy) should hold, but nothing tests it here.

### Tests

- `karaka-web/tests/web.rs`, 25: dsh's registration, resolution,
  `maxResults`, fetch and `WebError` cases. Karaka's own add the
  environment fallbacks, the config beating the environment, the row's
  config, the plugin, and a `Send` check. Not ported: fiber disposal
  and live selection.
- `karaka-web-search-deepseek`, 50:
  - a unit test of the base URL's order;
  - `tests/deepseek.rs`, 43, against fake servers on localhost: the
    snippet and mapping cases, availability, the recorded and sent
    request (recorded first), the signal, the mid-search settings
    change, every error-handling case that applies, and the plugin (seam
    registration, the config's refusals and defaults, the environment
    key, a stored then rotated key through `Credentials`, and the
    missing-key message);
  - `tests/redirect.rs`, 6: 301, 302, 303, 307 and 308 each fail without
    contacting the target, and a default reqwest client is shown
    forwarding `x-api-key` and the body on a 307.
- Not ported: the account-route cases, Cordis's loader cases,
  `settings.spec.ts` (no live settings), `egress.spec.ts` (no
  `dsh-http-proxy`), and the e2e test.

### Step C: the `web_search` tool and the binary's rows

From `packages/web/tool-web` (`src/index.ts`, `src/search.ts`,
`src/trust.ts`), the search half, and the three rows of dsh's base bundle.

**What was ported**

- **`karaka-tool-web`:**
  - `parse_search_args`: 1 to `searchMaxQueries` queries, none blank
    by JavaScript's `trim()`, then exact duplicates collapsed, the first
    kept, each check with dsh's message;
  - `run_search_queries`: one query keeps the provider's result; several
    run side by side in one task (`join_all`), the first failure aborts
    a batch signal the others share, and every search settles before
    that failure returns. The caller's signal aborts the batch too;
  - `merge_search_results`: sources round-robin by rank, each URL once,
    cut at `searchMaxResults` (which sets `truncated`), and each
    non-empty answer under `### <query>`;
  - `format_search_output`, with `EXTERNAL_WEB_CONTENT_NOTICE` first,
    and a source's label falling back to its URL's host (WHATWG's,
    through `reqwest::Url`), then to the raw URL;
  - the description and schema, word for word and in dsh's key order;
  - the guidance, the `tool:web_search` section at `TOOL_WEB_SEARCH`'s
    2000 (now `SectionOrder::ToolWebSearch`), worked out per assembly:
    empty for an agent that doesn't see `web_search`, dsh's
    snippets text otherwise. The text that recommends `web_fetch` is
    kept, picked only when the agent also sees `web_fetch`;
  - the config with dsh's keys and defaults, and dsh's
    `tool-web: <key> must be a positive integer` checks, at load and at
    start.
- **The binary:** `web`, `web-search-deepseek` and `tool-web` are
  mounted without rows, as dsh's base bundle mounts them; a row,
  by short name or dsh's package name, configures each, and `disabled:
  true` turns it off. The provider is mounted `with_credentials()`.

**Departures, with reasons**

- **`fetch: true` is refused.** `web_fetch` isn't ported, and dsh's
  default turns it on. The row and the plugin refuse it with
  "tool-web: web_fetch isn't ported yet; set fetch: false" rather than
  drop it. `fetchTimeoutMs` and `fetchMaxOutputChars` are read and
  checked only.
- **The built-in rows leave fetch out.** The `web` row has no
  `fetchProvider: http` (no such provider exists yet), and the `tool-web`
  row has `fetch: false`; the rest is dsh's, `searchTimeoutMs: 60000`
  included.
- **The tool keeps its own time.** dsh attaches `searchTimeoutMs` to the
  tool, and `dsh-tool-call-timeout-policy` enforces it: it aborts the
  call's signal, waits for the tool, and answers `Error: tool call timed
  out after <n>ms`. Karaka has no such policy and no signal on tool
  calls, so the tool races its searches against the budget and does the
  same: abort, wait, the same text. The code, `TOOL_TIMEOUT`, can't ride
  on a Karaka tool result.
- **Credentials are mounted for search.** dsh's base bundle always mounts
  `credentials-local`, so its provider resolves `DEEPSEEK_API_KEY`
  through the credential store. The binary mounted the credentials port
  only for server-auth and the service tokens; it now mounts it whenever
  the provider is mounted, so search finds a key the store holds, as the
  chat model does.
- **Text only.** The result's value and `meta` (dsh's search card), the
  `WEB_*` error codes, `presentCall` and `presentResult` aren't
  ported: Karaka's tool results carry text, and it has no presentation
  layer. `isConcurrencySafe` has nothing to inform: the loop runs calls
  one at a time.
- **The rows refuse more, earlier.** An unknown key is refused, where
  dsh's schema drops it, and the counts are checked when the row loads.
  A count that isn't a positive integer of any kind (a string, say) gets
  dsh's positive-integer message, not schemastery's. A row that turns
  `web` off while the provider or the tool stays on is refused at load,
  where dsh would fail to inject the service.

**What surprised me**

- **The guidance and the tool reach every session without presets.**
  `karaka ask` now offers `web_search`, and its system prompt ends with
  the guidance; the CLI tests that pinned the prompt and the tool list
  changed. A preset's tool policy masks both unless its allow list names
  `web_search`, so Play This Life's agents see it only if their preset's
  list names it.

**Tests**

- `karaka-tool-web/tests/search.rs`, 27: formatting, argument checks,
  registration, the schema, guidance per agent view (a preset scope
  allowing none, then `web_search`), the seam's errors through the tool,
  invalid arguments, the single and merged runs, round-robin, the
  failure that aborts and waits, the combined cap, the signal on every
  search, the caller's cancel, the budget (one and two queries, both
  aborted and awaited, dsh's text), the caps reaching the seam, the
  query cap in the schema and before any search, the positive-integer
  checks, and the row's keys. Not ported: `web_fetch`'s cases, `meta`
  and presentation, structured codes, `executionMode`, disposal, the
  export shape and the Exa end-to-end case.
- `karaka` unit test `the_web_rows_configure_or_disable_web_search`:
  the defaults, dsh's rows by package name, `disabled: true`, and the
  refusals (dsh's own `fetch: true` row, a bad count, a bad provider id,
  a bad key reference, `web` off under the others, a second row).
- `karaka/tests/cli.rs`: `the_web_rows_offer_web_search_or_turn_it_off`
  (offered with its guidance, configured, disabled, dsh's row refused
  before any call) and
  `a_presets_allow_list_keeps_web_search_out_unless_it_names_it`.
  `asks_deepseek_in_the_messages_format`,
  `asks_anthropic_and_prints_the_answer` and
  `chat_runs_the_clock_tool_and_keeps_the_conversation` now expect the
  tool and its guidance.

## Images

### Step A: everything but the prompt

From dsh v0.2.1-rc.2's `packages/attachment/attachment`, `packages/llm/llm`,
`packages/llm/llm-pi-ai` and `packages/llm/llm-deepseek`. The application
stores each photo and a prompt will carry its id. The log stores a
reference, and right before a model call Karaka reads the bytes and the
provider sends them inline as base64. Step B adds the prompt part, the
implementation that asks the application, and its row.

**What was ported**

- **`karaka-attachment`, the seam** (`attachment/src/types.ts`,
  `error.ts`, `index.ts`): `ImageRef` (dsh's `ImageAttachmentRef`, field
  for field, unknown fields kept), the four media types, `ImageLimits`,
  `AttachmentError` with dsh's codes, the `Attachments` trait, and
  `InMemoryAttachments` for tests. It sits below `karaka-model`, whose
  messages hold references, so it depends on no Karaka crate.
- **Which models read images** (`inputModalities`):
  `ModelInfo::reads_images`, false when nothing says so, as dsh's
  `DEFAULT_INPUT` and `modelInfo` have it. A model entry's `input`
  overrides pi-ai's catalog; an empty one states no answer for a pi-ai
  route and is refused for DeepSeek's, each as dsh has it. The DeepSeek
  profile's own catalog says yes for `deepseek-flash` only.
- **The block in the log** (`ImageBlock`): `{ type: "image", attachment,
  offloaded? }`, typed, and written back as it was read.
- **Offloaded images** read as text, whether the block or an
  `image/offload` event marks them (`projectOffloadedImages`,
  `imageOffloadProjection`). Admission checked those events already; now
  they change the history too.
- **A model that reads only text** is told each image was left out
  (`projectImagesForTextModel`), in the one place dsh does it, before the
  provider formats the request.
- **The three formats:** Anthropic's and DeepSeek's `image` blocks, and
  `image_url` parts with a `data:` URL for Chat Completions. An image in
  an assistant message is refused, as dsh's adapters refuse it.

**Departures, with reasons**

- **No saving and no resizing.** dsh validates, shrinks and stores the
  images it is given, and makes a smaller copy for each request. The
  photos are the application's here, and resizing them would cost Karaka
  CPU and memory per chat, so they go out as they are.
- **The limits are the providers'.** dsh admits 20 MiB and 8192 px a side
  because it can shrink them. Karaka's 7,500,000 bytes is 10 MB in base64,
  Claude's limit for one image, and 8000 px is Claude's too. The cap of 20
  images a chat is Karaka's own, since every image goes out with every
  request and providers get stricter above 20. The 15 MiB a chat is dsh's
  20 MiB bound on a request's images, before base64.
- **Every call names the chat.** A dsh id is the hash of the bytes and
  checks nobody. An application's id has an owner, so the application
  checks each `lookup` and `read` against the chat. A request with images
  and no session is refused.
- **`lookup` takes ids.** In dsh, saving an image gives its reference.
- **A deleted photo is a note, not a failure.** dsh fails the request when
  an image is missing or no store is mounted. A user can delete a photo in
  the application, and an old chat must still work, so the model reads
  `[image no longer available; …]`. A block in the log whose reference can't
  be read gives the same note.
- **A temporary failure is retried.** dsh reads its own disk and has no
  such failure. Karaka's `Unavailable` becomes a `TRANSPORT` failure,
  which the retry plugin retries.
- **Both notes say earlier replies may have seen the photo.** With only
  "no longer available", Claude took back its own correct answers about a
  photo deleted later in the chat.
- **A photo that can't be read is a note too.** For any other failure, such
  as the application refusing the photo, the model reads `[image could not be loaded this time; …]` and the reason goes to the log. Each request repeats the
  whole chat, so failing on one photo would end every later turn.
- **The registry reads the photos, not each adapter.** `ModelRegistry::get`
  gives back each model wrapped in one that reads a request's photos first,
  4 at a time and each id once. The agent loop and compaction didn't
  change, and a request with no image goes straight through. dsh's
  adapters each read their own, all at once.
- **No text beside an image.** dsh writes `Image <id>; request preview
  <w>x<h>px. It may be resized...` before each one
  (`requestImageHandleText`), so a model can find the original with its
  file tools. Karaka's image is the original, and no tool takes its id.
  The two notes leave the id out for the same reason.
- **Always inline.** dsh uploads to DeepSeek's Files API first and falls
  back to base64.
- **The DeepSeek row takes `input` as well as `inputModalities`,** its
  name in dsh, so one key works for every row. Setting both is refused.
- **An offloaded image on a text-only model** reads as offloaded, where
  dsh's text-only note wins: Karaka writes the first while deriving the
  history, before it knows the model.
- **Images in tool results** still don't reach the model. A Karaka tool
  result is text.

**What surprised me**

- **pi-ai says nearly every OpenAI model reads images.** dsh's source has
  the fact for one model, in a test, but pi-ai 1.1.0's
  `providers/data/openai.json`, the file the catalog was copied from,
  records `input` for each. Of the 63 models copied, only
  `deepseek-v4-pro`, `gpt-4` and `o3-mini` are text alone. Every id was
  checked against that file, its window too.
- **An image is several times the size of any other block,** so
  `Block::Image` is boxed; without that every streamed chunk would carry
  the space for one.

**Tests**, 50 new

- `karaka-attachment`, 8: the JSON both ways, malformed references, the
  validity check, codes, the limits against their base64 sizes, and the
  in-memory photos.
- `karaka-model`, 18: `tests/images.rs` has every outcome of reading
  photos, the bound of 4, order, one read per id, nothing before the first
  poll, cancel on drop, and every other trait method passed on; the
  catalog, `input`, and base64 are unit tests.
- `karaka-session`, 8: the JSON both ways, malformed blocks, and what each
  kind of image reads as, `image/offload` included.
- `karaka-anthropic`, 7, and `karaka-openai`, 4: exact bodies with text
  and images and with images alone, the cache marker, refusals, a text-only
  Chat Completions body byte for byte, and one photo each through the
  registry to a server on localhost.
- One each in `karaka-agent-loop` (a photo reaches both steps of a turn
  and the log has no bytes), `karaka-retry` (a temporary failure is
  retried) and `karaka-token-meter` (an image's price is unchanged), and 2
  in the binary's rows.
- Changed: `blocks_a_model_cannot_read_are_left_out_of_the_history` uses a
  file block, since images are no longer left out, and the registry's
  tests tell models apart by provider name, since `get` wraps each one.

### Step B: the prompt, and the application's photos

From the prompt admission of dsh v0.2.1-rc.2
(`packages/api/session-controller/src/commands.ts:313-362`). The
application's two calls are Karaka's own; `service-tokens.md`, "Images", is
their contract.

**What was built**

- **The prompt part** (`karaka-transport-http`, `wire.rs`):
  `{ "type": "image", "attachmentId" }`, strict.
- **One admission** (`prompt.rs`, `ApplicationChats::admit_content`), used
  by `prompt` and by the browser chat's `steer`, which dropped images
  silently. A repeated request id is answered first. Then, only for a
  message with images, in this order: nothing to read photos with; an
  inline image; a model that reads only text, in dsh's words; too many in
  the message; the lookup; each reference and its size; the chat's limits.
  Every refusal is `session/attachment-invalid` and logs nothing.
- **What a chat holds** (`karaka-session`, `SessionLog::images`): the
  photos in the history the model sees, so none a compaction replaced or an
  offload marked, and those in messages still on their way there, queued in
  the inbox or taken by a step that hasn't logged them. A compaction can
  run between those two, for as long as a model call.
- **The chat's authority** (`karaka-server-auth`'s `ChatAuthority`, provided
  by `karaka-delegated-access`): the newest live grant of the chat's owner,
  whichever message it was for. The open turn's own request can't be used:
  compaction reads photos as a turn starts, before its message is logged.
  None for a worker's chat, an unowned one, or after a restart until the
  next prompt.
- **`karaka-attachment-application`**: `Attachments` over the application's
  endpoint, given to the registry with `set_attachments`. A fresh `tools`
  token per call, no redirects, 5 s to connect and 15 s for the whole call,
  and bodies given up on as soon as they pass their limit. Its errors name
  no token, grant or URL.
- **The binary**: an `attachment-application` row, never mounted without
  one, and only under `serve`, as `delegated-access` is. It is refused at
  load without that application's delegated-access row and `publicKeys`.

**The limits and the lock.** `prompt` and `steer` each run under the chat's
lock (`KarakaIdentity::with_chat_lock`), and hold it from before the
duplicate check until the message is queued, the lookup included. So a
second prompt counts the first one's images. dsh serializes image admission
per agent the same way (`serializeImageAdmission`).

**Departures, with reasons**

- **A refused image says why.** Karaka's `exposeError` answers every bad
  request with `Invalid request`. The user has to know which limit an image
  passed, so `session/attachment-invalid` alone shows its message: with
  `BAD_REQUEST` on the chat API, whose codes the SDK fixes, and with its own
  code and a 400 on the browser routes, where delegated access gave a 503
  and `The assistant is temporarily unavailable.`
- **A failed lookup isn't the user's fault.** dsh gives every attachment
  error the one code. Here a temporary failure is
  `session/attachment-unavailable`, a 503, and a wrong or refused answer is
  a server error, logged and not explained.
- **A model with no facts reads only text.** dsh refuses only when
  `inputModalities` is known. Step A made not knowing a no, so the prompt is
  refused rather than the image dropped later.
- **An inline image is refused by name.** The SDK's old part still parses,
  since `Invalid request` wouldn't say what to send instead.
- **A steer checks its turn twice.** The turn may end during the lookup. The
  prompt then starts a turn of its own, which looks its images up again.
- **The reference is trimmed.** Fields the contract doesn't name are dropped,
  so nothing an application adds, such as a signed URL, is kept in a log
  that browsers read.
- **The bytes say what they are.** The type sent to the provider is read
  from the photo's signature, not from the reference: a provider refuses an
  image that isn't what it is told. dsh decodes the whole image.

**What surprised me**

- **A claimed message is in neither place.** A step takes its input out of
  the inbox, then runs the pre-step hooks, compaction among them, then logs
  it. Counting the history and the inbox alone would have let a second
  prompt past the limit in that window.

**Tests**, 32 new

- `karaka-attachment-application`, 11: both calls as the application checks
  them, every status, redirects, broken and silent connections, bodies over
  the limit with and without a length, wrong lookups, each signature, no
  request without a grant, and no secret in any error; and the row's config.
- `karaka-transport-http`, 11: `tests/images.rs` has the logged blocks, the
  order of the refusals, each limit, a chat's limit across a compaction, two
  prompts at once, and text prompts looking nothing up; and the wire.
- `karaka-delegated-access`, 5: steering with an image, refused, repeated,
  and with its turn over; and the grant choice. They run on
  `karaka-transport-http`'s test runtime.
- `karaka-session`, 2, and `karaka-attachment`, 1.
- The binary, 2: the row, and
  `the_browser_chat_sends_the_applications_photo`, end to end.
- Changed: `each_internal_code_is_exposed_without_its_message` leaves out
  `session/attachment-invalid`, the one code whose message is now shown, and
  `mistakes_are_said_with_where_they_are` lists the new row.
