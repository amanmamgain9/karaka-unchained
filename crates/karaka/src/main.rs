//! `karaka`, the Karaka runtime binary.
//!
//! For now it does three things, all through the agent loop, with one
//! model provider and the retry plugin. `karaka ask <question>` asks one
//! question in a turn of its own and prints the answer as it is written.
//! `karaka chat` adds one tool and holds a conversation read line by line
//! from stdin. `karaka serve` starts the same plugins with the webserver,
//! and runs until it is stopped. `karaka provision-postgres` makes the
//! restricted login Postgres session storage signs in as.

mod adopt;
mod answer;
mod chat;
mod config;
mod current_time;
mod launch;
mod patch;
mod plugins;
mod presets;
mod providers;
mod questions;

use std::ffi::OsString;
use std::io::{self, BufReader, IsTerminal};
use std::process::ExitCode;
use std::sync::Arc;

use std::sync::{Mutex, PoisonError};

use karaka_agent::Agents;
use karaka_kernel::Runtime;
use karaka_model::{Model, ModelRegistry};
use karaka_session::{SessionEvent, SessionId, SessionStore, UserMessage, UserSource};
use karaka_session_persistence::DurableSessions;
use karaka_startup::KarakaStartup;
use karaka_webserver::WebServer;

use crate::answer::Printer;
use crate::chat::Options;
use crate::config::Config;
use crate::questions::Lines;

const USAGE: &str = "\
Usage: karaka ask [options] <question...>
       karaka ask [options] [-]
       karaka chat [options]
       karaka serve [--approval-policy <p>]
       karaka provision-postgres <out.env>

ask asks a model one question and prints the answer as it is written.
With no question, or with -, the question is read from stdin. A request
that fails for a reason worth retrying is tried again first. With
KARAKA_SESSIONS or a session-postgres row, each ask is stored as a run of
its own, under a fresh session-<uuid>, and --session-id <id> carries a
stored run on: one made from this directory, not a subagent's or a fork,
under no preset KARAKA_PRESETS lacks. Without a store, ask keeps nothing.

chat reads messages from stdin, one per line, and answers each through
the agent loop and its tools. Each tool call is printed on a line of its
own, then the answer. A request that fails for a reason worth retrying,
such as a rate limit, is tried again first. With KARAKA_SESSIONS set, the
chat is stored there, or in Postgres with a session-postgres row, and the
next chat in the same session carries on the conversation.

serve starts the same runtime with an HTTP server on KARAKA_HOST and
KARAKA_PORT, says where on stderr, and runs until Ctrl-C or SIGTERM,
which close every connection and write every chat before it exits.
With a session-postgres row, one runtime owns the store at a time: a
second starts, says it waits, and takes over when the first stops. With
an application-http row in KARAKA_PLUGINS it serves Karaka's application
chat routes, which @karaka-ai/sdk calls; anything else is answered 404.

