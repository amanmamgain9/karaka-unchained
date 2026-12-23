//! `KARAKA_PLUGINS`: the global plugins, read from a YAML list of rows
//! shaped like a Cordis profile's, as Play This Life's
//! `karaka.cordis.yml` declares them:
//!
//! ```yaml
//! - id: application-catalog
//!   config:
//!     servers: [play_this_life]
//! - name: '@karaka-ai/server-auth'
//!   config:
//!     applications:
//!       - { id: play-this-life, chatCredential: PTL_CHAT, toolCredential: PTL_TOOLS }
//! - id: play-this-life-tools
//!   name: '@karaka-ai/mcp-application'
//!   config:
//!     applicationId: play-this-life
//!     serverName: play_this_life
//!     url: http://127.0.0.1:3002/api/karaka/tools
//!     allow: [mcp__play_this_life__readTasks]
//! ```
//!
//! A row's plugin is its `name`, or its `id` when it has none, as a
//! profile's rows patching a bundle's name theirs by `id`. A row with
//! `disabled: true` is skipped. The plugins, by short name or package:
//!
//! - `mcp-client` (`@deepseek-ai/dsh-mcp-client`): one MCP server every
//!   session sees, with dsh's config, as in a preset's row;
//! - `application-catalog` (`@karaka-ai/mcp-application/catalog`):
//!   `servers`, the application endpoints expected;
//! - `server-auth` (`@karaka-ai/server-auth`): the shared-bearer provider,
//!   `applications` with `id`, `chatCredential` and `toolCredential`, each
//!   credential an environment variable's name, read at every use; and the
//!   service tokens (`docs/service-tokens.md`): `karakaId`, with
//!   `signingKeyId` and `signingKeyCredential` (Karaka's PKCS #8 key, only
//!   ever by reference), and each application's `publicKeys`, a list of
//!   `{ kid, publicKey }` (SPKI PEM) or `{ kid, publicKeyCredential }`,
//!   read when the runtime starts. An application with `publicKeys` calls
//!   the chat API with `chats` tokens and gets `tools` tokens on its tool
//!   endpoint, so it has no `chatCredential` or `toolCredential`;
//! - `mcp-application` (`@karaka-ai/mcp-application`): one application's
//!   endpoint, with Karaka's config;
//! - `application-run-policy` (`@play-this-life/application-run-policy`):
//!   Play This Life's bounds on an application's sessions, and its usage
//!   delivery, with the plugin's config; each delivery attempt signs a
//!   fresh `usage` token with server-auth's signing key;
//! - `assessment-events` (`@play-this-life/assessment-events`): the save
//!   tool's push to its player's browsers, and under `serve`, the two
//!   event routes and the doorbell, with the plugin's config; the worker
//!   route takes an `assessment-work` token signed with one of its
//!   application's `publicKeys` in server-auth;
//! - `delegated-access` (`@play-this-life/delegated-access`): under
//!   `serve`, the browser's create and prompt admitted by the application
//!   first (`applicationId`, `admissionUrl`, `origins`), the
//!   application's probe and `/v1/health`; it needs browser-auth, application-http and
//!   server-auth's signing key;
//! - `attachment-application` (`@karaka-ai/attachment-application`): the
//!   photos of the delegated application's chats, under `serve`:
//!   `applicationId`, `url` (its image endpoint, `docs/service-tokens.md`,
//!   "Images"), `timeoutMs` (15000) and `limits` (`maxImageBytes`,
//!   `maxImageDimension`, `maxImagesPerMessage`, `maxImagesPerChat`,
//!   `maxChatImageBytes`). It needs that application's delegated-access
//!   row and its `publicKeys` in server-auth. Without it, a prompt with an
//!   image is refused;
//! - `session-postgres` (`session-persistence-postgres`, the row's id in
//!   Play This Life, or `@play-this-life/session-postgres`, the plugin's
//!   package): the sessions kept in Postgres, with the plugin's config, in
//!   place of `KARAKA_SESSIONS`;
//! - `compaction-basic` (`@deepseek-ai/dsh-compaction-basic`): dsh's
//!   compaction, with its config (`thresholdRatio`, `retainTokens` and the
//!   rest). It is mounted without a row, with dsh's defaults, as dsh's base
//!   bundle mounts it; a row configures it, and `disabled: true` turns it
//!   off;
//! - `tool-result-pruner` (`@deepseek-ai/dsh-compaction-tool-result-pruner`):
//!   dsh's model-free pruning of oversized tool results, which compaction
//!   runs first, with its config (`thresholdChars`, `headChars`,
//!   `tailChars`); mounted without a row the same way;
//! - `deepseek-llm-api-extensions`
//!   (`@deepseek-ai/dsh-deepseek-llm-api-extensions`): the registry of the
//!   top-level fields the DeepSeek profile sends, with no config;
//! - `session-log-deepseek` (`@deepseek-ai/dsh-session-log-deepseek`): the
//!   session's log, uploaded with each DeepSeek request, with its config
//!   (`enabled`, `maxBytes`). Both are mounted without a row, as dsh's base
//!   bundle mounts them; Karaka's own TypeScript profile turns the upload
//!   off with `enabled: false`;
//! - `session-query-sqlite` (`@deepseek-ai/dsh-session-query-sqlite`): the
//!   sessions' reads, live and stored, with its config (`path`, `openAt`
//!   and the rest). It is mounted without a row with dsh's base bundle's
//!   config, `path: ':memory:'` and `openAt: never`, which Karaka's
//!   TypeScript profile restates; `never` is the only `openAt` Karaka
//!   accepts until it has the SQLite search index. `application-http`
//!   needs it;
//! - `llm-deepseek` (`@deepseek-ai/dsh-llm-deepseek-api-key`): dsh's
//!   official DeepSeek route, with its config (`providers.rs`). With a
//!   provider row, the rows say where requests go, and `KARAKA_PROVIDER`
//!   and the binary's other routing variables are refused (`config.rs`);
//! - `llm-pi-ai` (`@deepseek-ai/dsh-llm-pi-ai`): a route per `providers`
//!   entry, beside the DeepSeek row's (`providers.rs`);
//! - `agent-default-model` (`@deepseek-ai/dsh-agent-default-model`): the
//!   route, model and effort a session uses when nothing picks another,
//!   with dsh's `provider`, `model` and `reasoningEffort`. Its route must
//!   be registered; with it, `KARAKA_MODEL` and `KARAKA_EFFORT` are
//!   refused (`config.rs`);
//! - `tool-todo` (`@deepseek-ai/dsh-tool-todo`): the model's task list,
//!   with dsh's one key, `allowParallelInProgress`, which its config
//!   requires. It is mounted without a row as dsh's base bundle mounts it,
//!   with `allowParallelInProgress: true`
//!   (`bundle/base/cordis.patch.yml:437-440`); `disabled: true` turns it
//!   off;
//! - `web` (`@deepseek-ai/dsh-web`): the web seam, with dsh's
//!   `searchProvider` and `fetchProvider`;
//! - `web-search-deepseek` (`@deepseek-ai/dsh-web-search-deepseek`):
//!   DeepSeek's search provider, `deepseek-official`, with dsh's config
//!   (`apiKey`, `apiKeyEnv`, `baseURL`, `model`, `apiVersion`, `maxTokens`,
//!   `maxUses`), its key resolved through the credentials at each search;
//! - `tool-web` (`@deepseek-ai/dsh-tool-web`): the model's `web_search`,
//!   with dsh's config (`search`, `fetch`, `searchMaxResults`,
//!   `searchMaxQueries`, `searchTimeoutMs`, and `fetchTimeoutMs` and
//!   `fetchMaxOutputChars`, read and checked only). `web_fetch` isn't
//!   ported, so `fetch` must be false.
//!
//!   The three are mounted without rows, as dsh's base bundle mounts them
//!   (`bundle/base/cordis.patch.yml:454-490`): `web` with `searchProvider:
//!   deepseek-official`, `web-search-deepseek` with `apiKeyEnv:
//!   DEEPSEEK_API_KEY`, and `tool-web` with `searchTimeoutMs: 60000`. Two
//!   departures, until `web-fetch-http` and `web_fetch` are ported: `web`
//!   has no `fetchProvider: http`, and `tool-web` has `fetch: false`. A row
//!   configures each, and `disabled: true` turns it off; the provider and
//!   the tool need `web`.
//!
//! Anything else, an unknown key included, fails the start with a message
//! that says where, and so do rows that don't fit together: an endpoint
//! without `server-auth`, or one its catalog doesn't list.

use std::path::Path;
use std::sync::Arc;

