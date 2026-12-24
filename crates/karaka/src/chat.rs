//! `karaka chat`: a line-by-line conversation with the agent loop.
//!
//! Each line read from stdin is a followup to one session's agent. Once the
//! agent is idle, the turn's tool calls are printed one per line, then the
//! model's final text, all read back from the session's log.
//!
//! With `KARAKA_SESSIONS` set, the session is kept in that directory: a
//! chat in a session already stored there carries on its conversation.
//! The session is made durable after each turn, and given up when stdin
//! ends.

use std::collections::HashMap;
use std::io::{self, BufReader, IsTerminal, Write};
use std::sync::Arc;

use karaka_agent::{AgentComposition, Agents, ModelSelection};
use karaka_agent_default_model::AgentDefaultModelPlugin;
use karaka_agent_loop::{AgentLoopPlugin, LoopConfig};
use karaka_agent_presets::AgentPresets;
use karaka_application_run_policy::RunPolicyPlugin;
use karaka_assessment_events::AssessmentEventsPlugin;
use karaka_attachment_local::{AttachmentLocalConfig, AttachmentLocalPlugin};
use karaka_attachment_s3::AttachmentS3Plugin;
use karaka_browser_auth::BrowserAuthPlugin;
use karaka_compaction::CompactionHooksPlugin;
use karaka_compaction_basic::{CompactionBasicPlugin, Level as CompactionLevel};
use karaka_compaction_tool_result_pruner::ToolResultPrunerPlugin;
use karaka_credentials::CredentialsPlugin;
use karaka_deepseek_llm_api_extensions::DeepSeekLlmApiExtensionsPlugin;
use karaka_delegated_access::DelegatedAccessPlugin;
use karaka_fs_local::LocalFsPlugin;
use karaka_identity::{
    ApplicationOwner, IdentityError, KarakaIdentity, KarakaIdentityPlugin, Reservation,
};
use karaka_kernel::{DynPlugin, Runtime};
use karaka_mcp_application::{ApplicationCatalogPlugin, McpApplicationPlugin};
use karaka_mcp_client::{Level, Log, McpClientsPlugin};
use karaka_model::Block;
use karaka_model::Effort;
use karaka_retry::RetryPlugin;
use karaka_server_auth::{ServerAuthPlugin, ServiceCredentialsPlugin};
use karaka_session::{
    Entry, Seq, SessionEvent, SessionId, SessionStore, SessionsPlugin, TurnEndReason, UserMessage,
    UserSource,
};
use karaka_session_jsonl::{JsonlConfig, JsonlPlugin};
use karaka_session_log_deepseek::SessionLogDeepSeekPlugin;
use karaka_session_persistence::{DurableSessions, DurableSessionsPlugin};
use karaka_session_postgres::{PostgresSessionPersistence, PostgresSessionsPlugin};
use karaka_session_projection::SessionProjectionsPlugin;
use karaka_session_query::SessionQueryPlugin;
use karaka_skill::SkillsPlugin;
use karaka_skill_filesystem::{SkillFilesystemConfig, SkillFilesystemPlugin};
use karaka_startup::KarakaStartupPlugin;
use karaka_system_prompt::{SystemPromptConfig, SystemPromptPlugin};
use karaka_token_meter::TokenMeterPlugin;
use karaka_tool_ask_user::{AskUserConfig, AskUserPlugin};
use karaka_tool_skill::ToolSkillPlugin;
use karaka_tool_todo::TodoToolPlugin;
use karaka_tool_web::ToolWebPlugin;
use karaka_tool_working_directory::WorkingDirectoryToolPlugin;
use karaka_tools::{
    PreExecuteFuture, PreExecuteListener, PreExecuteNext, PreToolDecision, ToolExecution,
    ToolRegistry, ToolsPlugin,
};
use karaka_transport_http::TransportHttpPlugin;
use karaka_user_approval::{ApprovalConfig, ApprovalPlugin, ApprovalPolicy, ApprovalService};
use karaka_user_questions::{UserQuestions, UserQuestionsPlugin};
use karaka_web::WebPlugin;
use karaka_web_search_deepseek::WebSearchDeepSeekPlugin;
use karaka_webserver::{WebServerConfig, WebServerPlugin};
use karaka_working_directory::WorkingDirectoryPlugin;

use crate::config::Config;
use crate::current_time::CurrentTimePlugin;
use crate::plugins::Row;

/// dsh's name for an effort level, as its adapters write `reasoningEffort`.
fn effort_name(effort: Effort) -> &'static str {
    match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}
use crate::questions::{Lines, TerminalAnswerer, TerminalApprover};

/// The session a chat runs in, unless `KARAKA_SESSION` names another.
const SESSION: &str = "chat";

/// How much of a tool's result its line shows.
const SHORT_RESULT: usize = 80;