provision-postgres makes the restricted login, karaka_runtime, that a
session-postgres row signs in as, with the database owner's URL in
DATABASE_URL, over verified TLS (KARAKA_DATABASE_SSL_CA, a PEM, or
KARAKA_DATABASE_SSL_CA_FILE; the system's roots otherwise). It grants
the login public.karaka_sessions and public.karaka_events only, and
writes its URL, password and all, to <out.env>, a new file only you can
read. The password is never printed. It doesn't change a login that
exists.

ask, chat and serve load skills: a directory holding a SKILL.md file, under the
project's .dsh/skills or .agents/skills, or ~/.dsh/skills or
~/.agents/skills. The model is shown each skill's name and description
and loads the ones a task needs; /name in a message loads that skill for
the model at once. A chat sees skills added or changed while it runs.

With KARAKA_PRESETS, each session runs an agent preset: its own persona,
tools and skills, from a YAML file of presets. A new session runs the
default preset, KARAKA_PRESET or the file's first; --preset picks another
before the session's first turn. A preset row's plugins may be persona
(prefix, suffix, complete, includeRuntimeContext), tool-policy (allow,
deny), skill-filesystem (includeDefaultRoots, customSkillDirs, watch)
and mcp-client (an MCP server, with dsh's config: transport stdio or
streamable-http, serverName, command, args, env, cwd or url, headers,
toolCallTimeoutMs, failOnStartupError, reconnect). With presets, skills
come only from their skill-filesystem rows.

MCP servers' tools are named mcp__<serverName>__<tool>. A server is
connected before the first message, and reconnected if it drops. A
preset's mcp-client rows are that preset's alone.

KARAKA_PLUGINS names a YAML list of global plugin rows, each with a name
(or an id naming it), an optional disabled, and a config:
  mcp-client           an MCP server every session sees, with the
                       config a preset's mcp-client row takes
  application-catalog  servers: the application endpoints expected
  server-auth          applications, each with an id, a chatCredential
                       and a toolCredential: the names of environment
                       variables holding the bearer values, read at
                       every use. Service tokens: karakaId, with
                       signingKeyId and signingKeyCredential (the
                       variable holding Karaka's PKCS #8 ES256 key), and
                       each application's publicKeys, a list of { kid,
                       publicKey } (SPKI PEM) or { kid,
                       publicKeyCredential }, read at start. An
                       application with publicKeys calls the chat API
                       with chats tokens and gets tools tokens on its
                       tool endpoint, so it has no chatCredential or
                       toolCredential
  mcp-application      an application's MCP endpoint: applicationId,
                       serverName, url, headers, toolCallTimeoutMs,
                       failOnStartupError, allow, deny, reconnect
  application-http     serve's application chat routes: path (/v1),
                       handleQuestions (true), maxBodyBytes (1048576, a
                       prompt's photos not counted). It needs a
                       server-auth row, whose chatCredential
                       the application server sends, and KARAKA_SESSIONS.
                       With browserPath, browsers reach the chat their
                       credential names there, over HTTP and a WebSocket
                       at <browserPath>/socket: browserOrigins and
                       browserAgentIds are required; browserMethods,
                       browserEvents and browserHeartbeatMs (15000)
                       are optional
  browser-auth         the browser credentials' verifier: applicationId,
                       issuer, audience, maxTokenAgeSeconds, and keys,
                       each an id, an algorithm (ES256, RS256 or EdDSA)
                       and an SPKI PEM publicKey
  application-run-policy
                       Play This Life's bounds on the sessions one
                       application owns: applicationId, usageUrl,
                       maxSteps, maxDurationMs (time asking a person
                       doesn't count), applicationTools (whose calls
                       must be the ones the log recorded, run once) and
                       requestIdTools (which must pass the turn's
                       request id as batchId); each assistant message's
                       usage is posted to usageUrl, each attempt with a
                       fresh usage token signed with server-auth's key
  assessment-events    Play This Life's assessment pushes: the save
                       tool's push goes to its player's browsers and is
                       taken out of what the agent reads. Under serve,
                       GET /karaka/browser/assessments streams them to a
                       browser from one of origins, with an events
                       credential (ES256, KARAKA_BROWSER_PUBLIC_KEY;
                       applicationId, tenantId, issuer, audience, keyId),
                       and GET /v1/assessment-work rings the worker when
                       the database (urlEnvironment, caFile, ssl) sends
                       NOTIFY assessment_work, for an assessment-work
                       token signed with one of its application's
                       publicKeys in server-auth
  delegated-access     Play This Life's delegated access, under serve:
                       POST /karaka/browser/applicationCreate and
                       applicationPrompt from one of origins, each first
                       admitted by the application at admissionUrl (an
                       admission token signed with server-auth's key,
                       the browser credential in X-Karaka-User-Credential),
                       a prompt's grant carried by its turn's calls of
                       the application's MCP tools; and GET
                       /v1/delegated-access and GET /v1/health (storage
                       ready) for applicationId's delegated-access and
                       health tokens. It needs browser-auth and
                       application-http rows
  attachment-local     the photos in chats, kept in a folder: a prompt
                       carries them, and each model call reads them from
                       there. Mounted without a row, as dsh's base bundle
                       mounts it: path ($DSH_HOME/attachments/v1),
                       maxImageBytes (7500000), maxImageDimension (8000),
                       maxImagesPerMessage (20), maxImagesPerChat (20),
                       maxChatImageBytes (15728640), and maxAgeDays (7)
                       and maxBytes (5000000000), past which photos that a
                       lasting store has are cleared. disabled: true turns
                       it off, and a prompt with an image is refused
  attachment-s3        a lasting copy of those photos in a store that
                       speaks S3, such as Supabase Storage, made in the
                       background: endpoint, region, bucket (it must
                       exist), prefix (photos), accessKeyIdCredential and
                       secretAccessKeyCredential (names of credentials),
                       and timeoutMs (30000). A photo is at
                       <prefix>/<chat>/<hash>. It needs attachment-local
  session-postgres     chat's and serve's sessions in Postgres, in Play
                       This Life's tables, in place of KARAKA_SESSIONS
                       (never both): urlEnvironment (KARAKA_DATABASE_URL),
                       caEnvironment (KARAKA_DATABASE_SSL_CA, a PEM with
                       \n for newlines), caFile, schema (public), prefix
                       (karaka), role (karaka_runtime), ssl (true; false
                       only for localhost). The URL must sign in as the
                       restricted role; session-persistence-postgres
                       names it too
  web, web-search-deepseek, tool-web
                       web search, mounted without rows as dsh's base
                       bundle mounts them: web (searchProvider
                       deepseek-official), web-search-deepseek (apiKeyEnv
                       DEEPSEEK_API_KEY; apiKey, baseURL, model,
                       apiVersion, maxTokens, maxUses) and tool-web's
                       web_search tool (searchTimeoutMs 60000,
                       searchMaxResults 8, searchMaxQueries 4; fetch must
                       be false: web_fetch isn't ported). A row
                       configures one, and disabled: true turns it off
Package names, such as @karaka-ai/mcp-application or
@deepseek-ai/dsh-tool-web, work too.
An application's tools reach a session only when the application owns
it (KARAKA_APPLICATION_ID and the rest), and only the names both its
row and the session's preset allow: a preset's tool-policy allow list
must name them, so an mcp-application row needs KARAKA_PRESETS. Each
call sends the toolCredential as a Bearer token, with the owner and the
session's id.

Either may ask you a question on stderr. Answer it on stdin with an
option's number (numbers separated by commas where several may be
picked), or type your own answer; an empty line skips it.

Options, before the question:
  --ask-before <tool>       ask for your approval, on stderr, before each
                            call to <tool>; y allows it once, anything else
                            rejects it. May be given more than once
  --approval-policy <p>     ask (the default) asks you; never rejects
                            every approval without asking
  --preset <id>             the preset the session runs, from
                            KARAKA_PRESETS; only before its first turn
  --session-id <id>         ask only: carry on the stored run <id>,
                            exactly as given; an unknown id is an error
  --patch <file>            a dsh patch file over the built-in rows,
                            Karaka's profile's: rows patched by id,
                            `insert` rows, agent presets, whose
                            cordis:include paths are read from
                            $DSH_HOME/profiles/karaka. The harness home is
                            KARAKA_HOME, else DSH_HOME, else ./.karaka, as
                            Karaka's launcher gives it. It replaces
                            KARAKA_PLUGINS, KARAKA_PRESETS, KARAKA_PRESET,
                            KARAKA_SESSIONS and KARAKA_SYSTEM; !!js values
                            and rows named by a file path are refused

Settings come from the environment:
  KARAKA_PROVIDER     anthropic (the default), deepseek or openai. deepseek
                      speaks Anthropic's Messages format, as dsh does;
                      openai is for Chat Completions servers such as
                      OpenAI and Ollama
  KARAKA_ROUTE        the name the provider's model is registered under,
                      such as deepseek or ollama (optional; the provider's
                      name otherwise)
  KARAKA_MODEL        the model's id; by default claude-opus-5-5 for
                      anthropic and deepseek-flash for deepseek
  KARAKA_SYSTEM       the deployment's persona: the system prompt after
                      Karaka's identity line (optional)
  KARAKA_MAX_TOKENS   the most the model may write (optional; deepseek
                      sends 256000 otherwise)
  KARAKA_EFFORT       low, medium, high, xhigh or max (optional; the
                      provider's default otherwise). deepseek takes only
                      low, high or max, and high is its default
  KARAKA_MAX_RETRIES  how many times a request that failed for a reason
                      worth retrying, such as a rate limit, is retried
                      (optional; 5 otherwise). 0 turns retries off
  KARAKA_SESSIONS     a directory chat keeps its sessions in, one file
                      each (optional; chats are kept in memory otherwise)
  KARAKA_SESSION      the name of chat's session (optional; chat otherwise)
  KARAKA_PRESETS      a YAML file of agent presets (optional; no presets
                      otherwise)
  KARAKA_PRESET       the default preset's id (optional; the file's first
                      otherwise)
  KARAKA_PLUGINS      a YAML file of global plugin rows (optional)
  KARAKA_HOST         the address serve listens on: one IPv4 or IPv6
                      address of this machine, never 0.0.0.0 or ::
                      (optional; 127.0.0.1 otherwise)
  KARAKA_PORT         the port serve listens on; 0 picks a free one
                      (optional; 8787 otherwise)
  KARAKA_APPLICATION_ID, KARAKA_TENANT_ID, KARAKA_USER_ID
                      the owner of the session this run opens: an
                      application, a tenant and a user. KARAKA_USER_ID
                      asks for one and needs the other two (optional; no
                      owner otherwise)
  ANTHROPIC_API_KEY   needed for anthropic
  ANTHROPIC_BASE_URL  another server for anthropic (optional)
  ANTHROPIC_THINKING_DISPLAY
                      summarized (the default) or omitted
  ANTHROPIC_CACHE     short (the default, 5 minutes), long (1 hour) or off
  DEEPSEEK_API_KEY    needed for deepseek
  DEEPSEEK_BASE_URL   another server for deepseek (optional; by default
                      https://api.deepseek.com/anthropic)
  DEEPSEEK_THINKING   enabled (the default) or disabled; disabled takes
                      no KARAKA_EFFORT
  OPENAI_BASE_URL     needed for openai, such as https://api.openai.com/v1
  OPENAI_API_KEY      for openai (optional)
  DSH_HOME            where ~/.dsh is: its skills are DSH_HOME/skills,
                      and ask, chat and serve read DSH_HOME/.env and the
                      credential store DSH_HOME/.credentials.yaml
                      (optional)
  DSH_AGENTS_HOME     where ~/.agents is: its skills are
                      DSH_AGENTS_HOME/skills (optional)
  DSH_BUNDLED_SKILL_DIR
                      one more directory of skills, after the others
                      (optional)

ask, chat and serve read ./.env, then DSH_HOME/.env, for whatever the
environment doesn't set; neither may set PATH, DSH_* and the like. For
a model key or a credential a plugin row names, the store's refs win over
all three.
";

/// What the command line asks for.
#[derive(Debug, PartialEq)]
enum Command {
    /// Ask the question given on the command line.
    Ask(String, Options),
    /// Ask a question read from stdin.
    AskFromStdin(Options),
    /// Hold a conversation read from stdin.
    Chat(Options),
    /// Serve HTTP until stopped.
    Serve(Options),
    /// Make the restricted Postgres login, writing its URL to this file.
    ProvisionPostgres(Option<String>),
    /// Print the usage text: for `--help`, or a command line that isn't right.
    Usage,
    /// Print this, then the usage text.
    Invalid(String),
}

/// Reads the arguments that follow the program's name.
fn parse_args(args: &[String]) -> Command {
    let Some((command, rest)) = args.split_first() else {
        return Command::Usage;
    };
    if command == "provision-postgres" {
        return match rest {
            [] => Command::ProvisionPostgres(None),
            [path] => Command::ProvisionPostgres(Some(path.clone())),
            _ => Command::Usage,
        };
    }
    if command != "ask" && command != "chat" && command != "serve" {
        return Command::Usage;
    }
    let (parsed, words) = match options(rest) {
        Ok(parsed) => parsed,
        Err(message) => return Command::Invalid(message),
    };
    match (command.as_str(), words) {
        ("ask", []) => Command::AskFromStdin(parsed),
        ("ask", [dash]) if dash == "-" => Command::AskFromStdin(parsed),
        ("ask", words) => Command::Ask(words.join(" "), parsed),
        (_, _) if command != "ask" && parsed.session_id.is_some() => Command::Invalid(
            "--session-id is for ask; chat names its session with KARAKA_SESSION".into(),
        ),
        ("chat", []) => Command::Chat(parsed),
        ("serve", []) if parsed.preset.is_some() || !parsed.approvals.ask_before.is_empty() => {
            Command::Invalid(
                "serve takes no --preset or --ask-before: it opens no session, and has no terminal to ask on".into(),
            )
        }
        ("serve", []) => Command::Serve(parsed),
        _ => Command::Usage,
    }
}

/// The options at the front of `args`, and the words after them. `--`
/// ends the options.
fn options(mut args: &[String]) -> Result<(Options, &[String]), String> {
    let mut parsed = Options::default();
    while let Some((first, rest)) = args.split_first() {
        let (name, inline) = match first.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (first.as_str(), None),
        };
        if name == "--" {
            return Ok((parsed, rest));
        }
        if name != "--ask-before"
            && name != "--approval-policy"
            && name != "--preset"
            && name != "--session-id"
            && name != "--patch"
        {
            break;
        }
        let (value, rest) = match inline {
            Some(value) => (value, rest),
            None => match rest.split_first() {
                Some((value, rest)) => (value.clone(), rest),
                None => return Err(format!("{name} needs a value")),
            },
        };
        // A session id is opaque, so whitespace is part of it: only a blank
        // one is refused, as dsh headless refuses it.
        if name == "--session-id" && value.trim().is_empty() {
            return Err("--session-id requires a non-empty session id".into());
        }
        if value.is_empty() {
            return Err(format!("{name} needs a value"));
        }
        match name {
            "--ask-before" => parsed.approvals.ask_before.push(value),
            "--preset" => parsed.preset = Some(value),
            "--session-id" => parsed.session_id = Some(value),
            "--patch" => parsed.patch = Some(std::path::PathBuf::from(value)),
            _ => {
                parsed.approvals.policy = Some(value.parse().map_err(|error| format!("{error}"))?);
            }
        }
        args = rest;
    }
    Ok((parsed, args))
}

fn main() -> ExitCode {
    // `args_os`, because `args` panics on an argument that isn't UTF-8.
    let args: Result<Vec<String>, OsString> = std::env::args_os()
        .skip(1)
        .map(OsString::into_string)
        .collect();
    let command = match args.map(|args| parse_args(&args)) {
        Ok(Command::Invalid(message)) => {
            eprintln!("karaka: {message}");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
        Ok(Command::Usage) | Err(_) => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
        Ok(command) => command,
    };
    // A run reads the `.env` layers and the credential store first, as
    // dsh's CLI does for a profile run (`apps/cli/src/bin.ts:36`), while
    // this is the process's only thread.
    // With a patch file the binary runs as Karaka's TypeScript profile,
    // under the harness home Karaka's own launcher gives dsh:
    // `KARAKA_HOME`, else `DSH_HOME`, else `./.karaka`
    // (`packages/karaka/agent/src/bin.ts:23-28`).
    if let Command::Ask(_, options)
    | Command::AskFromStdin(options)
    | Command::Chat(options)
    | Command::Serve(options) = &command
        && options.patch.is_some()
    {
        let home = std::env::var("KARAKA_HOME")
            .or_else(|_| std::env::var("DSH_HOME"))
            .unwrap_or_else(|_| ".karaka".into());
        // SAFETY: the process's only thread, before the runtime starts.
        unsafe { std::env::set_var("DSH_HOME", karaka_launch_environment::absolute(&home)) };
    }
    if !matches!(command, Command::ProvisionPostgres(_))
        && let Err(message) = launch::start()
    {
        eprintln!("karaka: {message}");
        return ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("karaka: couldn't start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(run(command))
}

async fn run(command: Command) -> ExitCode {
    let result = match command {
        Command::Ask(question, options) => ask(Some(question), options).await,
        Command::AskFromStdin(options) => ask(None, options).await,
        Command::Chat(options) => {
            match Config::from_env_with(
                &launch::setting,
                &launch::credential,
                options.patch.as_deref(),
            ) {
                Ok(config) => chat::chat(config, options).await,
                Err(message) => Err(message),
            }
        }
        Command::Serve(options) => serve(options).await,
        Command::ProvisionPostgres(destination) => {
            return provision_postgres(destination).await;
        }
        Command::Usage | Command::Invalid(_) => unreachable!("handled before the runtime"),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("karaka: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Asks the model one question and prints the answer. With no question, it
/// is read from stdin.
async fn ask(question: Option<String>, options: Options) -> Result<(), String> {
    let Options {
        approvals,
        preset,
        session_id,
        patch,
    } = options;
    // The settings are read before stdin, so a mistake in them shows at once,
    // not after someone has typed out a question.
    let config = Config::from_env_with(&launch::setting, &launch::credential, patch.as_deref())?;
    let question = match question {
        Some(question) => question,
        None => read_stdin()?,
    };
    let question = question.trim();
    if question.is_empty() {
        return Err("the question is empty".into());
    }

    // The question is a one-turn chat on a session of its own, so it goes
    // through the agent loop and is retried as the provider's policy says.
    // The answer is printed from the loop's live frames as it is written.
    let route = config.provider.route().to_owned();
    let owner = config.owner.clone();
    // With a store, the run is stored, as dsh's headless runner stores
    // every one-shot run; without one, it stays in memory, as before.
    let (plugins, storage) = chat::loop_plugins(config, &approvals, chat::Mode::Ask)?;
    let runtime = Runtime::start(plugins)
        .await
        .map_err(|error| error.to_string())?;
    // Checked before the turn, so an unknown route lists the routes there
    // are, rather than failing the turn.
    model_at(&runtime.get::<ModelRegistry>(), &route)?;
    // The model's questions are put on the terminal, and answered from
    // stdin, which `ask` otherwise reads only for a question it wasn't
    // given: `printf '1\n' | karaka ask "…"` picks the first option.
    chat::answer_on_the_terminal(
        &runtime,
        &Arc::new(Lines::new(BufReader::new(io::stdin()))),
        &approvals,
    );

    let result = run_ask(
        &runtime,
        storage,
        question,
        owner.as_ref(),
        preset.as_deref(),
        session_id,
    )
    .await;
    // What the run said is written, and a store's lock let go, before the
    // process exits, as dsh's runner exits once the tree is disposed.
    let closed = storage.close(&runtime).await;
    result.and(closed)
}

/// One `ask` run on its session: a fresh one, or the stored one
/// `session_id` names, adopted under dsh headless's checks. It ends with a
/// flush of the session, as dsh's runner ends with `sessions.flush`, so
/// what each listener keeps, the usage a run policy delivers included, is
/// done before the process exits.
async fn run_ask(
    runtime: &Runtime,
    storage: chat::Storage,
    question: &str,
    owner: Option<&karaka_identity::ApplicationOwner>,
    preset: Option<&str>,
    session_id: Option<String>,
) -> Result<(), String> {
    let durable = storage.durable().then(|| runtime.get::<DurableSessions>());
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|dir| dir.to_str().map(str::to_owned));
    let id = match (&session_id, durable.is_some()) {
        (Some(id), _) => SessionId::new(id.as_str()),
        (None, true) => adopt::fresh_id()?,
        // No store: one session in memory, as before.
        (None, false) => SessionId::new("ask"),
    };
    if session_id.is_some() {
        adopt::check_stored(runtime, durable.as_deref(), &id, cwd.as_deref()).await?;
    }
    if let Some(owner) = owner {
        chat::admit(runtime, &id, owner, durable.as_deref(), cwd.clone()).await?;
    }
    if let Some(durable) = &durable {
        let session = durable
            .open(id.clone(), cwd.clone())
            .await
            .map_err(|error| error.to_string())?;
        if session_id.is_some() {
            // The check read a snapshot; check what was opened, now that no
            // one else can write it.
            adopt::assert_adoptable(
                runtime,
                session.header(),
                &session.events(),
                &id,
                cwd.as_deref(),
            )?;
        }
    }
    let agent = runtime
        .get::<dyn Agents>()
        .open(id.clone())
        .map_err(|error| error.to_string())?;
    chat::select_preset(runtime, &id, preset)?;
    let store = runtime.get::<SessionStore>();
    let start = store.get(&id).map_or(0, |session| session.len());
    let printer = Arc::new(Mutex::new(Printer::new(io::stderr().is_terminal())));
    let printing = Arc::clone(&printer);
    let _subscription = agent.subscribe(Arc::new(move |frame| {
        printing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .frame(frame);
    }));
    agent
        .followup(UserMessage::text(
            format!("user-{start}"),
            UserSource::user(),
            question,
        ))
        .map_err(|error| format!("couldn't send the question: {error}"))?;
    agent.when_idle().await;
    store.flush(&id).await.map_err(|error| error.to_string())?;

    // The run's own events: an adopted session's earlier turns aren't this
    // run's outcome. (dsh: `summarize` from `firstSeq`.)
    let ending = store
        .events_since(&id, karaka_session::Seq(start as u64))
        .map_err(|error| error.to_string())?
        .into_iter()
        .rev()
        .find_map(|entry| match entry.event {
            SessionEvent::TurnEnd(end) => Some(end.reason),
            _ => None,
        });
    printer
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .finish(ending.as_ref())
}

/// Starts the runtime with the webserver, says where it listens, and runs
/// until Ctrl-C or SIGTERM, then closes every connection.
async fn serve(options: Options) -> Result<(), String> {
    let config = Config::from_env_with(
        &launch::setting,
        &launch::credential,
        options.patch.as_deref(),
    )?;
    // With a patch file, the `webserver` row says where to listen.
    let listen = match &config.patched {
        Some(patched) => {
            karaka_webserver::WebServerConfig::new(patched.host.clone(), patched.port)?
        }
        None => config::listen(|name: &str| std::env::var(name).ok())?,
    };
    let (plugins, storage) =
        chat::loop_plugins(config, &options.approvals, chat::Mode::Serve(listen))?;
    let runtime = Runtime::start(plugins)
        .await
        .map_err(|error| error.to_string())?;
    let startup = runtime.get::<KarakaStartup>();
    startup.commit();
    let server = runtime.get::<WebServer>();
    match server.origin() {
        Ok(origin) => eprintln!("karaka: listening on {origin}"),
        Err(_) => eprintln!(
            "karaka: listening on {} port {}",
            server.host(),
            server.port()
        ),
    }
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| format!("couldn't watch for SIGTERM: {error}"))?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            result.map_err(|error| format!("couldn't watch for Ctrl-C: {error}"))?;
        }
        _ = terminate.recv() => {}
    }
    startup.withdraw();
    server.close().await;
    // What the chats said is written before the process exits, and a
    // runtime waiting for the Postgres store takes it over.
    storage.close(&runtime).await?;
    eprintln!("karaka: stopped");
    Ok(())
}

/// Makes the restricted login a session-postgres row signs in as, as Play
/// This Life's `provision.mjs` does, with its messages. Its URL goes only
/// to `destination`; nothing printed holds the password.
async fn provision_postgres(destination: Option<String>) -> ExitCode {
    let failed = |message: &str| {
        eprintln!("karaka: {message}");
        ExitCode::FAILURE
    };
    let url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| !url.is_empty());
    let (Some(destination), Some(url)) = (destination, url) else {
        return failed("Supply DATABASE_URL and a new output .env path.");
    };
    let ca = match std::env::var("KARAKA_DATABASE_SSL_CA") {
        Ok(ca) => Some(ca),
        Err(_) => match std::env::var("KARAKA_DATABASE_SSL_CA_FILE") {
            Ok(file) if !file.is_empty() => match std::fs::read_to_string(&file) {
                Ok(ca) => Some(ca),
                Err(error) => return failed(&format!("couldn't read {file}: {error}")),
            },
            _ => None,
        },
    };
    let provision = match karaka_session_postgres::provision::Provision::new(&url, ca) {
        Ok(provision) => provision,
        Err(message) => return failed(&message),
    };
    match provision.run(std::path::Path::new(&destination)).await {
        Ok(()) => {
            println!("Created the restricted Karaka login. Credentials saved to {destination}.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            // An uncertain commit keeps the generated credential, to
            // recover with.
            eprintln!(
                "Karaka login provisioning did not finish. Any generated credential file was \
                 retained. Check the role before retrying."
            );
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// The model registered under `route`, or an error that lists the routes
/// there are.
fn model_at(registry: &ModelRegistry, route: &str) -> Result<Arc<dyn Model>, String> {
    registry.get(route).ok_or_else(|| {
        let routes = registry.routes();
        if routes.is_empty() {
            format!("no model is registered under the route \"{route}\"; no routes are registered")
        } else {
            format!(
                "no model is registered under the route \"{route}\"; the routes are: {}",
                routes.join(", ")
            )
        }
    })
}

/// All of stdin, as the question.
fn read_stdin() -> Result<String, String> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        eprintln!("Type the question, then press Ctrl-D.");
    }
    // This blocks the thread, but nothing else is running yet to be held up.
    io::read_to_string(stdin).map_err(|error| format!("couldn't read the question: {error}"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use karaka_model::ModelRegistry;
    use karaka_openai::OpenAiModel;

    use karaka_user_approval::ApprovalPolicy;

    use super::{Command, Options, model_at, parse_args};
    use crate::chat::Approvals;

    fn parse(args: &[&str]) -> Command {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        parse_args(&args)
    }

    #[test]
    fn the_words_after_ask_are_the_question() {
        assert_eq!(
            parse(&["ask", "what", "is", "2 + 2?"]),
            Command::Ask("what is 2 + 2?".into(), Options::default())
        );
    }

    #[test]
    fn no_question_or_a_dash_reads_stdin() {
        assert_eq!(parse(&["ask"]), Command::AskFromStdin(Options::default()));
        assert_eq!(
            parse(&["ask", "-"]),
            Command::AskFromStdin(Options::default())
        );
    }

    #[test]
    fn a_dash_among_other_words_is_part_of_the_question() {
        assert_eq!(
            parse(&["ask", "-", "why"]),
            Command::Ask("- why".into(), Options::default())
        );
    }

    #[test]
    fn chat_takes_no_arguments() {
        assert_eq!(parse(&["chat"]), Command::Chat(Options::default()));
        assert_eq!(parse(&["chat", "hello"]), Command::Usage);
    }

    #[test]
    fn approval_options_come_before_the_question() {
        let approvals = Options {
            approvals: Approvals {
                policy: Some(ApprovalPolicy::Never),
                ask_before: vec!["working_directory".into(), "todo_write".into()],
            },
            preset: None,
            session_id: None,
            patch: None,
        };
        assert_eq!(
            parse(&[
                "ask",
                "--ask-before",
                "working_directory",
                "--approval-policy=never",
                "--ask-before=todo_write",
                "where",
                "am",
                "I?"
            ]),
            Command::Ask("where am I?".into(), approvals.clone())
        );
        assert_eq!(
            parse(&[
                "chat",
                "--approval-policy",
                "never",
                "--ask-before",
                "working_directory",
                "--ask-before",
                "todo_write"
            ]),
            Command::Chat(approvals)
        );
        // `--` ends the options, and an option after the question is a word.
        assert_eq!(
            parse(&["ask", "--", "--ask-before", "x"]),
            Command::Ask("--ask-before x".into(), Options::default())
        );
        assert_eq!(
            parse(&["ask", "why", "--ask-before", "x"]),
            Command::Ask("why --ask-before x".into(), Options::default())
        );
    }

    #[test]
    fn a_preset_option_comes_before_the_question() {
        let coach = Options {
            preset: Some("coach".into()),
            ..Options::default()
        };
        assert_eq!(
            parse(&["ask", "--preset", "coach", "hi"]),
            Command::Ask("hi".into(), coach.clone())
        );
        assert_eq!(parse(&["chat", "--preset=coach"]), Command::Chat(coach));
        assert_eq!(
            parse(&["chat", "--preset"]),
            Command::Invalid("--preset needs a value".into())
        );
    }

    #[test]
    fn a_bad_approval_option_is_refused() {
        assert_eq!(
            parse(&["chat", "--approval-policy", "sometimes"]),
            Command::Invalid("approval policy must be one of \"ask\" or \"never\"".into())
        );
        assert_eq!(
            parse(&["ask", "--ask-before"]),
            Command::Invalid("--ask-before needs a value".into())
        );
        assert_eq!(
            parse(&["ask", "--ask-before=", "why"]),
            Command::Invalid("--ask-before needs a value".into())
        );
    }

    #[test]
    fn serve_takes_only_the_approval_policy() {
        assert_eq!(parse(&["serve"]), Command::Serve(Options::default()));
        assert_eq!(
            parse(&["serve", "--approval-policy", "never"]),
            Command::Serve(Options {
                approvals: Approvals {
                    policy: Some(ApprovalPolicy::Never),
                    ask_before: Vec::new(),
                },
                preset: None,
                session_id: None,
                patch: None,
            })
        );
        assert_eq!(parse(&["serve", "now"]), Command::Usage);
        for args in [
            &["serve", "--preset", "a"][..],
            &["serve", "--ask-before", "x"],
        ] {
            assert_eq!(
                parse(args),
                Command::Invalid(
                    "serve takes no --preset or --ask-before: it opens no session, and has no terminal to ask on".into()
                )
            );
        }
    }

    #[test]
    fn a_session_id_is_ask_only_and_kept_exactly() {
        assert_eq!(
            parse(&["ask", "--session-id", " s 1 ", "hi"]),
            Command::Ask(
                "hi".into(),
                Options {
                    session_id: Some(" s 1 ".into()),
                    ..Options::default()
                }
            )
        );
        assert_eq!(
            parse(&["ask", "--session-id= ", "hi"]),
            Command::Invalid("--session-id requires a non-empty session id".into())
        );
        for command in ["chat", "serve"] {
            assert_eq!(
                parse(&[command, "--session-id", "s"]),
                Command::Invalid(
                    "--session-id is for ask; chat names its session with KARAKA_SESSION".into()
                )
            );
        }
    }

    #[test]
    fn provision_postgres_takes_one_path() {
        assert_eq!(
            parse(&["provision-postgres", "out.env"]),
            Command::ProvisionPostgres(Some("out.env".into()))
        );
        assert_eq!(
            parse(&["provision-postgres"]),
            Command::ProvisionPostgres(None)
        );
        assert_eq!(parse(&["provision-postgres", "a", "b"]), Command::Usage);
    }

    #[test]
    fn anything_else_gets_the_usage_text() {
        assert_eq!(parse(&[]), Command::Usage);
        assert_eq!(parse(&["--help"]), Command::Usage);
        assert_eq!(parse(&["-h"]), Command::Usage);
        assert_eq!(parse(&["chat", "hello"]), Command::Usage);
    }

    #[test]
    fn an_unknown_route_is_an_error_that_lists_the_routes() {
        let registry = ModelRegistry::new();
        let Err(error) = model_at(&registry, "deepseek") else {
            panic!("expected no model");
        };
        assert_eq!(
            error,
            "no model is registered under the route \"deepseek\"; no routes are registered"
        );

        for route in ["anthropic", "ollama"] {
            let model = OpenAiModel::new("http://127.0.0.1:1");
            registry.register(route, Arc::new(model)).unwrap();
        }
        let Err(error) = model_at(&registry, "deepseek") else {
            panic!("expected no model");
        };
        assert_eq!(
            error,
            "no model is registered under the route \"deepseek\"; the routes are: anthropic, ollama"
        );
        assert!(model_at(&registry, "ollama").is_ok());
    }
}