use karaka_application_run_policy::RunPolicyConfig;
use karaka_assessment_events::AssessmentEventsConfig;
use karaka_attachment_application::AttachmentApplicationConfig;
use karaka_browser_auth::{BrowserAuthConfig, BrowserAuthentication};
use karaka_compaction_basic::ResolvedConfig as CompactionConfig;
use karaka_compaction_tool_result_pruner::ResolvedConfig as PrunerConfig;
use karaka_credentials::EnvCredentials;
use karaka_delegated_access::DelegatedAccessConfig;
use karaka_mcp_application::{ApplicationCatalog, ApplicationConfig};
use karaka_mcp_client::McpServerConfig;
use karaka_server_auth::{BearerConfig, BearerServerAuth, ServerAuthConfig, ServiceTokenConfig};
use karaka_session_log_deepseek::SessionLogConfig;
use karaka_session_postgres::PostgresConfig;
use karaka_session_query::SessionQueryConfig;
use karaka_tool_todo::TodoConfig;
use karaka_tool_web::ToolWebConfig;
use karaka_user_approval::{ApprovalConfig, ApprovalPolicy};
use karaka_web::WebConfig;
use karaka_web_search_deepseek::{DEEPSEEK_PROVIDER_ID, DeepSeekSearchConfig};

use crate::providers::ProviderRow;
use karaka_transport_http::{BrowserConfig, TransportConfig, normalize_base};
use serde_json::{Map, Value};
use yaml_rust2::YamlLoader;

use crate::presets::{boolean, json, object, string, strings};

/// A plugin dsh's base bundle mounts, as the file has it.
#[derive(Debug, Default)]
pub enum Row<T> {
    /// No row: dsh's defaults.
    #[default]
    Default,
    /// A row, with its checked config.
    Configured(T),
    /// A row with `disabled: true`.
    Disabled,
}

impl<T: Default> Row<T> {
    /// The config to mount with, or `None` when the row turns it off.
    pub fn mounted(self) -> Option<T> {
        match self {
            Self::Default => Some(T::default()),
            Self::Configured(config) => Some(config),
            Self::Disabled => None,
        }
    }
}

/// The `tool-todo` row's config. Without a row, dsh's base bundle's:
/// several todos may be in progress at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TodoRow(pub TodoConfig);

impl Default for TodoRow {
    fn default() -> Self {
        Self(TodoConfig {
            allow_parallel_in_progress: true,
        })
    }
}

/// The `web` row's config. Without a row, dsh's base bundle's, less its
/// `fetchProvider: http`: no `http` provider exists yet. (Karaka's own.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebRow(pub WebConfig);

impl Default for WebRow {
    fn default() -> Self {
        Self(WebConfig {
            search_provider: Some(DEEPSEEK_PROVIDER_ID.into()),
            fetch_provider: None,
        })
    }
}

/// The `tool-web` row's config. Without a row, dsh's base bundle's
/// `searchTimeoutMs: 60000`, with `fetch: false` where it has `true`:
/// `web_fetch` isn't ported. (Karaka's own.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolWebRow(pub ToolWebConfig);

impl Default for ToolWebRow {
    fn default() -> Self {
        Self(ToolWebConfig {
            fetch: false,
            search_timeout_ms: 60_000,
            ..ToolWebConfig::default()
        })
    }
}

/// What an `agent-default-model` row selects. (dsh: `provider`, `model`
/// and `reasoningEffort`, `core/agent-default-model/src/index.ts:51-55`.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultModelRow {
    /// A registered route.
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
}

/// The global plugins a file asks for.
#[derive(Debug, Default)]
pub struct GlobalPlugins {
    /// Every `mcp-client` row's server.
    pub mcp_servers: Vec<McpServerConfig>,
    /// The `application-catalog` row's servers; none without one.
    pub catalog: Vec<String>,
    /// The `server-auth` row's applications.
    pub server_auth: Option<BearerConfig>,
    /// The `server-auth` row's service-token keys; none without one.
    pub service_tokens: ServiceTokenConfig,
    /// Every `mcp-application` row's endpoint.
    pub applications: Vec<ApplicationConfig>,
    /// The `application-http` row's routes.
    pub transport: Option<TransportConfig>,
    /// The `browser-auth` row's verifier.
    pub browser_auth: Option<BrowserAuthConfig>,
    /// The `application-run-policy` row's policy.
    pub run_policy: Option<RunPolicyConfig>,
    /// The `assessment-events` row's config.
    pub assessment_events: Option<AssessmentEventsConfig>,
    /// The `delegated-access` row's config.
    pub delegated_access: Option<DelegatedAccessConfig>,
    /// The `attachment-application` row's config.
    pub attachments: Option<AttachmentApplicationConfig>,
    /// The approval row's config, and where the row is.
    pub approval: Option<(String, ApprovalConfig)>,
    /// The `session-postgres` row's store, and where the row is.
    pub postgres: Option<(PostgresConfig, String)>,
    /// What the `compaction-basic` row asks for.
    pub compaction: Row<CompactionConfig>,
    /// What the `tool-result-pruner` row asks for.
    pub pruner: Row<PrunerConfig>,
    /// What the `deepseek-llm-api-extensions` row asks for.
    pub deepseek_extensions: Row<()>,
    /// What the `session-log-deepseek` row asks for.
    pub session_log: Row<SessionLogConfig>,
    /// What the `session-query-sqlite` row asks for.
    pub session_query: Row<SessionQueryConfig>,
    /// What the `tool-todo` row asks for.
    pub todo: Row<TodoRow>,
    /// What the `web` row asks for.
    pub web: Row<WebRow>,
    /// What the `web-search-deepseek` row asks for.
    pub web_search_deepseek: Row<DeepSeekSearchConfig>,
    /// What the `tool-web` row asks for.
    pub tool_web: Row<ToolWebRow>,
    /// The model provider rows, in the file's order (`providers.rs`).
    pub providers: Vec<ProviderRow>,
    /// The `agent-default-model` row's selection, and where the row is.
    pub default_model: Option<(DefaultModelRow, String)>,
    /// Whether that row is the patch layer's built-in one, untouched: its
    /// model is `KARAKA_MODEL` or the profile's, so the variable may be set.
    pub default_model_builtin: bool,
    /// The file, for errors that name it.
    pub at: String,
}

/// The global plugins in the file at `path`.
///
/// # Errors
///
/// A file that doesn't read or parse, or rows that don't fit, said with
/// where they are.
pub fn load(path: &Path) -> Result<GlobalPlugins, String> {
    let at = format!("KARAKA_PLUGINS ({})", path.display());
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("{at}: couldn't read it: {error}"))?;
    parse(&text, &at)
}

/// [`load`] for the file's `text`; `at` names the file in errors.
pub fn parse(text: &str, at: &str) -> Result<GlobalPlugins, String> {
    let documents =
        YamlLoader::load_from_str(text).map_err(|error| format!("{at}: not YAML: {error}"))?;
    let rows = match documents.first().map(json) {
        Some(Value::Array(rows)) => rows,
        None | Some(Value::Null) => Vec::new(),
        _ => return Err(format!("{at}: must be a list of plugin rows")),
    };
    let rows: Vec<(String, Value)> = rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| (format!("{at}: plugin {}", index + 1), row))
        .collect();
    parse_rows(&rows, at)
}