/// The plugins `chat` and `ask` both run: the model provider, the system
/// prompt, the tools and sessions, the sessions' projections, the host's
/// files and each session's working directory with its tool, the todo
/// tool, web search with the `web_search` tool, the user-questions service
/// with the `ask_user_question` tool, the skills with the `skill` tool,
/// the agent loop, and the retry plugin, which retries a failed request as
/// the provider's policy says before the turn gives up.
///
/// `chat` says the plugins are for `karaka chat`, which has the
/// `current_time` tool, and watches the skill roots for changes, as dsh
/// watches them by default: a chat's next step sees a skill added
/// meanwhile. A single question has no next step to see one.
///
/// The global plugins from `KARAKA_PLUGINS` follow (`plugins.rs`): the
/// MCP servers every session sees, each waiting for its first connection,
/// with the port a preset's `mcp-client` rows use; the sessions' owners;
/// the server auth with its credentials, read from the environment; the
/// application catalog, empty without a row; and each application
/// endpoint, waiting for its first connection, so its catalog has settled
/// before the presets' policies read it.
///
/// With `KARAKA_PRESETS`, the agent preset registry goes last, so every
/// tool a preset's policy names is registered before it is set up. The
/// presets then own skill discovery: the global `skill-filesystem` isn't
/// mounted, and a preset gives its agents skills with a `skill-filesystem`
/// row, as dsh's web bundle disables the host row when presets own local
/// discovery (`bundle/web-app/cordis.patch.yml`).
///
/// Every command keeps its sessions in `KARAKA_SESSIONS`, or in Postgres
/// with a `session-postgres` row, when one is configured. The [`Storage`]
/// returned says which.
///
/// # Errors
///
/// A presets or plugins file that doesn't read or fit, or both stores
/// asked for.
pub fn loop_plugins(
    mut config: Config,
    approvals: &Approvals,
    mode: Mode,
) -> Result<(Vec<Box<dyn DynPlugin>>, Storage), String> {
    let chat = mode == Mode::Chat;
    let watch_skills = chat;
    let presets = match (&config.presets, &config.patched) {
        (Some(path), _) => Some(crate::presets::load(
            path,
            config.preset.as_deref(),
            watch_skills,
        )?),
        (None, Some(patched)) if !patched.presets.is_empty() => Some(crate::presets::from_rows(
            &patched.presets,
            &patched.file,
            &patched.base,
            patched.default_preset.as_deref(),
            watch_skills,
        )?),
        (None, _) => None,
    };
    let mut global = std::mem::take(&mut config.global);
    if let (Some((_, at)), Some(sessions)) = (&global.postgres, &config.sessions) {
        return Err(format!(
            "{at}: keeps the sessions in Postgres, so KARAKA_SESSIONS ({}) must not be set too",
            sessions.display()
        ));
    }
    // Every command stores its sessions when a store is configured; `ask`
    // stores its one run, as dsh's headless runner does.
    let storage = match (&mode, &config.sessions, &global.postgres) {
        (_, Some(_), _) => Storage::Jsonl,
        (_, None, Some(_)) => Storage::Postgres,
        (_, None, None) => Storage::Memory,
    };
    let persist = storage != Storage::Memory;
    // An application tool needs an explicit allow from a preset's
    // tool-policy (`karaka-mcp-application`'s policies), so without presets
    // an endpoint would offer nothing.
    if presets.is_none()
        && let (Some(path), Some(endpoint)) = (&config.plugins, global.applications.first())
    {
        return Err(format!(
            "KARAKA_PLUGINS ({}): the mcp-application row for \"{}\" needs KARAKA_PRESETS: its tools reach only sessions whose preset's tool-policy allows them",
            path.display(),
            endpoint.server_name
        ));
    }
    // The model an agent uses until a chat selects another. (dsh: the
    // `agent-default-model` row.)
    let default_model = ModelSelection {
        provider: config.provider.route().to_owned(),
        model: config.model.clone(),
        reasoning_effort: config.effort.map(|effort| effort_name(effort).to_owned()),
    };
    let mut loop_config = LoopConfig::new(config.provider.route(), config.model);
    loop_config.max_tokens = config.max_tokens;
    loop_config.effort = config.effort;

    // `KARAKA_SYSTEM` is the deployment's persona: after the identity line,
    // before anything else.
    let mut prompt = SystemPromptConfig {
        persona_prefix: config.system.unwrap_or_default(),
        ..SystemPromptConfig::default()
    };
    // With a patch file, its `system-prompt` row.
    if let Some(row) = config
        .patched
        .as_ref()
        .map(|patched| &patched.system_prompt)
    {
        if let Some(prefix) = &row.persona_prefix {
            prompt.persona_prefix = prefix.clone();
        }
        if let Some(on) = row.include_harness_identity {
            prompt.include_harness_identity = on;
        }
        if let Some(on) = row.include_runtime_context {
            prompt.include_runtime_context = on;
        }
    }
    // DeepSeek's request extensions, as dsh's base bundle mounts
    // `deepseek-llm-api-extensions` and `session-log-deepseek`
    // (`bundle/base/cordis.patch.yml:37-44`): the registry, which the
    // DeepSeek profile sends with every request, and the session log's
    // upload, which needs it.
    let extensions = std::mem::take(&mut global.deepseek_extensions)
        .mounted()
        .is_some();
    let session_log = std::mem::take(&mut global.session_log).mounted();
    let mut plugins: Vec<Box<dyn DynPlugin>> = crate::config::model_plugins(
        config.provider,
        config.more_providers,
        &config.missing_credentials,
        extensions,
    );
    if extensions {
        plugins.push(Box::new(
            DeepSeekLlmApiExtensionsPlugin::new()
                .on_log(Arc::new(|line: &str| eprintln!("karaka: {line}"))),
        ));
        if let Some(log) = session_log {
            plugins.push(Box::new(
                SessionLogDeepSeekPlugin::new(log)
                    .on_log(Arc::new(|line: &str| eprintln!("karaka: {line}"))),
            ));
        }
    }
    plugins.push(Box::new(SystemPromptPlugin::new(prompt)));
    plugins.push(Box::new(ToolsPlugin));
    plugins.push(Box::new(SessionsPlugin));
    plugins.push(Box::new(SessionProjectionsPlugin));
    // The sessions' reads, live and stored, for every command, as dsh's
    // base bundle mounts `session-query-sqlite`
    // (`bundle/base/cordis.patch.yml:157-161`): search off, SQLite never
    // opened. `application-http` reads the chats it serves through it.
    if let Some(query) = std::mem::take(&mut global.session_query).mounted() {
        let plugin = if persist {
            SessionQueryPlugin::with_persistence()
        } else {
            SessionQueryPlugin::new()
        };
        plugins.push(Box::new(plugin.config(query)));
    }
    // The token meter, on the host plane for every command, as dsh's base
    // bundle mounts it (`bundle/base/cordis.patch.yml`): its three units
    // serve every session's usage and context pressure, and compaction
    // reads its measurements.
    plugins.push(Box::new(TokenMeterPlugin));
    // The photos in chats, for every command: `ask` and `chat` may carry on
    // a chat that has some. With an `attachment-s3` row they have a lasting
    // copy too.
    let backup = global
        .attachment_store
        .take()
        .map(|store| Box::new(AttachmentS3Plugin::new(store)) as Box<dyn DynPlugin>);
    let photo_store = backup.is_some();
    plugins.extend(attachment_plugins(
        std::mem::take(&mut global.attachments),
        backup,
    ));
    // A chat's sessions kept as JSONL files under `KARAKA_SESSIONS`, or in
    // Postgres. Early in the list, so what requires the persistence port,
    // the authority among them, starts in its place, and the application
    // endpoints still settle before the presets.
    match (storage, &config.sessions, global.postgres.take()) {
        (Storage::Jsonl, Some(root), _) => {
            let mut jsonl = JsonlConfig::new(root.clone());
            // A patch file's `sessions` row, as Karaka's profile writes it,
            // keeps raw lines.
            if config
                .patched
                .as_ref()
                .is_some_and(|patched| patched.raw_sessions)
            {
                jsonl = jsonl.with_compression(karaka_session_jsonl::Compression::None);
            }
            plugins.push(Box::new(JsonlPlugin::new(jsonl)));
            plugins.push(Box::new(DurableSessionsPlugin));
        }
        (Storage::Postgres, _, Some((postgres, _))) => {
            plugins.push(Box::new(
                PostgresSessionsPlugin::new(postgres)
                    .on_log(Arc::new(|line: &str| eprintln!("karaka: {line}"))),
            ));
            plugins.push(Box::new(DurableSessionsPlugin));
        }
        _ => {}
    }
    // The host's files, relative paths from the process's directory.
    plugins.push(Box::new(LocalFsPlugin::default()));
    // Each session's working directory, shown to the model as runtime
    // context: the session's project, or the process's directory.
    plugins.push(Box::new(WorkingDirectoryPlugin::default()));
    // The model's tool for reading and changing it.
    plugins.push(Box::new(WorkingDirectoryToolPlugin));
    // The model's task list, as dsh's base bundle mounts `tool-todo`
    // (`bundle/base/cordis.patch.yml:437-440`), or as its row says.
    if let Some(todo) = std::mem::take(&mut global.todo).mounted() {
        plugins.push(Box::new(TodoToolPlugin::new(todo.0)));
    }
    // The service questions go through, for every agent.
    plugins.push(Box::new(UserQuestionsPlugin));
    // Approvals, which a tool call may need before it runs, under the
    // policy dsh's approval row sets (`bundle/base/cordis.patch.yml`'s
    // `approval` row), or `--approval-policy`, which stands in for it: one
    // of the two, never both.
    let policy = match (&global.approval, approvals.policy) {
        (Some((_, row)), None) => row.policy,
        (None, policy) => policy.unwrap_or_default(),
        (Some((at, _)), Some(_)) => {
            return Err(format!(
                "{at}: sets the approval policy, so --approval-policy can't; drop one"
            ));
        }
    };
    plugins.push(Box::new(ApprovalPlugin::new(ApprovalConfig { policy })));
    // The question tool. dsh's base bundle and Karaka's profile mount it
    // nowhere; dsh's web-app presets carry it, with no config, as a row of
    // each preset (`bundle/web-app/presets/standard.patch.yml:110-111`).
    // So with a presets file only a preset's `tool-ask-user` row mounts it,
    // for that preset's agents; without one, every session is as dsh's
    // standard preset's, and gets the blocking legacy tool.
    if presets.is_none() {
        plugins.push(Box::new(AskUserPlugin::new(AskUserConfig::default())));
    }
    // Skills, found on disk under dsh's default roots: the project's
    // `.dsh/skills` and `.agents/skills`, then `~/.dsh/skills` and
    // `~/.agents/skills`, as dsh's base bundle mounts `skill-filesystem`
    // with no config (`bundle/base/cordis.patch.yml`). `DSH_HOME`,
    // `DSH_AGENTS_HOME` and `DSH_BUNDLED_SKILL_DIR` move the homes, and add
    // a bundled root. The model loads one with the `skill` tool, from the
    // catalog each step is given, or a person with `/name` in a message.
    plugins.push(Box::new(SkillsPlugin::default()));
    if presets.is_none() {
        plugins.push(Box::new(SkillFilesystemPlugin::new(
            SkillFilesystemConfig {
                watch: watch_skills,
                ..SkillFilesystemConfig::default()
            },
        )));
    }
    plugins.push(Box::new(ToolSkillPlugin::default()));
    plugins.push(Box::new(AgentLoopPlugin::new(loop_config)));
    plugins.push(Box::new(RetryPlugin::new()));
    // Compaction, as dsh's base bundle mounts `compaction-basic`
    // (`bundle/base/cordis.patch.yml:351`): with dsh's defaults, or the
    // `KARAKA_PLUGINS` row's config, and off when that row is disabled. It
    // compacts before a step under pressure and on a context overflow, and
    // says so on stderr, with its warnings.
    // The model-free pruner it runs first, as the base bundle mounts
    // `tool-result-pruner` beside it (`cordis.patch.yml:424-429`).
    let pruner = std::mem::take(&mut global.pruner).mounted();
    let pruned = pruner.is_some();
    if let Some(config) = pruner {
        plugins.push(Box::new(ToolResultPrunerPlugin::new(config)));
    }
    if let Some(config) = std::mem::take(&mut global.compaction).mounted() {
        plugins.push(Box::new(CompactionHooksPlugin));
        let compaction = CompactionBasicPlugin::new(config).on_log(Arc::new(
            |_level: CompactionLevel, line: &str| eprintln!("karaka: {line}"),
        ));
        plugins.push(Box::new(if pruned {
            compaction.with_tool_result_pruner()
        } else {
            compaction
        }));
    }
    if chat {
        plugins.push(Box::new(CurrentTimePlugin));
    }
    // MCP servers: the global ones every session sees, and the port a
    // preset's `mcp-client` rows start theirs through. Their failures are
    // told on stderr, as the loop's warnings would be logged.
    let log: Log = Arc::new(|level, line| {
        if level != Level::Info {
            eprintln!("karaka: {line}");
        }
    });
    plugins.push(Box::new(global.mcp_servers.into_iter().fold(
        McpClientsPlugin::new().on_log(Arc::clone(&log)),
        McpClientsPlugin::server,
    )));
    // Karaka's application authority: who owns each session.
    // `KARAKA_APPLICATION_ID` and the rest admit the owner of the one this
    // process opens (`admit`). A chat kept in `KARAKA_SESSIONS` has durable
    // storage, so its chats are acknowledged and restored through it.
    plugins.push(Box::new(if persist {
        KarakaIdentityPlugin::with_persistence()
    } else {
        KarakaIdentityPlugin::new()
    }));
    let serving = matches!(mode, Mode::Serve(_));
    let run_policy = global.run_policy.take();
    let assessment = global.assessment_events.take();
    let delegated = global.delegated_access.take();
    // The delegated application's MCP servers, whose tools carry its grant.
    let delegated_servers: Vec<String> = delegated.as_ref().map_or_else(Vec::new, |config| {
        global
            .applications
            .iter()
            .filter(|endpoint| endpoint.application_id == config.application_id)
            .map(|endpoint| endpoint.server_name.clone())
            .collect()
    });
    // An application with public keys calls the chat API with `chats`
    // tokens, so server-auth verifies them through the service tokens.
    let keyed = !global.service_tokens.applications.is_empty();
    // Karaka's service tokens: what the run policy and admission sign, and
    // what the assessment worker's route, the probe, the health check and
    // the chat API verify, from server-auth's keys.
    let tokens =
        keyed || run_policy.is_some() || (serving && (assessment.is_some() || delegated.is_some()));
    let web_search = std::mem::take(&mut global.web_search_deepseek).mounted();
    // DeepSeek search resolves its key through the credentials, as dsh's
    // does with the `credentials` row its base bundle always mounts. The
    // photo store's access keys come from there too.
    if global.server_auth.is_some() || tokens || web_search.is_some() || photo_store {
        plugins.push(Box::new(CredentialsPlugin::with(
            crate::launch::credentials(),
        )));
    }
    if tokens {
        plugins.push(Box::new(ServiceCredentialsPlugin::tokens(std::mem::take(
            &mut global.service_tokens,
        ))));
    }
    if let Some(auth) = global.server_auth {
        plugins.push(Box::new(if keyed {
            ServerAuthPlugin::bearer_and_tokens(
                auth,
                Arc::new(|line: &str| eprintln!("karaka: {line}")),
            )
        } else {
            ServerAuthPlugin::bearer(auth)
        }));
    }
    // Web search, as dsh's base bundle mounts `web`, `web-search-deepseek`
    // and `tool-web` (`bundle/base/cordis.patch.yml:454-490`), or as their
    // rows say. Before the presets, so a tool policy may name `web_search`.
    // Without rows, `web` has no fetch provider and `tool-web` no
    // `web_fetch`: neither is ported (`plugins.rs`).
    if let Some(web) = std::mem::take(&mut global.web).mounted() {
        plugins.push(Box::new(WebPlugin::new(web.0)));
    }
    if let Some(config) = web_search {
        plugins.push(Box::new(
            WebSearchDeepSeekPlugin::new(config).with_credentials(),
        ));
    }
    if let Some(tool) = std::mem::take(&mut global.tool_web).mounted() {
        plugins.push(Box::new(ToolWebPlugin::new(tool.0)));
    }
    // Play This Life's assessment events: the save's push always; the
    // routes and the doorbell under `serve`.
    if let Some(events) = assessment {
        let plugin = AssessmentEventsPlugin::new(events)
            .on_log(Arc::new(|line: &str| eprintln!("karaka: {line}")));
        plugins.push(Box::new(if serving { plugin.serving() } else { plugin }));
    }
    // The application catalog a preset's tool policy splits its lists by.
    // (Karaka: the `application-catalog` row.)
    plugins.push(Box::new(ApplicationCatalogPlugin::new(global.catalog)));
    for endpoint in global.applications {
        plugins.push(Box::new(
            McpApplicationPlugin::new(endpoint).on_log(Arc::clone(&log)),
        ));
    }
    let has_presets = presets.is_some();
    if let Some(presets) = presets {
        plugins.push(Box::new(presets));
    }
    if let Mode::Serve(listen) = mode {
        plugins.push(Box::new(
            WebServerPlugin::new(listen).on_log(Arc::new(|line: &str| eprintln!("karaka: {line}"))),
        ));
        // The ingress admits requests only once every plugin has started.
        plugins.push(Box::new(KarakaStartupPlugin));
        if let Some(auth) = global.browser_auth {
            plugins.push(Box::new(BrowserAuthPlugin::new(auth)));
        }
        if let Some(transport) = global.transport {
            if !persist {
                return Err(format!(
                    "{}: the application-http row needs KARAKA_SESSIONS or a session-postgres row: a chat is acknowledged once it is stored",
                    global.at
                ));
            }
            plugins.push(Box::new(AgentDefaultModelPlugin::new(default_model)));
            plugins.push(Box::new(TransportHttpPlugin::new(transport, has_presets)?));
        }
        // Play This Life's delegated access: admission before each
        // browser create or prompt, its grant kept for the tool calls.
        if let Some(config) = delegated {
            plugins.push(Box::new(
                DelegatedAccessPlugin::new(config)
                    .tool_servers(delegated_servers)
                    .on_log(Arc::new(|line: &str| eprintln!("karaka: {line}"))),
            ));
        }
    }
    // Last, so its clock pause is the outermost answerer: its
    // `answerer_first` comes after every other plugin's, delegated
    // access's included, as Play This Life's row comes after that one.
    if let Some(policy) = run_policy {
        plugins.push(Box::new(
            RunPolicyPlugin::new(policy).on_log(Arc::new(|line: &str| eprintln!("karaka: {line}"))),
        ));
    }
    Ok((plugins, storage))
}

/// The photos in chats, kept in a folder as dsh's base bundle mounts
/// `attachment-local` (`bundle/base/cordis.patch.yml:143-147`), or as its
/// row says. With `backup`, the plugin that provides a lasting store, they
/// are copied there.
fn attachment_plugins(
    local: Row<AttachmentLocalConfig>,
    backup: Option<Box<dyn DynPlugin>>,
) -> Vec<Box<dyn DynPlugin>> {
    let Some(config) = local.mounted() else {
        return Vec::new();
    };
    let home = karaka_launch_environment::resolve_dsh_home(None, &|name| std::env::var(name).ok());
    let folder = std::path::Path::new(&home).join("attachments/v1");
    let photos = AttachmentLocalPlugin::new(config, folder)
        .on_log(Arc::new(|line: &str| eprintln!("karaka: {line}")));
    match backup {
        None => vec![Box::new(photos)],
        Some(backup) => vec![backup, Box::new(photos.with_backup())],
    }
}

/// Where the plugins keep the sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// Nowhere: they live in memory.
    Memory,
    /// As JSONL files under `KARAKA_SESSIONS`.
    Jsonl,
    /// In Postgres, from a `session-postgres` row.
    Postgres,
}

impl Storage {
    /// Whether the runtime has [`DurableSessions`].
    pub fn durable(self) -> bool {
        self != Self::Memory
    }