/// [`parse`] for rows already read, each with the place errors name it by.
/// A row marked as one of the patch layer's built-in rows (`patch.rs`)
/// says so.
pub fn parse_rows(rows: &[(String, Value)], at: &str) -> Result<GlobalPlugins, String> {
    let mut plugins = GlobalPlugins {
        at: at.to_owned(),
        ..GlobalPlugins::default()
    };
    let mut transport_at: Option<String> = None;
    let mut browser_auth_at: Option<String> = None;
    // Where each single row and each endpoint was, for the checks across
    // rows.
    let mut catalog_at: Option<String> = None;
    let mut auth_at: Option<String> = None;
    let mut run_policy_at: Option<String> = None;
    let mut delegated_at: Option<String> = None;
    let mut attachments_at: Option<String> = None;
    let mut compaction_at: Option<String> = None;
    let mut pruner_at: Option<String> = None;
    let mut extensions_at: Option<String> = None;
    let mut session_log_at: Option<String> = None;
    let mut session_query_at: Option<String> = None;
    let mut todo_at: Option<String> = None;
    let mut web_at: Option<String> = None;
    let mut web_search_at: Option<String> = None;
    let mut tool_web_at: Option<String> = None;
    let mut endpoints_at: Vec<String> = Vec::new();
    let empty = Value::Object(Map::new());
    for (place, row) in rows {
        let place = place.clone();
        let mut row = row.clone();
        let builtin = match &mut row {
            Value::Object(map) => map.remove(crate::patch::BUILTIN).is_some(),
            _ => false,
        };
        let row = &row;
        // `inject` names a Cordis row's services; the kernel orders plugins
        // by what they require, so it is read and ignored.
        let row = object(row, &place, &["id", "name", "disabled", "inject", "config"])?;
        let name = match string(row, "name", &place)? {
            Some(name) => name,
            None => string(row, "id", &place)?.ok_or(format!("{place} needs a \"name\""))?,
        };
        let compaction = matches!(
            name.as_str(),
            "compaction-basic" | "@deepseek-ai/dsh-compaction-basic"
        );
        let pruner = matches!(
            name.as_str(),
            "tool-result-pruner" | "@deepseek-ai/dsh-compaction-tool-result-pruner"
        );
        if compaction && compaction_at.is_some() {
            return Err(format!(
                "{place} ({name}): only one compaction-basic row may be given"
            ));
        }
        if pruner && pruner_at.is_some() {
            return Err(format!(
                "{place} ({name}): only one tool-result-pruner row may be given"
            ));
        }
        let extensions = matches!(
            name.as_str(),
            "deepseek-llm-api-extensions" | "@deepseek-ai/dsh-deepseek-llm-api-extensions"
        );
        let session_log = matches!(
            name.as_str(),
            "session-log-deepseek" | "@deepseek-ai/dsh-session-log-deepseek"
        );
        let session_query = matches!(
            name.as_str(),
            "session-query-sqlite" | "@deepseek-ai/dsh-session-query-sqlite"
        );
        let todo = matches!(name.as_str(), "tool-todo" | "@deepseek-ai/dsh-tool-todo");
        let web = matches!(name.as_str(), "web" | "@deepseek-ai/dsh-web");
        let web_search = matches!(
            name.as_str(),
            "web-search-deepseek" | "@deepseek-ai/dsh-web-search-deepseek"
        );
        let tool_web = matches!(name.as_str(), "tool-web" | "@deepseek-ai/dsh-tool-web");
        let approval = matches!(
            name.as_str(),
            "approval" | "user-approval" | "@deepseek-ai/dsh-user-approval"
        );
        if approval && plugins.approval.is_some() {
            return Err(format!(
                "{place} ({name}): only one approval row may be given"
            ));
        }
        for (this, at, row) in [
            (extensions, &extensions_at, "deepseek-llm-api-extensions"),
            (session_log, &session_log_at, "session-log-deepseek"),
            (session_query, &session_query_at, "session-query-sqlite"),
            (todo, &todo_at, "tool-todo"),
            (web, &web_at, "web"),
            (web_search, &web_search_at, "web-search-deepseek"),
            (tool_web, &tool_web_at, "tool-web"),
        ] {
            if this && at.is_some() {
                return Err(format!("{place} ({name}): only one {row} row may be given"));
            }
        }
        if boolean(row, "disabled", &place)? == Some(true) {
            if approval {
                // Every agent's tool calls, questions' answerers and
                // browsers reach approvals through it.
                return Err(format!(
                    "{place} ({name}): is part of Karaka's engine, which can't run without it"
                ));
            }
            if compaction {
                plugins.compaction = Row::Disabled;
                compaction_at = Some(place);
            } else if pruner {
                plugins.pruner = Row::Disabled;
                pruner_at = Some(place);
            } else if extensions {
                plugins.deepseek_extensions = Row::Disabled;
                extensions_at = Some(place);
            } else if session_log {
                plugins.session_log = Row::Disabled;
                session_log_at = Some(place);
            } else if session_query {
                plugins.session_query = Row::Disabled;
                session_query_at = Some(place);
            } else if todo {
                plugins.todo = Row::Disabled;
                todo_at = Some(place);
            } else if web {
                plugins.web = Row::Disabled;
                web_at = Some(place);
            } else if web_search {
                plugins.web_search_deepseek = Row::Disabled;
                web_search_at = Some(place);
            } else if tool_web {
                plugins.tool_web = Row::Disabled;
                tool_web_at = Some(place);
            }
            continue;
        }
        let config = match row.get("config") {
            None | Some(Value::Null) => &empty,
            Some(config) => config,
        };
        let place = format!("{place} ({name})");
        match name.as_str() {
            "mcp-client" | "@deepseek-ai/dsh-mcp-client" => plugins
                .mcp_servers
                .push(McpServerConfig::from_json(config, &place)?),
            "application-catalog" | "@karaka-ai/mcp-application/catalog" => {
                if catalog_at.is_some() {
                    return Err(format!(
                        "{place}: only one application-catalog row may be given"
                    ));
                }
                let map = object(config, &place, &["servers"])?;
                let servers = strings(map, "servers", &place)?
                    .ok_or(format!("{place} needs \"servers\", a list"))?;
                ApplicationCatalog::new(servers.clone())
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.catalog = servers;
                catalog_at = Some(place);
            }
            "server-auth" | "@karaka-ai/server-auth" => {
                if auth_at.is_some() {
                    return Err(format!("{place}: only one server-auth row may be given"));
                }
                let config = ServerAuthConfig::from_json(config, &place)?;
                // Its ids and references, checked now rather than at start.
                BearerServerAuth::new(&config.bearer, Arc::new(EnvCredentials::new()))
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.server_auth = Some(config.bearer);
                plugins.service_tokens = config.tokens;
                auth_at = Some(place);
            }
            "mcp-application" | "@karaka-ai/mcp-application" => {
                plugins
                    .applications
                    .push(ApplicationConfig::from_json(config, &place)?);
                endpoints_at.push(place);
            }
            "browser-auth" | "@karaka-ai/browser-auth" => {
                if browser_auth_at.is_some() {
                    return Err(format!("{place}: only one browser-auth row may be given"));
                }
                let config = BrowserAuthConfig::from_json(config, &place)?;
                // The keys import now, rather than at start.
                BrowserAuthentication::new(config.clone())
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.browser_auth = Some(config);
                browser_auth_at = Some(place);
            }
            "application-run-policy" | "@play-this-life/application-run-policy" => {
                if plugins.run_policy.is_some() {
                    return Err(format!(
                        "{place}: only one application-run-policy row may be given"
                    ));
                }
                gone(config, "usageCredential", &place)?;
                let map = object(config, &place, &karaka_application_run_policy::KEYS)?;
                let policy =
                    RunPolicyConfig::from_json(map).map_err(|error| format!("{place}: {error}"))?;
                plugins.run_policy = Some(policy);
                run_policy_at = Some(place);
            }
            "assessment-events" | "@play-this-life/assessment-events" => {
                if plugins.assessment_events.is_some() {
                    return Err(format!(
                        "{place}: only one assessment-events row may be given"
                    ));
                }
                gone(config, "serviceCredential", &place)?;
                let map = object(config, &place, &karaka_assessment_events::KEYS)?;
                let events = AssessmentEventsConfig::from_json(map, &place).map_err(|error| {
                    if error.starts_with(&place) {
                        error
                    } else {
                        format!("{place}: {error}")
                    }
                })?;
                plugins.assessment_events = Some(events);
            }
            "delegated-access" | "@play-this-life/delegated-access" => {
                if delegated_at.is_some() {
                    return Err(format!(
                        "{place}: only one delegated-access row may be given"
                    ));
                }
                let map = object(config, &place, &karaka_delegated_access::KEYS)?;
                plugins.delegated_access = Some(
                    DelegatedAccessConfig::from_json(map)
                        .map_err(|error| format!("{place}: {error}"))?,
                );
                delegated_at = Some(place);
            }
            "attachment-application" | "@karaka-ai/attachment-application" => {
                if attachments_at.is_some() {
                    return Err(format!(
                        "{place}: only one attachment-application row may be given"
                    ));
                }
                let map = object(config, &place, &karaka_attachment_application::KEYS)?;
                plugins.attachments = Some(
                    AttachmentApplicationConfig::from_json(map)
                        .map_err(|error| format!("{place}: {error}"))?,
                );
                attachments_at = Some(place);
            }
            "session-postgres"
            | "session-persistence-postgres"
            | "@play-this-life/session-postgres" => {
                if plugins.postgres.is_some() {
                    return Err(format!(
                        "{place}: only one session-postgres row may be given"
                    ));
                }
                plugins.postgres = Some((PostgresConfig::from_json(config, &place)?, place));
            }
            "compaction-basic" | "@deepseek-ai/dsh-compaction-basic" => {
                let config = karaka_compaction_basic::resolve_config(config)
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.compaction = Row::Configured(config);
                compaction_at = Some(place);
            }
            "deepseek-llm-api-extensions" | "@deepseek-ai/dsh-deepseek-llm-api-extensions" => {
                // dsh's registry has no config.
                object(config, &place, &[])?;
                plugins.deepseek_extensions = Row::Configured(());
                extensions_at = Some(place);
            }
            "session-log-deepseek" | "@deepseek-ai/dsh-session-log-deepseek" => {
                let config = karaka_session_log_deepseek::resolve_config(config)
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.session_log = Row::Configured(config);
                session_log_at = Some(place);
            }
            "session-query-sqlite" | "@deepseek-ai/dsh-session-query-sqlite" => {
                let config = karaka_session_query::resolve_config(config)
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.session_query = Row::Configured(config);
                session_query_at = Some(place);
            }
            "agent-default-model" | "@deepseek-ai/dsh-agent-default-model" => {
                if let Some((_, earlier)) = &plugins.default_model {
                    return Err(format!(
                        "{place}: only one agent-default-model row may be given; {earlier} is one"
                    ));
                }
                let map = object(config, &place, &["provider", "model", "reasoningEffort"])?;
                let required = |key: &str| {
                    string(map, key, &place)?
                        .filter(|value| !value.trim().is_empty())
                        .ok_or(format!("{place} needs \"{key}\""))
                };
                let row = DefaultModelRow {
                    provider: required("provider")?,
                    model: required("model")?,
                    reasoning_effort: string(map, "reasoningEffort", &place)?,
                };
                plugins.default_model = Some((row, place));
                plugins.default_model_builtin = builtin;
            }
            "llm-deepseek" | "@deepseek-ai/dsh-llm-deepseek-api-key" => {
                let row = crate::providers::deepseek(config, &place)?;
                add_provider(&mut plugins.providers, row)?;
            }
            "llm-pi-ai" | "@deepseek-ai/dsh-llm-pi-ai" => {
                let row = crate::providers::pi_ai(config, &place)?;
                add_provider(&mut plugins.providers, row)?;
            }
            "approval" | "user-approval" | "@deepseek-ai/dsh-user-approval" => {
                // dsh: `policy: z.union(['ask', 'never']).default('ask')`
                // (`interaction/user-approval/src/index.ts:151-153`).
                let map = object(config, &place, &["policy"])?;
                let policy = match string(map, "policy", &place)? {
                    Some(text) => text
                        .parse::<ApprovalPolicy>()
                        .map_err(|error| format!("{place}: {error}"))?,
                    None => ApprovalPolicy::Ask,
                };
                plugins.approval = Some((place, ApprovalConfig { policy }));
            }
            "tool-todo" | "@deepseek-ai/dsh-tool-todo" => {
                // dsh: `allowParallelInProgress: z.boolean().required()`
                // (`todo/tool-todo/src/index.ts:41-43`).
                let map = object(config, &place, &["allowParallelInProgress"])?;
                let allow = boolean(map, "allowParallelInProgress", &place)?.ok_or(format!(
                    "{place} needs \"allowParallelInProgress\", true or false"
                ))?;
                plugins.todo = Row::Configured(TodoRow(TodoConfig {
                    allow_parallel_in_progress: allow,
                }));
                todo_at = Some(place);
            }
            "tool-result-pruner" | "@deepseek-ai/dsh-compaction-tool-result-pruner" => {
                let config = karaka_compaction_tool_result_pruner::resolve_config(config)
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.pruner = Row::Configured(config);
                pruner_at = Some(place);
            }
            "web" | "@deepseek-ai/dsh-web" => {
                let config = karaka_web::resolve_config(config)
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.web = Row::Configured(WebRow(config));
                web_at = Some(place);
            }
            "web-search-deepseek" | "@deepseek-ai/dsh-web-search-deepseek" => {
                let config = karaka_web_search_deepseek::resolve_config(config)
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.web_search_deepseek = Row::Configured(config);
                web_search_at = Some(place);
            }
            "tool-web" | "@deepseek-ai/dsh-tool-web" => {
                let config = karaka_tool_web::resolve_config(config)
                    .map_err(|error| format!("{place}: {error}"))?;
                plugins.tool_web = Row::Configured(ToolWebRow(config));
                tool_web_at = Some(place);
            }
            "application-http" | "@karaka-ai/transport-http" => {
                if transport_at.is_some() {
                    return Err(format!(
                        "{place}: only one application-http row may be given"
                    ));
                }
                plugins.transport = Some(transport(config, &place)?);
                transport_at = Some(place);
            }
            other => {
                return Err(format!(
                    "{place}: unknown plugin \"{other}\"; the global plugins may be mcp-client, \
                     application-catalog, server-auth, mcp-application, application-http, browser-auth, \
                     application-run-policy, assessment-events, delegated-access, attachment-application, approval, session-postgres, compaction-basic, tool-result-pruner, deepseek-llm-api-extensions, session-log-deepseek, session-query-sqlite, tool-todo, web, web-search-deepseek, tool-web, llm-deepseek, llm-pi-ai and agent-default-model"
                ));
            }
        }
    }
    check_applications(&plugins, catalog_at.as_deref(), &endpoints_at)?;
    // The provider and the tool require the seam.
    if let Row::Disabled = plugins.web {
        let off = web_at.as_deref().unwrap_or(at);
        for (on, name, place) in [
            (
                !matches!(plugins.web_search_deepseek, Row::Disabled),
                "web-search-deepseek",
                &web_search_at,
            ),
            (
                !matches!(plugins.tool_web, Row::Disabled),
                "tool-web",
                &tool_web_at,
            ),
        ] {
            if on {
                return Err(match place {
                    Some(place) => format!("{place}: needs the web row, which {off} turns off"),
                    None => {
                        format!("{off}: turns off web, which {name} needs; turn {name} off too")
                    }
                });
            }
        }
    }
    if let Some(at) = &delegated_at {
        check_delegated(&plugins, at, transport_at.is_some())?;
    }
    if let (Some(at), Some(attachments)) = (&attachments_at, &plugins.attachments) {
        check_attachments(&plugins, at, &attachments.application_id)?;
    }
    if let Some(at) = &run_policy_at
        && plugins.service_tokens.signing.is_none()
    {
        return Err(format!(
            "{at}: needs a server-auth row with \"karakaId\", \"signingKeyId\" and \
             \"signingKeyCredential\", to sign its usage deliveries"
        ));
    }
    if let Some(at) = &transport_at
        && plugins.server_auth.is_none()
    {
        return Err(format!(
            "{at}: needs a server-auth row, for the application servers' credentials"
        ));
    }
    if let (Some(at), Row::Disabled) = (&transport_at, &plugins.session_query) {
        return Err(format!(
            "{at}: needs session-query-sqlite, which reads the sessions it serves; \
             {} turns it off",
            session_query_at.as_deref().unwrap_or("a row")
        ));
    }
    if let (Some(at), Some(transport)) = (&transport_at, &plugins.transport)
        && transport.browser.is_some()
        && plugins.browser_auth.is_none()
    {
        return Err(format!(
            "{at}: browserPath needs a browser-auth row, for the browser credentials"
        ));
    }
    Ok(plugins)
}