    /// Writes every stored chat and gives up its write ownership, then,
    /// for Postgres, closes the store, which hands the store's lock to a
    /// runtime waiting for it. (Play This Life's plugin does that last
    /// part when the runtime disposes it.)
    pub async fn close(self, runtime: &Runtime) -> Result<(), String> {
        if self.durable() {
            runtime
                .get::<DurableSessions>()
                .close()
                .await
                .map_err(|error| error.to_string())?;
        }
        if self == Self::Postgres {
            runtime
                .get::<PostgresSessionPersistence>()
                .close()
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

/// Which command the plugins are for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `karaka ask`: one question, nothing watched; stored as one run when
    /// a store is configured.
    Ask,
    /// `karaka chat`: a conversation, its skills watched.
    Chat,
    /// `karaka serve`: the webserver on this address, and the
    /// application routes when the plugins file has their row.
    Serve(WebServerConfig),
}

/// What the command line says: approvals, and the preset to run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub approvals: Approvals,
    /// `--preset`: the preset the session runs, selected before its first
    /// turn.
    pub preset: Option<String>,
    /// `--session-id`: the stored session `ask` carries on, exactly as
    /// given. (dsh headless: `--session-id`.)
    pub session_id: Option<String>,
    /// `--patch`: a dsh patch file over the built-in rows (`patch.rs`), in
    /// place of `KARAKA_PLUGINS` and `KARAKA_PRESETS`.
    pub patch: Option<std::path::PathBuf>,
}

/// Makes the session `id` run `preset`, if one was asked for, through the
/// registry's `select`: only while the session is blank.
///
/// # Errors
///
/// `--preset` without `KARAKA_PRESETS`, or the registry's refusal, in dsh's
/// words.
pub fn select_preset(
    runtime: &Runtime,
    id: &SessionId,
    preset: Option<&str>,
) -> Result<(), String> {
    let Some(preset) = preset else {
        return Ok(());
    };
    if !runtime.plugins().contains(&"agent-preset-registry") {
        return Err(format!(
            "--preset {preset} needs KARAKA_PRESETS: without it there are no presets"
        ));
    }
    let session = runtime
        .get::<SessionStore>()
        .get(id)
        .ok_or("the session wasn't started")?;
    runtime
        .get::<AgentPresets>()
        .select(&session, preset)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Admits `owner` to the session `id` through Karaka's authority, before
/// the session's agent opens, which is when an application endpoint offers
/// the agent its tools. (Karaka: `transport-http`'s create path, under
/// `withChatLock`.)
///
/// A session already stored is restored to `owner`: the operator who set
/// the variables is trusted, where the ingress trusts the application's
/// verified access. Otherwise the chat is reserved, its session made as the
/// loop or the durable store makes it, and bound; with durable storage it
/// is then acknowledged once flushed.
///
/// # Errors
///
/// The authority's refusal, in Karaka's words, or the durable store's.
pub async fn admit(
    runtime: &Runtime,
    id: &SessionId,
    owner: &ApplicationOwner,
    durable: Option<&DurableSessions>,
    cwd: Option<String>,
) -> Result<(), String> {
    let identity = runtime.get::<KarakaIdentity>();
    let refused = |error: IdentityError| format!("the session's owner: {error}");
    identity
        .with_chat_lock(id, async {
            if let Some(durable) = durable {
                let stored = durable
                    .persistence()
                    .stat(id)
                    .await
                    .map_err(|error| error.to_string())?;
                if stored.is_some() {
                    identity.restore(id, owner).await.map_err(refused)?;
                    return Ok(());
                }
            }
            if identity.reserve(id, owner).await.map_err(refused)? == Reservation::Existing {
                return Ok(());
            }
            let session = match durable {
                Some(durable) => durable
                    .open(id.clone(), cwd)
                    .await
                    .map_err(|error| error.to_string())?,
                // As the loop's `open` makes it, named for its preset.
                None => match runtime.get::<AgentComposition>().composer() {
                    Some(composer) => runtime
                        .get::<SessionStore>()
                        .open_or_create_with(id.clone(), |header| composer.prepare(header)),
                    None => runtime.get::<SessionStore>().open_or_create(id.clone()),
                },
            };
            identity.bind(&session, owner).await.map_err(refused)?;
            if durable.is_some() {
                identity
                    .mark_ready(&session, owner)
                    .await
                    .map_err(refused)?;
            }
            Ok(())
        })
        .await
        .map_err(refused)?
}

/// What the command line says about approvals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approvals {
    /// `--approval-policy`, when given; else the approval row's policy,
    /// else `ask`.
    pub policy: Option<ApprovalPolicy>,
    /// `--ask-before`: the tools that need the user's approval each time.
    pub ask_before: Vec<String>,
}

/// Puts the model's questions, and the approvals its tool calls need, to
/// the user on the terminal: written to stderr, answered from `lines`.
/// The tools `approvals` names ask before each call.
pub fn answer_on_the_terminal(runtime: &Runtime, lines: &Arc<Lines>, approvals: &Approvals) {
    let answerer = TerminalAnswerer::new(Arc::clone(lines), Box::new(io::stderr()));
    // For the runtime's life.
    let _ = runtime
        .get::<UserQuestions>()
        .answerer(None, Arc::new(answerer));
    let approver = TerminalApprover::new(Arc::clone(lines), Box::new(io::stderr()));
    let _ = runtime
        .get::<ApprovalService>()
        .answerer(None, Arc::new(approver));
    if !approvals.ask_before.is_empty() {
        let _ = runtime.get::<ToolRegistry>().on_pre_execute(
            None,
            Arc::new(AskBefore {
                tools: approvals.ask_before.clone(),
            }),
        );
    }
}

/// Asks before each call to one of `tools`. (`--ask-before`.)
struct AskBefore {
    tools: Vec<String>,
}

impl PreExecuteListener for AskBefore {
    fn decide<'a>(
        &'a self,
        call: &'a ToolExecution,
        next: PreExecuteNext<'a>,
    ) -> PreExecuteFuture<'a> {
        if !self.tools.contains(&call.name) {
            return next.run();
        }
        let reason = format!("karaka was started with --ask-before {}", call.name);
        Box::pin(async move {
            Ok(PreToolDecision::Ask {
                reason: Some(reason),
                display_reason: None,
            })
        })
    }
}

/// Runs the chat until stdin ends.
pub async fn chat(config: Config, options: Options) -> Result<(), String> {
    let Options {
        approvals, preset, ..
    } = options;
    let id = SessionId::new(config.session.as_deref().unwrap_or(SESSION));
    let owner = config.owner.clone();
    // With `KARAKA_SESSIONS` or a session-postgres row, the plugins keep
    // the sessions durable.
    let (plugins, storage) = loop_plugins(config, &approvals, Mode::Chat)?;
    let runtime = Runtime::start(plugins)
        .await
        .map_err(|error| error.to_string())?;
    // stdin's one reader, shared by the chat's messages and the model's
    // questions (see `questions.rs`).
    let lines = Arc::new(Lines::new(BufReader::new(io::stdin())));
    answer_on_the_terminal(&runtime, &lines, &approvals);

    // A stored session is resumed, and repaired if a crash left a turn
    // open, before the agent sees it. Its owner, if one is set, is admitted
    // first.
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|dir| dir.to_str().map(str::to_owned));
    let durable = storage.durable().then(|| runtime.get::<DurableSessions>());
    if let Some(owner) = &owner {
        admit(&runtime, &id, owner, durable.as_deref(), cwd.clone()).await?;
    }
    if let Some(durable) = durable {
        durable
            .open(id.clone(), cwd)
            .await
            .map_err(|error| error.to_string())?;
    }
    let result = converse(&runtime, &id, &lines, preset.as_deref()).await;
    // Whatever happened, what the chat said is written before it exits.
    storage.close(&runtime).await?;
    result
}