/// Adds a provider row, refusing a route an earlier row registers: dsh's
/// registry refuses a second adapter on one route.
/// What delegated access needs beside it: the browser credentials it
/// reads, the chats it runs, and the keys it signs and verifies with.
fn check_delegated(plugins: &GlobalPlugins, at: &str, transport: bool) -> Result<(), String> {
    if plugins.browser_auth.is_none() {
        return Err(format!(
            "{at}: needs a browser-auth row, for the browser credentials"
        ));
    }
    if !transport {
        return Err(format!(
            "{at}: needs an application-http row, for the chats it admits"
        ));
    }
    if plugins.service_tokens.signing.is_none() {
        return Err(format!(
            "{at}: needs a server-auth row with \"karakaId\", \"signingKeyId\" and \
             \"signingKeyCredential\", to sign its admission calls"
        ));
    }
    Ok(())
}

/// What an application's photos need beside them: the grants its calls
/// carry, and an application that takes service tokens. The signing key is
/// delegated access's need too, checked there.
fn check_attachments(
    plugins: &GlobalPlugins,
    at: &str,
    application_id: &str,
) -> Result<(), String> {
    if !plugins
        .delegated_access
        .as_ref()
        .is_some_and(|delegated| delegated.application_id == application_id)
    {
        return Err(format!(
            "{at}: needs a delegated-access row for application \"{application_id}\", whose \
             grants its requests carry"
        ));
    }
    let keyed = &plugins.service_tokens.applications;
    if !keyed.iter().any(|(id, _)| id == application_id) {
        return Err(format!(
            "{at}: needs \"publicKeys\" for application \"{application_id}\" in the server-auth \
             row: its requests carry `tools` service tokens"
        ));
    }
    Ok(())
}

/// Refuses a stand-in key the service tokens replaced, saying what took
/// its place.
fn gone(config: &Value, key: &str, at: &str) -> Result<(), String> {
    if config.get(key).is_none() {
        return Ok(());
    }
    Err(format!(
        "{at}: \"{key}\" is gone: service tokens replaced the fixed bearer. Give the \
         server-auth row \"karakaId\", \"signingKeyId\" and \"signingKeyCredential\", and \
         the application's \"publicKeys\" (docs/service-tokens.md)"
    ))
}

fn add_provider(rows: &mut Vec<ProviderRow>, row: ProviderRow) -> Result<(), String> {
    for route in &row.routes {
        if let Some(earlier) = rows.iter().find(|earlier| {
            earlier
                .routes
                .iter()
                .any(|known| known.route == route.route)
        }) {
            return Err(format!(
                "{}: the route \"{}\" is registered by {} already",
                row.at, route.route, earlier.at
            ));
        }
    }
    rows.push(row);
    Ok(())
}