/// Reads lines and answers them until stdin ends.
async fn converse(
    runtime: &Runtime,
    id: &SessionId,
    lines: &Lines,
    preset: Option<&str>,
) -> Result<(), String> {
    let store = runtime.get::<SessionStore>();
    let agent = runtime
        .get::<dyn Agents>()
        .open(id.clone())
        .map_err(|error| error.to_string())?;
    select_preset(runtime, id, preset)?;
    // Opening the agent started the session, so it is there to read.
    let session = store.get(id).ok_or("the chat's session wasn't started")?;

    let interactive = io::stdin().is_terminal();
    if interactive {
        if !session.is_empty() {
            eprintln!("Carrying on session \"{id}\".");
        }
        eprintln!("Type a message and press Enter. Ctrl-D ends the chat.");
    }
    loop {
        if interactive {
            eprint!("> ");
        }
        // Read only now, with the agent idle: during a turn, the lines are a
        // question's to read.
        let Some(line) = lines
            .next()
            .await
            .map_err(|error| format!("couldn't read the message: {error}"))?
        else {
            return Ok(());
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // The turn's events start here. The message is named after this
        // seq, as the loop names its own messages.
        let start = Seq(session.len() as u64);
        let message = UserMessage::text(format!("user-{start}"), UserSource::user(), line);
        agent
            .followup(message)
            .map_err(|error| format!("couldn't send the message: {error}"))?;
        agent.when_idle().await;
        // The turn is durable before its answer shows. Without storage,
        // there is nothing to wait for.
        store
            .flush(id)
            .await
            .map_err(|error| format!("couldn't store the turn: {error}"))?;
        print_turn(&session.events_since(start))
            .map_err(|error| format!("couldn't write the answer: {error}"))?;
    }
}

/// Prints one turn: a line per tool call, then the model's last text on
/// stdout, and how the turn ended on stderr if it didn't complete.
fn print_turn(events: &[Entry]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let mut names = HashMap::new();
    let mut answer = String::new();
    for entry in events {
        match &entry.event {
            SessionEvent::ToolCall(call) => {
                names.insert(call.call_id.clone(), call.name.clone());
            }
            SessionEvent::ToolResult { data, .. } => {
                let result = data.message.to_model();
                let name = names.get(&result.call_id).map_or("a tool", String::as_str);
                let verb = if result.is_error { "failed" } else { "gave" };
                writeln!(stdout, "[{name} {verb}: {}]", short(&result.content))?;
            }
            SessionEvent::AssistantMessage { data, .. } => {
                let text: String = data
                    .message
                    .blocks()
                    .iter()
                    .filter_map(|block| match block {
                        Block::Text(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if !text.trim().is_empty() {
                    answer = text;
                }
            }
            SessionEvent::TurnEnd(end) => match &end.reason {
                TurnEndReason::Completed => {}
                TurnEndReason::MaxTokens => eprintln!("(the answer reached the token limit)"),
                TurnEndReason::Aborted(_) => eprintln!("(the turn was cancelled)"),
                TurnEndReason::Error(failure) => {
                    eprintln!("karaka: {} ({})", failure.message, failure.code);
                }
                other => eprintln!("(the turn ended: {other:?})"),
            },
            _ => {}
        }
    }
    if !answer.is_empty() {
        writeln!(stdout, "{answer}")?;
    }
    stdout.flush()
}

/// The first line of `text`, cut to [`SHORT_RESULT`] characters.
fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() <= SHORT_RESULT && line.len() == text.len() {
        return line.to_owned();
    }
    let cut: String = line.chars().take(SHORT_RESULT).collect();
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use karaka_attachment::{
        AttachmentBackup, AttachmentError, AttachmentErrorKind, AttachmentFuture, ImageMediaType,
        SaveImage,
    };
    use karaka_attachment_local::AttachmentLocalConfig;
    use karaka_kernel::{BoxError, DynPlugin, Plugin, PluginContext, PortId, Runtime};
    use karaka_model::{ModelRegistry, ModelsPlugin};

    use super::{attachment_plugins, short};
    use crate::plugins::Row;

    /// A lasting store in memory, as the `attachment-s3` row's plugin
    /// provides one.
    #[derive(Clone, Default)]
    struct Lasting(Arc<Mutex<HashMap<String, Vec<u8>>>>);

    impl AttachmentBackup for Lasting {
        fn put<'a>(
            &'a self,
            key: &'a str,
            _: ImageMediaType,
            data: &'a [u8],
        ) -> AttachmentFuture<'a, ()> {
            self.0.lock().unwrap().insert(key.into(), data.into());
            Box::pin(async { Ok(()) })
        }

        fn get<'a>(&'a self, key: &'a str, _: u64) -> AttachmentFuture<'a, Vec<u8>> {
            let found = self.0.lock().unwrap().get(key).cloned();
            Box::pin(async {
                found.ok_or(AttachmentError::new(AttachmentErrorKind::NotFound, "gone"))
            })
        }
    }

    impl Plugin for Lasting {
        fn name(&self) -> &str {
            "lasting"
        }

        fn provides(&self) -> Vec<PortId> {
            vec![PortId::of::<dyn AttachmentBackup>()]
        }

        async fn setup(&self, ctx: &mut PluginContext<'_>) -> Result<(), BoxError> {
            ctx.provide::<dyn AttachmentBackup>(Arc::new(self.clone()));
            Ok(())
        }
    }

    #[tokio::test]
    async fn photos_are_copied_to_the_lasting_store_when_there_is_one() {
        let folder = std::env::temp_dir().join(format!("karaka-photos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let row = || {
            Row::Configured(AttachmentLocalConfig {
                path: Some(folder.clone()),
                ..AttachmentLocalConfig::default()
            })
        };
        let start = |plugins: Vec<Box<dyn DynPlugin>>| async {
            let mut all: Vec<Box<dyn DynPlugin>> = vec![Box::new(ModelsPlugin)];
            all.extend(plugins);
            let runtime = Runtime::start(all).await.unwrap();
            runtime.get::<ModelRegistry>().attachments()
        };
        assert!(attachment_plugins(Row::Disabled, None).is_empty());
        assert!(start(attachment_plugins(row(), None)).await.is_some());

        let lasting = Lasting::default();
        let backup: Box<dyn DynPlugin> = Box::new(lasting.clone());
        let photos = start(attachment_plugins(row(), Some(backup))).await;
        let photos = photos.unwrap();
        let png = include_bytes!("../../karaka-attachment-local/tests/samples/3x2.png");
        let image = SaveImage {
            media_type: ImageMediaType::Png,
            data: png.as_slice().into(),
            name: None,
        };
        let reference = photos.save("chat", image).await.unwrap();
        for _ in 0..500 {
            if !lasting.0.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        std::fs::remove_dir_all(&folder).unwrap();
        let read = photos.read("chat", &reference).await.unwrap();
        assert_eq!(read.data, png);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_short_result_is_shown_whole() {
        assert_eq!(
            short("Sat, 21 Nov 2026 09:30:00 GMT"),
            "Sat, 21 Nov 2026 09:30:00 GMT"
        );
    }

    #[test]
    fn a_long_or_many_line_result_is_cut() {
        assert_eq!(short("first\nsecond"), "first…");
        let long = "x".repeat(100);
        assert_eq!(short(&long), format!("{}…", "x".repeat(80)));
    }
}