/// Reads an `application-http` row: Karaka's `handleQuestions`, `path`,
/// `maxBodyBytes`, and the browser fields, `browserPath`,
/// `browserOrigins`, `browserAgentIds`, `browserMethods`, `browserEvents`
/// and `browserHeartbeatMs`, checked as Karaka checks them.
fn transport(config: &Value, at: &str) -> Result<TransportConfig, String> {
    let keys = [
        "handleQuestions",
        "path",
        "maxBodyBytes",
        "browserPath",
        "browserOrigins",
        "browserAgentIds",
        "browserMethods",
        "browserEvents",
        "browserHeartbeatMs",
    ];
    let map = object(config, at, &keys)?;
    let mut transport = TransportConfig::default();
    if let Some(handle) = boolean(map, "handleQuestions", at)? {
        transport.handle_questions = handle;
    }
    if let Some(path) = string(map, "path", at)? {
        normalize_base(&path).map_err(|error| format!("{at}: {error}"))?;
        transport.path = path;
    }
    let whole = |key: &str| -> Result<Option<u64>, String> {
        match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .map(Some)
                .ok_or(format!("{at}: \"{key}\" must be a whole number")),
        }
    };
    if let Some(bytes) = whole("maxBodyBytes")? {
        transport.max_body_bytes =
            usize::try_from(bytes).map_err(|_| format!("{at}: \"maxBodyBytes\" is too large"))?;
    }
    if let Some(path) = string(map, "browserPath", at)? {
        let mut browser = BrowserConfig::new(
            path,
            strings(map, "browserOrigins", at)?.unwrap_or_default(),
            strings(map, "browserAgentIds", at)?.unwrap_or_default(),
        );
        if let Some(methods) = strings(map, "browserMethods", at)? {
            browser.methods = methods;
        }
        if let Some(events) = strings(map, "browserEvents", at)? {
            browser.events = events;
        }
        if let Some(heartbeat) = whole("browserHeartbeatMs")? {
            browser.heartbeat_ms = heartbeat;
        }
        browser
            .check(&transport.path)
            .map_err(|error| format!("{at}: {error}"))?;
        transport.browser = Some(browser);
    }
    Ok(transport)
}

/// That every endpoint has credentials and a place in the catalog, and
/// every catalog server an endpoint, so no preset waits on a server that
/// never settles.
fn check_applications(
    plugins: &GlobalPlugins,
    catalog_at: Option<&str>,
    endpoints_at: &[String],
) -> Result<(), String> {
    for (index, (endpoint, at)) in plugins.applications.iter().zip(endpoints_at).enumerate() {
        let server = &endpoint.server_name;
        let Some(auth) = &plugins.server_auth else {
            return Err(format!(
                "{at}: needs a server-auth row, for the endpoint's credentials"
            ));
        };
        if !auth
            .applications
            .iter()
            .any(|application| application.id == endpoint.application_id)
        {
            return Err(format!(
                "{at}: application \"{}\" isn't one of the server-auth row's applications",
                endpoint.application_id
            ));
        }
        if !plugins.catalog.contains(server) {
            return Err(match catalog_at {
                Some(_) => format!(
                    "{at}: server \"{server}\" isn't one of the application-catalog row's servers"
                ),
                None => {
                    format!("{at}: needs an application-catalog row listing server \"{server}\"")
                }
            });
        }
        if plugins.applications[..index]
            .iter()
            .any(|earlier| earlier.server_name == *server)
        {
            return Err(format!(
                "{at}: server \"{server}\" has an mcp-application row already"
            ));
        }
    }
    if let Some(catalog_at) = catalog_at
        && let Some(server) = plugins.catalog.iter().find(|server| {
            !plugins
                .applications
                .iter()
                .any(|endpoint| endpoint.server_name == **server)
        })
    {
        return Err(format!(
            "{catalog_at}: server \"{server}\" has no mcp-application row"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse;

    fn refused(text: &str) -> String {
        match parse(text, "plugins.yml") {
            Ok(_) => panic!("expected {text:?} to be refused"),
            Err(message) => message,
        }
    }

    #[test]
    fn the_approval_row_sets_the_policy_as_dshs_does() {
        let row = |text: &str| {
            parse(text, "plugins.yml")
                .unwrap()
                .approval
                .map(|(_, config)| config.policy)
        };
        assert_eq!(row(""), None);
        assert_eq!(
            row("- id: approval\n  name: '@deepseek-ai/dsh-user-approval'\n"),
            Some(karaka_user_approval::ApprovalPolicy::Ask)
        );
        assert_eq!(
            row("- name: user-approval\n  config: { policy: never }\n"),
            Some(karaka_user_approval::ApprovalPolicy::Never)
        );
    }

    const AUTH: &str = "- name: server-auth\n  config:\n    applications: [{ id: app, chatCredential: APP_CHAT, toolCredential: APP_TOOLS }]\n";
    const CATALOG: &str = "- id: application-catalog\n  config: { servers: [app] }\n";
    const ENDPOINT: &str = "- id: app-tools\n  name: '@karaka-ai/mcp-application'\n  config: { applicationId: app, serverName: app, url: 'http://127.0.0.1:1/mcp', allow: [mcp__app__read] }\n";

    #[test]
    fn rows_shaped_like_a_profile_parse() {
        let text = format!(
            "{CATALOG}{AUTH}{ENDPOINT}- name: mcp-client\n  config: {{ transport: stdio, serverName: tools, command: sh }}\n- id: server-auth\n  disabled: true\n- id: browser-auth\n  disabled: true\n"
        );
        let plugins = parse(&text, "plugins.yml").unwrap();
        assert_eq!(plugins.catalog, ["app"]);
        assert_eq!(plugins.applications.len(), 1);
        assert_eq!(plugins.applications[0].allow, ["mcp__app__read"]);
        assert_eq!(plugins.mcp_servers.len(), 1);
        assert!(plugins.server_auth.is_some());
        assert!(plugins.postgres.is_none());
        assert!(parse("", "plugins.yml").unwrap().applications.is_empty());
        // Play This Life's row, by its id, with its config.
        let plugins = parse(
            "- id: session-persistence-postgres\n  config:\n    urlEnvironment: KARAKA_DATABASE_URL\n    caFile: /etc/ca.pem\n",
            "plugins.yml",
        )
        .unwrap();
        let (config, at) = plugins.postgres.unwrap();
        assert_eq!(config.ca_file.unwrap().to_str(), Some("/etc/ca.pem"));
        assert_eq!(at, "plugins.yml: plugin 1 (session-persistence-postgres)");
    }

    /// dsh's base bundle mounts compaction-basic with no config; a row
    /// configures it, or turns it off.
    #[test]
    fn the_compaction_row_configures_or_disables_it() {
        assert!(matches!(
            parse("", "plugins.yml").unwrap().compaction,
            super::Row::Default
        ));
        let plugins = parse(
            "- name: compaction-basic\n  config: { thresholdRatio: 0.002, retainTokens: 400 }\n",
            "plugins.yml",
        )
        .unwrap();
        let super::Row::Configured(config) = plugins.compaction else {
            panic!("a configured row");
        };
        assert_eq!(config.threshold_ratio, 0.002);
        assert!(matches!(
            parse("- id: compaction-basic\n  disabled: true\n", "plugins.yml")
                .unwrap()
                .compaction,
            super::Row::Disabled
        ));
        assert_eq!(
            parse(
                "- name: compaction-basic\n  config: { thresholdRato: 0.5 }\n",
                "plugins.yml"
            )
            .unwrap_err(),
            "plugins.yml: plugin 1 (compaction-basic): BasicCompactionConfig: unknown key \"thresholdRato\""
        );
        assert_eq!(
            parse(
                "- name: compaction-basic\n- name: '@deepseek-ai/dsh-compaction-basic'\n",
                "plugins.yml"
            )
            .unwrap_err(),
            "plugins.yml: plugin 2 (@deepseek-ai/dsh-compaction-basic): only one compaction-basic row may be given"
        );
        // The pruner's row, the same way.
        assert!(matches!(
            parse("", "plugins.yml").unwrap().pruner,
            super::Row::Default
        ));
        let super::Row::Configured(config) = parse(
            "- id: tool-result-pruner\n  name: '@deepseek-ai/dsh-compaction-tool-result-pruner'\n  config: { thresholdChars: 100, headChars: 20, tailChars: 10 }\n",
            "plugins.yml",
        )
        .unwrap()
        .pruner
        else {
            panic!("a configured row");
        };
        assert_eq!(config.threshold_chars, 100);
        assert!(matches!(
            parse(
                "- id: tool-result-pruner\n  disabled: true\n",
                "plugins.yml"
            )
            .unwrap()
            .pruner,
            super::Row::Disabled
        ));
        assert_eq!(
            parse(
                "- name: tool-result-pruner\n  config: { maxChars: 100 }\n",
                "plugins.yml"
            )
            .unwrap_err(),
            "plugins.yml: plugin 1 (tool-result-pruner): ToolResultPruneConfig: unknown key \"maxChars\" (allowed: thresholdChars, headChars, tailChars)"
        );
    }

    #[test]
    fn the_default_model_row_takes_dshs_three_keys() {
        let plugins = parse(
            "- id: agent-default-model\n  name: '@deepseek-ai/dsh-agent-default-model'\n  config: { provider: anthropic, model: claude-haiku-5-5, reasoningEffort: medium }\n",
            "plugins.yml",
        )
        .unwrap();
        let (row, at) = plugins.default_model.unwrap();
        assert_eq!(row.provider, "anthropic");
        assert_eq!(row.model, "claude-haiku-5-5");
        assert_eq!(row.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(
            at,
            "plugins.yml: plugin 1 (@deepseek-ai/dsh-agent-default-model)"
        );
        assert_eq!(
            refused("- id: agent-default-model\n  config: { provider: anthropic }\n"),
            "plugins.yml: plugin 1 (agent-default-model) needs \"model\""
        );
        assert_eq!(
            refused("- id: agent-default-model\n  config: { provider: a, model: b, colour: c }\n"),
            "plugins.yml: plugin 1 (agent-default-model): unknown key \"colour\"; it may have provider, model, reasoningEffort"
        );
    }

    /// Its calls carry delegated access's grants in `tools` tokens, so it is
    /// refused without either.
    #[test]
    fn the_attachment_row_needs_its_applications_grants_and_keys() {
        const KEY: &str = "\"-----BEGIN PUBLIC KEY-----\\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEqpGddDfP9nDLMoBuifMhEQk+rlIi\\nCGEY39dsfLOLKrNAwxUwd0MxtnhxmWf6mVtKvk8IsW7nKYGJP5sp6eTDvw==\\n-----END PUBLIC KEY-----\\n\"";
        let auth = |application: &str| {
            format!(
                "- name: server-auth\n  config: {{ karakaId: local, signingKeyId: k, signingKeyCredential: K, applications: [{application}] }}\n"
            )
        };
        let keyed = auth(&format!(
            "{{ id: app, publicKeys: [{{ kid: k, publicKey: {KEY} }}] }}"
        ));
        let delegated = format!(
            "- id: browser-auth\n  config: {{ applicationId: app, issuer: i, audience: a, maxTokenAgeSeconds: 60, keys: [{{ id: k, algorithm: ES256, publicKey: {KEY} }}] }}\n\
             - name: application-http\n\
             - id: delegated-access\n  config: {{ applicationId: app, admissionUrl: 'https://app.example/a', origins: ['https://app.example'] }}\n"
        );
        let row = |config: &str| {
            format!("- name: '@karaka-ai/attachment-application'\n  config: {{ {config} }}\n")
        };
        let config = "applicationId: app, url: 'https://app.example/i'";

        assert!(parse("", "plugins.yml").unwrap().attachments.is_none());
        let text = format!(
            "- id: attachment-application\n  config: {{ {config}, timeoutMs: 2000, limits: {{ maxImagesPerChat: 5 }} }}\n{keyed}{delegated}"
        );
        let read = parse(&text, "plugins.yml").unwrap().attachments.unwrap();
        assert_eq!(read.url.as_str(), "https://app.example/i");
        assert_eq!(read.timeout, std::time::Duration::from_secs(2));
        assert_eq!(read.limits.max_images_per_chat, 5);
        assert_eq!(read.limits.max_image_bytes, 7_500_000);

        let place = "(@karaka-ai/attachment-application)";
        for (text, message) in [
            (
                row(config),
                format!(
                    "plugins.yml: plugin 1 {place}: needs a delegated-access row for application \"app\", whose grants its requests carry"
                ),
            ),
            (
                format!(
                    "{keyed}{delegated}{}",
                    row("applicationId: other, url: 'https://app.example/i'")
                ),
                format!(
                    "plugins.yml: plugin 5 {place}: needs a delegated-access row for application \"other\", whose grants its requests carry"
                ),
            ),
            (
                format!(
                    "{}{delegated}{}",
                    auth("{ id: app, chatCredential: C, toolCredential: T }"),
                    row(config)
                ),
                format!(
                    "plugins.yml: plugin 5 {place}: needs \"publicKeys\" for application \"app\" in the server-auth row: its requests carry `tools` service tokens"
                ),
            ),
            (
                format!("{keyed}{delegated}{}{}", row(config), row(config)),
                format!(
                    "plugins.yml: plugin 6 {place}: only one attachment-application row may be given"
                ),
            ),
            (
                row("applicationId: app, url: 'http://app.example/i'"),
                format!(
                    "plugins.yml: plugin 1 {place}: \"url\" must be HTTPS or a loopback URL, with no credentials"
                ),
            ),
            (
                row(&format!("{config}, limits: {{ maxImageBytes: 0 }}")),
                format!(
                    "plugins.yml: plugin 1 {place}: \"limits\": \"maxImageBytes\" must be a positive integer"
                ),
            ),
            (
                row(&format!("{config}, maxImageBytes: 5")),
                format!(
                    "plugins.yml: plugin 1 {place}: unknown key \"maxImageBytes\"; it may have applicationId, url, timeoutMs, limits"
                ),
            ),
        ] {
            assert_eq!(refused(&text), message, "{text}");
        }
    }

    /// dsh's base bundle mounts tool-todo with `allowParallelInProgress:
    /// true`; Play This Life's row sets it false.
    #[test]
    fn the_todo_row_sets_the_parallel_policy_or_turns_it_off() {
        let todo = |text: &str| parse(text, "plugins.yml").map(|plugins| plugins.todo);
        assert!(matches!(todo(""), Ok(super::Row::Default)));
        assert!(super::TodoRow::default().0.allow_parallel_in_progress);
        let Ok(super::Row::Configured(row)) = todo(
            "- id: tool-todo\n  name: '@deepseek-ai/dsh-tool-todo'\n  config:\n    allowParallelInProgress: false\n",
        ) else {
            panic!("a configured row");
        };
        assert!(!row.0.allow_parallel_in_progress);
        assert!(matches!(
            todo("- id: tool-todo\n  disabled: true\n"),
            Ok(super::Row::Disabled)
        ));
        assert_eq!(
            refused("- name: tool-todo\n"),
            "plugins.yml: plugin 1 (tool-todo) needs \"allowParallelInProgress\", true or false"
        );
        assert_eq!(
            refused("- name: tool-todo\n  config: { allowParallelInProgress: false, max: 3 }\n"),
            "plugins.yml: plugin 1 (tool-todo): unknown key \"max\"; it may have allowParallelInProgress"
        );
    }

    /// dsh's base bundle mounts `web`, `web-search-deepseek` and
    /// `tool-web`; Karaka's built-in rows leave fetch out. dsh's rows, by
    /// package name, configure them, and `disabled: true` turns each off.
    #[test]
    fn the_web_rows_configure_or_disable_web_search() {
        use super::{Row, ToolWebRow, WebRow};
        let plugins = parse("", "plugins.yml").unwrap();
        assert!(matches!(plugins.web, Row::Default));
        assert!(matches!(plugins.web_search_deepseek, Row::Default));
        assert!(matches!(plugins.tool_web, Row::Default));
        let web = WebRow::default().0;
        assert_eq!(web.search_provider.as_deref(), Some("deepseek-official"));
        assert_eq!(web.fetch_provider, None);
        let tool = ToolWebRow::default().0;
        assert!(tool.search && !tool.fetch);
        assert_eq!(
            (
                tool.search_timeout_ms,
                tool.search_max_results,
                tool.search_max_queries
            ),
            (60_000, 8, 4)
        );
        assert_eq!(
            karaka_web_search_deepseek::DeepSeekSearchConfig::default().api_key_env,
            "DEEPSEEK_API_KEY"
        );

        let plugins = parse(
            "- id: web\n  name: '@deepseek-ai/dsh-web'\n  config:\n    searchProvider: deepseek-official\n    fetchProvider: http\n\
             - id: web-search-deepseek\n  name: '@deepseek-ai/dsh-web-search-deepseek'\n  config:\n    apiKeyEnv: SEARCH_KEY\n    maxUses: 2\n\
             - id: tool-web\n  name: '@deepseek-ai/dsh-tool-web'\n  config:\n    fetch: false\n    searchTimeoutMs: 10000\n",
            "plugins.yml",
        )
        .unwrap();
        let Row::Configured(WebRow(web)) = plugins.web else {
            panic!("a configured web row");
        };
        assert_eq!(web.fetch_provider.as_deref(), Some("http"));
        let Row::Configured(search) = plugins.web_search_deepseek else {
            panic!("a configured web-search-deepseek row");
        };
        assert_eq!(
            (search.api_key_env.as_str(), search.max_uses),
            ("SEARCH_KEY", 2)
        );
        let Row::Configured(ToolWebRow(tool)) = plugins.tool_web else {
            panic!("a configured tool-web row");
        };
        assert_eq!(tool.search_timeout_ms, 10_000);

        let plugins = parse(
            "- id: web\n  disabled: true\n- id: web-search-deepseek\n  disabled: true\n- id: tool-web\n  disabled: true\n",
            "plugins.yml",
        )
        .unwrap();
        assert!(matches!(plugins.web, Row::Disabled));
        assert!(matches!(plugins.web_search_deepseek, Row::Disabled));
        assert!(matches!(plugins.tool_web, Row::Disabled));
        let plugins = parse("- id: tool-web\n  disabled: true\n", "plugins.yml").unwrap();
        assert!(matches!(plugins.tool_web, Row::Disabled));
        assert!(matches!(plugins.web, Row::Default));

        for (text, message) in [
            // dsh's tool-web row as its base bundle writes it.
            (
                "- id: tool-web\n  name: '@deepseek-ai/dsh-tool-web'\n  config: { fetch: true, searchTimeoutMs: 60000 }\n",
                "plugins.yml: plugin 1 (@deepseek-ai/dsh-tool-web): tool-web: web_fetch isn't ported yet; set fetch: false",
            ),
            (
                "- name: tool-web\n  config: { fetch: false, searchMaxQueries: 0 }\n",
                "plugins.yml: plugin 1 (tool-web): tool-web: searchMaxQueries must be a positive integer",
            ),
            (
                "- name: web\n  config: { searchProvider: 1 }\n",
                "plugins.yml: plugin 1 (web): web: searchProvider (1) must be a string",
            ),
            (
                "- name: web-search-deepseek\n  config: { apiKeyEnv: 'not a ref' }\n",
                "plugins.yml: plugin 1 (web-search-deepseek): web-search-deepseek: apiKeyEnv: credential ref \"not a ref\" must match /^[A-Za-z_][A-Za-z0-9_]*$/",
            ),
            (
                "- id: web\n  disabled: true\n",
                "plugins.yml: plugin 1: turns off web, which web-search-deepseek needs; turn web-search-deepseek off too",
            ),
            (
                "- id: web\n  disabled: true\n- id: web-search-deepseek\n  disabled: true\n- name: tool-web\n  config: { fetch: false }\n",
                "plugins.yml: plugin 3 (tool-web): needs the web row, which plugins.yml: plugin 1 turns off",
            ),
            (
                "- name: web\n- name: '@deepseek-ai/dsh-web'\n",
                "plugins.yml: plugin 2 (@deepseek-ai/dsh-web): only one web row may be given",
            ),
        ] {
            assert_eq!(refused(text), message, "{text}");
        }
    }

    /// dsh's base bundle mounts session-query-sqlite with `path:
    /// ':memory:'` and `openAt: never`; Karaka's TypeScript profile
    /// restates that row, which parses to the same config.
    #[test]
    fn the_session_query_row_restates_the_base_bundle_or_turns_it_off() {
        assert!(matches!(
            parse("", "plugins.yml").unwrap().session_query,
            super::Row::Default
        ));
        let super::Row::Configured(config) = parse(
            "- id: session-query-sqlite\n  name: '@deepseek-ai/dsh-session-query-sqlite'\n  config:\n    path: ':memory:'\n    openAt: never\n",
            "plugins.yml",
        )
        .unwrap()
        .session_query
        else {
            panic!("a configured row");
        };
        assert_eq!(config, karaka_session_query::SessionQueryConfig::default());
        assert!(matches!(
            parse(
                "- id: session-query-sqlite\n  disabled: true\n",
                "plugins.yml"
            )
            .unwrap()
            .session_query,
            super::Row::Disabled
        ));
        assert_eq!(
            refused(
                "- name: session-query-sqlite\n  config: { path: ':memory:', openAt: first-search }\n"
            ),
            "plugins.yml: plugin 1 (session-query-sqlite): session-search SQLite config: openAt \"first-search\" needs the SQLite search index, which Karaka doesn't have yet; set openAt to \"never\""
        );
        assert_eq!(
            refused(
                "- name: session-query-sqlite\n  config: { path: ':memory:', openAt: never }\n- name: session-query-sqlite\n  config: { path: ':memory:', openAt: never }\n"
            ),
            "plugins.yml: plugin 2 (session-query-sqlite): only one session-query-sqlite row may be given"
        );
        assert_eq!(
            refused(&format!(
                "{AUTH}- name: application-http\n- id: session-query-sqlite\n  disabled: true\n"
            )),
            "plugins.yml: plugin 2 (application-http): needs session-query-sqlite, which reads the sessions it serves; plugins.yml: plugin 3 turns it off"
        );
    }

    #[test]
    fn mistakes_are_said_with_where_they_are() {
        for (text, message) in [
            ("{}".to_owned(), "plugins.yml: must be a list of plugin rows"),
            ("- config: {}".to_owned(), "plugins.yml: plugin 1 needs a \"name\""),
            (
                "- name: shell".to_owned(),
                "plugins.yml: plugin 1 (shell): unknown plugin \"shell\"; the global plugins may be mcp-client, application-catalog, server-auth, mcp-application, application-http, browser-auth, application-run-policy, assessment-events, delegated-access, attachment-application, approval, session-postgres, compaction-basic, tool-result-pruner, deepseek-llm-api-extensions, session-log-deepseek, session-query-sqlite, tool-todo, web, web-search-deepseek, tool-web, llm-deepseek, llm-pi-ai and agent-default-model",
            ),
            (
                "- name: mcp-client\n  colour: red".to_owned(),
                "plugins.yml: plugin 1: unknown key \"colour\"; it may have id, name, disabled, inject, config",
            ),
            (
                "- name: application-catalog".to_owned(),
                "plugins.yml: plugin 1 (application-catalog) needs \"servers\", a list",
            ),
            (
                "- name: application-catalog\n  config: { servers: [a, a] }".to_owned(),
                "plugins.yml: plugin 1 (application-catalog): Application catalog server names must be unique",
            ),
            (
                "- name: server-auth\n  config: { applications: [{ id: app, chatCredential: 'not a ref', toolCredential: T }] }".to_owned(),
                "plugins.yml: plugin 1 (server-auth): credential ref \"not a ref\" must match /^[A-Za-z_][A-Za-z0-9_]*$/",
            ),
            (
                "- name: mcp-application\n  config: { serverName: app, url: x }".to_owned(),
                "plugins.yml: plugin 1 (mcp-application) needs \"applicationId\"",
            ),
            (
                format!("{CATALOG}{ENDPOINT}"),
                "plugins.yml: plugin 2 (@karaka-ai/mcp-application): needs a server-auth row, for the endpoint's credentials",
            ),
            (
                format!("{AUTH}{ENDPOINT}"),
                "plugins.yml: plugin 2 (@karaka-ai/mcp-application): needs an application-catalog row listing server \"app\"",
            ),
            (
                format!("{AUTH}- name: application-catalog\n  config: {{ servers: [other] }}\n{ENDPOINT}"),
                "plugins.yml: plugin 3 (@karaka-ai/mcp-application): server \"app\" isn't one of the application-catalog row's servers",
            ),
            (
                format!("{AUTH}{CATALOG}"),
                "plugins.yml: plugin 2 (application-catalog): server \"app\" has no mcp-application row",
            ),
            (
                format!("{CATALOG}{AUTH}{ENDPOINT}{ENDPOINT}"),
                "plugins.yml: plugin 4 (@karaka-ai/mcp-application): server \"app\" has an mcp-application row already",
            ),
            (
                format!("{CATALOG}{CATALOG}"),
                "plugins.yml: plugin 2 (application-catalog): only one application-catalog row may be given",
            ),
            (
                format!("{AUTH}- name: application-http\n  config: {{ browserPath: /browser, browserOrigins: [https://app.example], browserAgentIds: [main] }}\n"),
                "plugins.yml: plugin 2 (application-http): browserPath needs a browser-auth row, for the browser credentials",
            ),
            (
                format!("{AUTH}- name: application-http\n  config: {{ browserPath: /browser, browserAgentIds: [main] }}\n"),
                "plugins.yml: plugin 2 (application-http): Browser transport requires explicit origins",
            ),
            (
                "- name: browser-auth\n  config: { applicationId: app, issuer: i, audience: a, maxTokenAgeSeconds: 60, keys: [{ id: k, algorithm: ES256, publicKey: invalid }] }\n".to_owned(),
                "plugins.yml: plugin 1 (browser-auth): browser-auth: key \"k\": \"spki\" must be SPKI formatted string",
            ),
            (
                "- name: application-run-policy\n  config: { applicationId: app, usageUrl: 'http://127.0.0.1:1/u', maxSteps: 0, maxDurationMs: 1, applicationTools: [], requestIdTools: [] }\n".to_owned(),
                "plugins.yml: plugin 1 (application-run-policy): Invalid maxSteps.",
            ),
            (
                "- name: application-run-policy\n  config: { applicationId: app, usageUrl: 'http://127.0.0.1:1/u', maxSteps: 1, maxDurationMs: 1, applicationTools: [], requestIdTools: [] }\n".to_owned(),
                "plugins.yml: plugin 1 (application-run-policy): needs a server-auth row with \"karakaId\", \"signingKeyId\" and \"signingKeyCredential\", to sign its usage deliveries",
            ),
            (
                "- name: server-auth\n  config: { karakaId: local, applications: [] }\n- name: application-run-policy\n  config: { applicationId: app, usageUrl: 'http://127.0.0.1:1/u', maxSteps: 1, maxDurationMs: 1, applicationTools: [], requestIdTools: [] }\n".to_owned(),
                "plugins.yml: plugin 2 (application-run-policy): needs a server-auth row with \"karakaId\", \"signingKeyId\" and \"signingKeyCredential\", to sign its usage deliveries",
            ),
            (
                "- name: application-run-policy\n  config: { applicationId: app, usageUrl: 'http://127.0.0.1:1/u', maxSteps: 1, maxDurationMs: 1, applicationTools: [], requestIdTools: [], usageCredential: U }\n".to_owned(),
                "plugins.yml: plugin 1 (application-run-policy): \"usageCredential\" is gone: service tokens replaced the fixed bearer. Give the server-auth row \"karakaId\", \"signingKeyId\" and \"signingKeyCredential\", and the application's \"publicKeys\" (docs/service-tokens.md)",
            ),
            (
                "- name: assessment-events\n  config: { applicationId: a, tenantId: t, issuer: i, audience: au, keyId: k, origins: ['https://app.example'], serviceCredential: S }\n".to_owned(),
                "plugins.yml: plugin 1 (assessment-events): \"serviceCredential\" is gone: service tokens replaced the fixed bearer. Give the server-auth row \"karakaId\", \"signingKeyId\" and \"signingKeyCredential\", and the application's \"publicKeys\" (docs/service-tokens.md)",
            ),
            (
                "- name: server-auth\n  config: { signingKeyId: k, signingKeyCredential: K, applications: [] }\n".to_owned(),
                "plugins.yml: plugin 1 (server-auth): service-token keys need \"karakaId\", this deployment's id, which signs Karaka's tokens and is the audience of the applications'",
            ),
            (
                "- name: server-auth\n  config: { karakaId: local, signingKeyId: k, applications: [] }\n".to_owned(),
                "plugins.yml: plugin 1 (server-auth): \"signingKeyId\" and \"signingKeyCredential\" go together",
            ),
            (
                "- name: server-auth\n  config: { karakaId: local, applications: [{ id: app, publicKeys: [{ kid: k, publicKey: nope }] }] }\n".to_owned(),
                "plugins.yml: plugin 1 (server-auth): application 1: public key 1: key \"k\": \"spki\" must be SPKI formatted string",
            ),
            (
                "- name: server-auth\n  config: { karakaId: local, applications: [{ id: app, publicKeys: [{ kid: k, publicKey: a, publicKeyCredential: B }] }] }\n".to_owned(),
                "plugins.yml: plugin 1 (server-auth): application 1: public key 1 needs one of \"publicKey\" and \"publicKeyCredential\"",
            ),
            (
                "- name: server-auth\n  config: { karakaId: local, applications: [{ id: app, publicKeys: [{ kid: k, publicKeyCredential: B }, { kid: k, publicKeyCredential: D }] }] }\n".to_owned(),
                "plugins.yml: plugin 1 (server-auth): application 1: public key 2: key \"k\" is listed twice",
            ),
            (
                "- name: server-auth\n  config: { karakaId: local, signingKey: x, applications: [] }\n".to_owned(),
                "plugins.yml: plugin 1 (server-auth): unknown key \"signingKey\"",
            ),
            (
                "- id: delegated-access\n  config: { applicationId: app, admissionUrl: 'http://127.0.0.1:3002/api/agent/admission', origins: ['https://app.example'] }\n".to_owned(),
                "plugins.yml: plugin 1 (delegated-access): needs a browser-auth row, for the browser credentials",
            ),
            (
                "- id: browser-auth\n  config: { applicationId: app, issuer: i, audience: a, maxTokenAgeSeconds: 60, keys: [{ id: k, algorithm: ES256, publicKey: \"-----BEGIN PUBLIC KEY-----\\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEqpGddDfP9nDLMoBuifMhEQk+rlIi\\nCGEY39dsfLOLKrNAwxUwd0MxtnhxmWf6mVtKvk8IsW7nKYGJP5sp6eTDvw==\\n-----END PUBLIC KEY-----\\n\" }] }\n- id: delegated-access\n  config: { applicationId: app, admissionUrl: 'http://127.0.0.1:3002/api/agent/admission', origins: ['https://app.example'] }\n".to_owned(),
                "plugins.yml: plugin 2 (delegated-access): needs an application-http row, for the chats it admits",
            ),
            (
                "- name: server-auth\n  config: { applications: [] }\n- id: browser-auth\n  config: { applicationId: app, issuer: i, audience: a, maxTokenAgeSeconds: 60, keys: [{ id: k, algorithm: ES256, publicKey: \"-----BEGIN PUBLIC KEY-----\\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEqpGddDfP9nDLMoBuifMhEQk+rlIi\\nCGEY39dsfLOLKrNAwxUwd0MxtnhxmWf6mVtKvk8IsW7nKYGJP5sp6eTDvw==\\n-----END PUBLIC KEY-----\\n\" }] }\n- name: application-http\n  config: { path: /v1 }\n- id: delegated-access\n  config: { applicationId: app, admissionUrl: 'http://127.0.0.1:3002/api/agent/admission', origins: ['https://app.example'] }\n".to_owned(),
                "plugins.yml: plugin 4 (delegated-access): needs a server-auth row with \"karakaId\", \"signingKeyId\" and \"signingKeyCredential\", to sign its admission calls",
            ),
            (
                "- name: server-auth\n  config: { karakaId: local, signingKeyId: k, signingKeyCredential: K, applications: [] }\n- id: browser-auth\n  config: { applicationId: app, issuer: i, audience: a, maxTokenAgeSeconds: 60, keys: [{ id: k, algorithm: ES256, publicKey: \"-----BEGIN PUBLIC KEY-----\\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEqpGddDfP9nDLMoBuifMhEQk+rlIi\\nCGEY39dsfLOLKrNAwxUwd0MxtnhxmWf6mVtKvk8IsW7nKYGJP5sp6eTDvw==\\n-----END PUBLIC KEY-----\\n\" }] }\n- name: application-http\n  config: { path: /v1 }\n- id: delegated-access\n  config: { applicationId: app, admissionUrl: 'http://127.0.0.1:3002/api/agent/admission', origins: ['https://app.example'] }\n- id: delegated-access\n  config: { applicationId: app, admissionUrl: 'http://127.0.0.1:3002/api/agent/admission', origins: ['https://app.example'] }\n".to_owned(),
                "plugins.yml: plugin 5 (delegated-access): only one delegated-access row may be given",
            ),
            (
                "- id: approval\n  name: '@deepseek-ai/dsh-user-approval'\n  config: { policy: sometimes }\n".to_owned(),
                "plugins.yml: plugin 1 (@deepseek-ai/dsh-user-approval): approval policy must be one of \"ask\" or \"never\"",
            ),
            (
                "- id: approval\n  disabled: true\n".to_owned(),
                "plugins.yml: plugin 1 (approval): is part of Karaka's engine, which can't run without it",
            ),
            (
                "- id: approval\n- name: user-approval\n".to_owned(),
                "plugins.yml: plugin 2 (user-approval): only one approval row may be given",
            ),
            (
                "- id: approval\n  config: { policy: never, rules: [] }\n".to_owned(),
                "plugins.yml: plugin 1 (approval): unknown key \"rules\"; it may have policy",
            ),
            (
                "- id: delegated-access\n  config: { applicationId: app, admissionUrl: 'http://app.example/a', origins: ['https://app.example'] }\n".to_owned(),
                "plugins.yml: plugin 1 (delegated-access): Admission requires HTTPS or a loopback URL.",
            ),
            (
                "- id: delegated-access\n  config: { applicationId: app, admissionUrl: 'https://app.example/a', origins: ['https://app.example'], caFile: x }\n".to_owned(),
                "plugins.yml: plugin 1 (delegated-access): unknown key \"caFile\"; it may have applicationId, admissionUrl, origins, chatAgentId",
            ),
            (
                "- name: assessment-events\n  config: { applicationId: a, tenantId: t, issuer: i, audience: au, keyId: k, origins: ['https://app.example/'] }\n".to_owned(),
                "plugins.yml: plugin 1 (assessment-events): Exact browser origins are required.",
            ),
            (
                "- name: assessment-events\n  config: { tenantId: t, issuer: i, audience: au, keyId: k, origins: ['https://app.example'] }\n".to_owned(),
                "plugins.yml: plugin 1 (assessment-events) needs \"applicationId\"",
            ),
            (
                "- name: application-run-policy\n  config: { usageUrl: x }\n".to_owned(),
                "plugins.yml: plugin 1 (application-run-policy): Application policy configuration is incomplete.",
            ),
            (
                "- id: session-persistence-postgres\n- name: session-postgres\n".to_owned(),
                "plugins.yml: plugin 2 (session-postgres): only one session-postgres row may be given",
            ),
            (
                "- name: session-postgres\n  config: { database: x }\n".to_owned(),
                "plugins.yml: plugin 1 (session-postgres): unknown key \"database\"; it may have urlEnvironment, caEnvironment, caFile, schema, prefix, role, ssl",
            ),
            (
                format!("{CATALOG}- name: server-auth\n  config:\n    applications: [{{ id: other, chatCredential: C, toolCredential: T }}]\n{ENDPOINT}"),
                "plugins.yml: plugin 3 (@karaka-ai/mcp-application): application \"app\" isn't one of the server-auth row's applications",
            ),
        ] {
            assert_eq!(refused(&text), message, "{text}");
        }
    }
}
