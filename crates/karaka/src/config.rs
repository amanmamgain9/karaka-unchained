//! Which plugin to start and how to ask the model, read from environment
//! variables.
//!
//! These variables are a stopgap. They will move to the YAML config file,
//! whose sections fill the plugins' typed configs directly.

use std::path::PathBuf;

use karaka_anthropic::{
    AnthropicConfig, AnthropicPlugin, CacheMode, DeepSeekThinking, Profile, ThinkingDisplay,
};
use karaka_identity::{ApplicationId, ApplicationOwner, TenantId, UserId};
use karaka_kernel::DynPlugin;
use karaka_model::{Effort, ModelEntry, ModelsPlugin, RetryPolicyConfig};
use karaka_openai::{OpenAiConfig, OpenAiPlugin};
use karaka_webserver::WebServerConfig;

use crate::plugins::GlobalPlugins;
use crate::providers::ProviderRow;

/// Used when `KARAKA_MODEL` isn't set and the provider is Anthropic.
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";

/// Used when `KARAKA_MODEL` isn't set and the provider is DeepSeek. dsh's
/// default (`bundle/base/cordis.patch.yml:94`), the first model in
/// llm-deepseek's catalog (`models.ts:8`).
pub const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";

/// Everything `karaka ask` needs besides the question, and everything
/// `karaka chat` needs.
#[derive(Debug)]
pub struct Config {
    pub provider: Provider,
    /// The model's id at its provider.
    pub model: String,
    /// The deployment's persona prefix: the system prompt after the
    /// identity line.
    pub system: Option<String>,
    pub max_tokens: Option<u32>,
    pub effort: Option<Effort>,
    /// Where `chat` keeps its sessions, so a later chat carries on. Without
    /// it, a chat lives only as long as the process.
    pub sessions: Option<PathBuf>,
    /// The session `chat` runs in.
    pub session: Option<String>,
    /// A YAML file of agent presets (`presets.rs`). Without it, there are
    /// none.
    pub presets: Option<PathBuf>,
    /// The default preset; the file's first when unset.
    pub preset: Option<String>,
    /// A YAML file of global plugin rows (`plugins.rs`).
    pub plugins: Option<PathBuf>,
    /// Who owns the sessions this process opens: the application an
    /// application endpoint's tools are offered to.
    pub owner: Option<ApplicationOwner>,
    /// The other routes provider rows register, beside `provider`'s.
    pub more_providers: Vec<Provider>,
    /// The routes whose key nothing supplies, each with the message its
    /// calls are refused with.
    pub missing_credentials: Vec<(String, String)>,
    /// The global plugin rows `plugins` names, read once.
    pub global: GlobalPlugins,
    /// What a `--patch` file composed, beyond its global rows.
    pub patched: Option<Patched>,
}

/// What a `--patch` file says besides its global rows (`patch.rs`).
#[derive(Debug)]
pub struct Patched {
    /// The file, for errors.
    pub file: String,
    /// Where its relative paths are read from.
    pub base: PathBuf,
    /// The agent preset rows' configs, and the registry's default.
    pub presets: Vec<serde_json::Value>,
    pub default_preset: Option<String>,
    pub raw_sessions: bool,
    pub system_prompt: crate::patch::SystemPromptRow,
    pub host: String,
    pub port: u16,
}

/// The model provider, with its plugin's config. Kept apart from the plugin
/// itself so tests can look inside it.
#[derive(Debug)]
pub enum Provider {
    Anthropic(AnthropicConfig),
    /// DeepSeek, through the Anthropic crate's DeepSeek profile, as dsh v4
    /// talks to it.
    DeepSeek(AnthropicConfig),
    OpenAi(OpenAiConfig),
}

impl Provider {
    /// The route the provider's model is registered under.
    pub fn route(&self) -> &str {
        match self {
            Self::Anthropic(config) | Self::DeepSeek(config) => &config.route,
            Self::OpenAi(config) => &config.route,
        }
    }

    /// The provider's plugin, which registers its model. With
    /// `extensions`, the DeepSeek profile sends the DeepSeek
    /// request-extension registry's fields, as dsh's official DeepSeek
    /// adapter does; the other providers send none. With `missing`, the
    /// route is registered and refuses each call with it: nothing supplies
    /// its key.
    pub fn plugin(self, extensions: bool, missing: Option<&str>) -> Box<dyn DynPlugin> {
        match self {
            Self::Anthropic(config) | Self::DeepSeek(config) => {
                let deepseek = config.profile == Profile::DeepSeek;
                let mut plugin = AnthropicPlugin::new(config);
                if deepseek && extensions {
                    plugin = plugin.with_request_extensions();
                }
                if let Some(message) = missing {
                    plugin = plugin.with_missing_credential(message);
                }
                Box::new(plugin)
            }
            Self::OpenAi(config) => {
                let mut plugin = OpenAiPlugin::new(config);
                if let Some(message) = missing {
                    plugin = plugin.with_missing_credential(message);
                }
                Box::new(plugin)
            }
        }
    }
}

/// The model registry and every route's plugin: `provider`'s, then
/// `more`'s, each refusing its calls when `missing` names its route.
pub fn model_plugins(
    provider: Provider,
    more: Vec<Provider>,
    missing: &[(String, String)],
    extensions: bool,
) -> Vec<Box<dyn DynPlugin>> {
    let mut plugins: Vec<Box<dyn DynPlugin>> = vec![Box::new(ModelsPlugin)];
    for provider in std::iter::once(provider).chain(more) {
        let message = missing
            .iter()
            .find(|(route, _)| route == provider.route())
            .map(|(_, message)| message.as_str());
        plugins.push(provider.plugin(extensions, message));
    }
    plugins
}

/// The binary's own variables that say where requests go, which provider
/// rows say instead: Karaka's coinages, which neither dsh nor the vendors
/// read. Vendor names are left as dsh leaves them with its rows:
/// `DEEPSEEK_BASE_URL` is the DeepSeek row's fallback endpoint
/// (`llm-deepseek/src/config.ts:300`); `ANTHROPIC_BASE_URL` and
/// `OPENAI_BASE_URL` are read by no dsh row, since pi-ai always hands its
/// SDK clients the route's own `baseURL` (`api/anthropic-messages.js:756`),
/// so they are ignored, neither read nor refused.
const PROVIDER_VARIABLES: [&str; 7] = [
    "KARAKA_PROVIDER",
    "KARAKA_ROUTE",
    "KARAKA_MAX_TOKENS",
    "KARAKA_MAX_RETRIES",
    "ANTHROPIC_CACHE",
    "ANTHROPIC_THINKING_DISPLAY",
    "DEEPSEEK_THINKING",
];

/// The rows' routes: the first route as the default, `KARAKA_MODEL` or
/// its own default as the model, and the rest beside it.
type FromRows = (Provider, String, Vec<Provider>, Vec<(String, String)>);

fn from_rows(
    rows: &[ProviderRow],
    model: Option<String>,
    credential: &dyn Fn(&str) -> Option<String>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<FromRows, String> {
    let mut routes = rows.iter().flat_map(|row| row.routes.iter());
    let first = routes.next().ok_or("the provider rows register no route")?;
    let model = model.unwrap_or_else(|| first.default_model());
    let mut missing = Vec::new();
    let mut provider = |route: &crate::providers::RouteRow| {
        let (provider, message) = route.provider(credential, env);
        if let Some(message) = message {
            missing.push((route.route.clone(), message));
        }
        provider
    };
    let default = provider(first);
    let more: Vec<Provider> = routes.map(&mut provider).collect();
    Ok((default, model, more, missing))
}

impl Config {
    /// Reads every setting through `lookup`, which finds one environment
    /// variable. `main` passes the real environment; tests pass a fixed list,
    /// so they never change the process's own.
    ///
    /// A variable that is empty, or only spaces, counts as not set, as it
    /// would in a shell line like `OPENAI_API_KEY= karaka ask ...`.
    #[cfg(test)]
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        Self::from_env_with(&lookup, &lookup, None)
    }

    /// As [`from_env`](Self::from_env), with each provider row's
    /// `apiKeyEnv` resolved through `credential`, as dsh's adapters
    /// resolve theirs through the credentials.
    ///
    /// The plugins file `KARAKA_PLUGINS` names is read here, once. With a
    /// provider row in it, the rows say where requests go:
    /// `KARAKA_PROVIDER` and the provider variables are refused.
    pub fn from_env_with(
        lookup: &dyn Fn(&str) -> Option<String>,
        credential: &dyn Fn(&str) -> Option<String>,
        patch: Option<&std::path::Path>,
    ) -> Result<Self, String> {
        let var = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
        let mut sessions = var("KARAKA_SESSIONS").map(PathBuf::from);
        let (global, patched) = match patch {
            None => (
                match var("KARAKA_PLUGINS") {
                    Some(path) => crate::plugins::load(std::path::Path::new(&path))?,
                    None => GlobalPlugins::default(),
                },
                None,
            ),
            Some(path) => {
                let file = format!("--patch {}", path.display());
                // One place says what runs: the file, over the built-in rows.
                for name in [
                    "KARAKA_PLUGINS",
                    "KARAKA_PRESETS",
                    "KARAKA_PRESET",
                    "KARAKA_SESSIONS",
                    "KARAKA_SYSTEM",
                ] {
                    if var(name).is_some() {
                        return Err(format!(
                            "{name} is set, but {file} says what runs; unset {name}, or move \
                             what it names into the file"
                        ));
                    }
                }
                let patches = crate::patch::load(path)?;
                let home = karaka_launch_environment::resolve_dsh_home(None, &var);
                let rows = crate::patch::apply(
                    crate::patch::builtin_rows(&var, &home),
                    &patches,
                    &mut |line| eprintln!("karaka: {file}: {line}"),
                );
                let composed = crate::patch::compose(&rows, &file, &home)?;
                sessions = composed.sessions;
                (
                    composed.global,
                    Some(Patched {
                        file,
                        // dsh resolves a preset's includes from the
                        // registry's base, the profile's directory.
                        base: PathBuf::from(crate::patch::profile_dir(&home)),
                        presets: composed.presets,
                        default_preset: composed.default_preset,
                        raw_sessions: composed.raw_sessions,
                        system_prompt: composed.system_prompt,
                        host: composed.host,
                        port: composed.port,
                    }),
                )
            }
        };
        if let Some(row) = global.providers.first() {
            for name in PROVIDER_VARIABLES {
                if var(name).is_some() {
                    return Err(format!(
                        "{name} is set, but {} configures the model providers; with provider \
                         rows only the rows say where requests go, so unset {name}",
                        row.at
                    ));
                }
            }
        }

        let model = var("KARAKA_MODEL");
        let provider = var("KARAKA_PROVIDER");
        let provider = provider.as_deref().unwrap_or("anthropic");
        // The provider's own name unless set, so `KARAKA_ROUTE=deepseek`
        // only needs saying when it helps someone read the setup.
        let route = var("KARAKA_ROUTE").unwrap_or_else(|| provider.to_owned());
        // The provider's retry policy: dsh's default, or as many retries of
        // transient failures as this says. 0 turns retries off.
        let retry_policy = match var("KARAKA_MAX_RETRIES") {
            None => None,
            Some(text) => Some(RetryPolicyConfig {
                max_retries: Some(text.trim().parse::<u64>().map_err(|_| {
                    format!(
                        "KARAKA_MAX_RETRIES is \"{text}\", but it must be a whole number, such as 0 or 5"
                    )
                })?),
                ..RetryPolicyConfig::default()
            }),
        };
        let rows = (!global.providers.is_empty()).then_some(&global.providers);
        let (provider, model, more_providers, missing_credentials) = if let Some(rows) = rows {
            from_rows(rows, model, credential, &var)?
        } else {
            let (provider, model) = match provider {
                "anthropic" => {
                    let api_key = var("ANTHROPIC_API_KEY").ok_or(
                    "ANTHROPIC_API_KEY is not set. The anthropic provider needs it to call the API.",
                )?;
                    let thinking_display = match var("ANTHROPIC_THINKING_DISPLAY") {
                        Some(value) => choice(
                            "ANTHROPIC_THINKING_DISPLAY",
                            &value,
                            &[
                                ("summarized", ThinkingDisplay::Summarized),
                                ("omitted", ThinkingDisplay::Omitted),
                            ],
                        )?,
                        // The answer printer shows reasoning, dimmed, so ask for
                        // reasoning it can show. Anthropic's own default sends
                        // it empty.
                        None => ThinkingDisplay::Summarized,
                    };
                    let cache = match var("ANTHROPIC_CACHE") {
                        Some(value) => choice(
                            "ANTHROPIC_CACHE",
                            &value,
                            &[
                                ("short", CacheMode::Short),
                                ("long", CacheMode::Long),
                                ("off", CacheMode::Off),
                            ],
                        )?,
                        None => CacheMode::default(),
                    };
                    let config = AnthropicConfig {
                        route,
                        api_key,
                        base_url: var("ANTHROPIC_BASE_URL"),
                        // The request carries `KARAKA_MAX_TOKENS` and
                        // `KARAKA_EFFORT` itself.
                        default_max_tokens: None,
                        default_effort: None,
                        thinking_display: Some(thinking_display),
                        cache,
                        profile: Profile::Anthropic,
                        thinking: None,
                        retry_policy: retry_policy.clone(),
                        models: None,
                        default_context_window: None,
                    };
                    let model = model.unwrap_or_else(|| DEFAULT_ANTHROPIC_MODEL.to_owned());
                    (Provider::Anthropic(config), model)
                }
                "deepseek" => {
                    let api_key = var("DEEPSEEK_API_KEY").ok_or(
                    "DEEPSEEK_API_KEY is not set. The deepseek provider needs it to call the API.",
                )?;
                    // Unset leaves thinking on, as in dsh.
                    let thinking = match var("DEEPSEEK_THINKING") {
                        Some(value) => Some(choice(
                            "DEEPSEEK_THINKING",
                            &value,
                            &[
                                ("enabled", DeepSeekThinking::Enabled),
                                ("disabled", DeepSeekThinking::Disabled),
                            ],
                        )?),
                        None => None,
                    };
                    let config = AnthropicConfig {
                        route,
                        api_key,
                        // dsh reads the same variable (`config.ts:118`).
                        base_url: var("DEEPSEEK_BASE_URL"),
                        // The request carries `KARAKA_MAX_TOKENS` and
                        // `KARAKA_EFFORT` itself. Without them, DeepSeek's
                        // profile sends dsh's defaults: 256,000 and high.
                        default_max_tokens: None,
                        default_effort: None,
                        thinking_display: None,
                        cache: CacheMode::default(),
                        profile: Profile::DeepSeek,
                        thinking,
                        retry_policy: retry_policy.clone(),
                        models: None,
                        default_context_window: None,
                    };
                    let model = model.unwrap_or_else(|| DEFAULT_DEEPSEEK_MODEL.to_owned());
                    (Provider::DeepSeek(config), model)
                }
                "openai" => {
                    let base_url = var("OPENAI_BASE_URL").ok_or(
                    "OPENAI_BASE_URL is not set. It is the server's URL before /chat/completions, for example:\n  \
                     OpenAI:   https://api.openai.com/v1\n  \
                     DeepSeek: https://api.deepseek.com\n  \
                     Ollama:   http://localhost:11434/v1",
                )?;
                    // Each OpenAI-compatible server has its own models, so there
                    // is no default that would work everywhere.
                    let model = model.ok_or(
                    "KARAKA_MODEL is not set. The openai provider has no default model, so name the one the server should run.",
                )?;
                    let config = OpenAiConfig {
                        route,
                        base_url,
                        api_key: var("OPENAI_API_KEY"),
                        default_effort: None,
                        thinking: None,
                        max_tokens_field: Default::default(),
                        system_messages_in_history: false,
                        retry_policy: retry_policy.clone(),
                        // The one model this setup names is the one the route
                        // serves, as a dsh route lists its models. pi-ai's
                        // catalog still sizes it when it knows it; otherwise it
                        // gets pi-ai's guess, 262,144.
                        models: vec![ModelEntry::new(model.clone())],
                        default_context_window: None,
                    };
                    (Provider::OpenAi(config), model)
                }
                other => {
                    return Err(format!(
                        "KARAKA_PROVIDER is \"{other}\", but it must be \"anthropic\", \"deepseek\" or \"openai\""
                    ));
                }
            };
            (provider, model, Vec::new(), Vec::new())
        };

        let max_tokens = match var("KARAKA_MAX_TOKENS") {
            None => None,
            Some(text) => Some(
                text.trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|&tokens| tokens > 0)
                    .ok_or_else(|| {
                        format!(
                            "KARAKA_MAX_TOKENS is \"{text}\", but it must be a whole number above 0, such as 4096"
                        )
                    })?,
            ),
        };

        let efforts = [
            ("low", Effort::Low),
            ("medium", Effort::Medium),
            ("high", Effort::High),
            ("xhigh", Effort::XHigh),
            ("max", Effort::Max),
        ];
        let mut effort = match var("KARAKA_EFFORT") {
            None => None,
            Some(value) => Some(choice("KARAKA_EFFORT", &value, &efforts)?),
        };
        // The deployment's default selection, as dsh's
        // `agent-default-model` row gives it: a registered route, its
        // model and effort, in place of the variables.
        let (mut provider, mut more_providers) = (provider, more_providers);
        let mut model = model;
        if let Some((row, at)) = &global.default_model {
            for name in ["KARAKA_MODEL", "KARAKA_EFFORT"] {
                // The built-in row computes its model from KARAKA_MODEL, as
                // the profile does.
                let computed = global.default_model_builtin && name == "KARAKA_MODEL";
                if var(name).is_some() && !computed {
                    return Err(format!(
                        "{name} is set, but {at} names the default model; unset {name}"
                    ));
                }
            }
            if provider.route() != row.provider {
                let Some(found) = more_providers
                    .iter()
                    .position(|candidate| candidate.route() == row.provider)
                else {
                    let routes: Vec<&str> = std::iter::once(provider.route())
                        .chain(more_providers.iter().map(Provider::route))
                        .collect();
                    return Err(format!(
                        "{at}: no model is registered under the route \"{}\"; the routes are: {}",
                        row.provider,
                        routes.join(", ")
                    ));
                };
                provider = std::mem::replace(&mut more_providers[found], provider);
            }
            model = row.model.clone();
            effort = match &row.reasoning_effort {
                None => None,
                Some(value) => Some(
                    choice("reasoningEffort", value, &efforts)
                        .map_err(|error| format!("{at}: {error}"))?,
                ),
            };
        }

        // The global servers moved into the plugins file.
        if var("KARAKA_MCP_SERVERS").is_some() {
            return Err("KARAKA_MCP_SERVERS is no longer read: list its servers as mcp-client rows in the file KARAKA_PLUGINS names".into());
        }
        // The owner of the run's session. Karaka's own: neither Karaka's
        // TypeScript identity nor dsh reads these. `KARAKA_USER_ID`, which
        // only the binary reads, asks for an owner; the other two are Play
        // This Life's names for its application and tenant, which its
        // environment sets for other rows, so alone they ask for nothing.
        const OWNER: [&str; 3] = [
            "KARAKA_APPLICATION_ID",
            "KARAKA_TENANT_ID",
            "KARAKA_USER_ID",
        ];
        let owner = match OWNER.map(|name| var(name).map(|value| value.trim().to_owned())) {
            [Some(application), Some(tenant), Some(user)] => Some(ApplicationOwner {
                application_id: ApplicationId::new(application),
                tenant_id: TenantId::new(tenant),
                user_id: UserId::new(user),
            }),
            [_, _, None] => None,
            given => {
                let missing: Vec<&str> = OWNER
                    .iter()
                    .zip(&given)
                    .filter(|(_, value)| value.is_none())
                    .map(|(name, _)| *name)
                    .collect();
                return Err(format!(
                    "KARAKA_USER_ID names the owner of the run's session with \
                     KARAKA_APPLICATION_ID and KARAKA_TENANT_ID, so it needs both; {} {} not set",
                    missing.join(" and "),
                    if missing.len() == 1 { "is" } else { "are" }
                ));
            }
        };

        Ok(Self {
            provider,
            model,
            system: var("KARAKA_SYSTEM"),
            max_tokens,
            effort,
            sessions,
            session: var("KARAKA_SESSION"),
            presets: var("KARAKA_PRESETS").map(PathBuf::from),
            preset: var("KARAKA_PRESET"),
            plugins: var("KARAKA_PLUGINS").map(PathBuf::from),
            owner,
            more_providers,
            missing_credentials,
            global,
            patched,
        })
    }
}

/// Where `serve` listens: `KARAKA_HOST` and `KARAKA_PORT`, by default
/// `127.0.0.1` and 8787, as Karaka's own profile sets its webserver row.
///
/// # Errors
///
/// A host that isn't one concrete address, in dsh's words, or a port that
/// isn't one.
pub fn listen(lookup: impl Fn(&str) -> Option<String>) -> Result<WebServerConfig, String> {
    let var = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
    let host =
        var("KARAKA_HOST").map_or_else(|| "127.0.0.1".to_owned(), |host| host.trim().to_owned());
    let port = match var("KARAKA_PORT") {
        None => 8787,
        Some(text) => text.trim().parse::<u16>().map_err(|_| {
            format!("KARAKA_PORT is \"{text}\", but it must be a port number from 0 to 65535")
        })?,
    };
    WebServerConfig::new(host, port)
}

/// The value matching `text` among `options`, for a variable that takes one
/// of a few names. The error lists them all.
fn choice<T: Copy>(variable: &str, text: &str, options: &[(&str, T)]) -> Result<T, String> {
    let wanted = text.trim();
    options
        .iter()
        .find(|(name, _)| *name == wanted)
        .map(|&(_, value)| value)
        .ok_or_else(|| {
            let names: Vec<&str> = options.iter().map(|&(name, _)| name).collect();
            let (last, rest) = names.split_last().expect("there is always an option");
            format!(
                "{variable} is \"{text}\", but it must be {} or {last}",
                rest.join(", ")
            )
        })
}

#[cfg(test)]
mod tests {
    use karaka_anthropic::{CacheMode, DeepSeekThinking, Profile, ThinkingDisplay};
    use karaka_model::Effort;

    use super::{Config, Provider};

    /// Reads the config from `vars` alone, as if they were the whole
    /// environment.
    fn config(vars: &[(&str, &str)]) -> Result<Config, String> {
        Config::from_env(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        })
    }

    #[test]
    fn anthropic_is_the_default_and_needs_only_a_key() {
        let config = config(&[("ANTHROPIC_API_KEY", "sk-test")]).expect("the config reads");
        let Provider::Anthropic(anthropic) = &config.provider else {
            panic!("expected anthropic, got {config:?}");
        };
        assert_eq!(anthropic.api_key, "sk-test");
        assert_eq!(anthropic.base_url, None);
        assert_eq!(config.provider.route(), "anthropic");
        assert_eq!(config.model, "claude-opus-5-5");
        assert_eq!(config.system, None);
        assert_eq!(config.max_tokens, None);
        assert_eq!(config.effort, None);
        // Summaries by default, so the dimmed reasoning has text in it.
        assert_eq!(
            anthropic.thinking_display,
            Some(ThinkingDisplay::Summarized)
        );
        assert_eq!(anthropic.cache, CacheMode::Short);
    }

    #[test]
    fn every_anthropic_setting_is_read() {
        let config = config(&[
            ("KARAKA_PROVIDER", "anthropic"),
            ("KARAKA_MODEL", "claude-test"),
            ("KARAKA_SYSTEM", "Be brief."),
            ("KARAKA_MAX_TOKENS", "4096"),
            ("ANTHROPIC_API_KEY", "sk-test"),
            ("ANTHROPIC_BASE_URL", "http://localhost:8080"),
            ("KARAKA_EFFORT", "xhigh"),
            ("ANTHROPIC_THINKING_DISPLAY", "omitted"),
            ("ANTHROPIC_CACHE", "long"),
        ])
        .expect("the config reads");
        let Provider::Anthropic(anthropic) = &config.provider else {
            panic!("expected anthropic, got {config:?}");
        };
        assert_eq!(anthropic.base_url.as_deref(), Some("http://localhost:8080"));
        assert_eq!(anthropic.thinking_display, Some(ThinkingDisplay::Omitted));
        assert_eq!(anthropic.cache, CacheMode::Long);
        assert_eq!(config.model, "claude-test");
        assert_eq!(config.system.as_deref(), Some("Be brief."));
        assert_eq!(config.max_tokens, Some(4096));
        assert_eq!(config.effort, Some(Effort::XHigh));
    }

    #[test]
    fn every_effort_level_is_read_by_name() {
        let levels = [
            ("low", Effort::Low),
            ("medium", Effort::Medium),
            ("high", Effort::High),
            ("xhigh", Effort::XHigh),
            ("max", Effort::Max),
        ];
        for (name, effort) in levels {
            let config = config(&[("ANTHROPIC_API_KEY", "k"), ("KARAKA_EFFORT", name)])
                .expect("the config reads");
            assert_eq!(config.effort, Some(effort), "{name}");
        }
    }

    #[test]
    fn the_effort_applies_to_openai_too() {
        let config = config(&[
            ("KARAKA_PROVIDER", "openai"),
            ("KARAKA_MODEL", "deepseek-test"),
            ("OPENAI_BASE_URL", "https://api.deepseek.com"),
            ("KARAKA_EFFORT", "max"),
        ])
        .expect("the config reads");
        assert_eq!(config.effort, Some(Effort::Max));
    }

    #[test]
    fn an_unknown_effort_lists_the_levels() {
        let error = config(&[("ANTHROPIC_API_KEY", "k"), ("KARAKA_EFFORT", "huge")])
            .expect_err("the config is rejected");
        assert_eq!(
            error,
            "KARAKA_EFFORT is \"huge\", but it must be low, medium, high, xhigh or max"
        );
    }

    #[test]
    fn caching_can_be_turned_off() {
        let config = config(&[("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_CACHE", "off")])
            .expect("the config reads");
        let Provider::Anthropic(anthropic) = &config.provider else {
            panic!("expected anthropic, got {config:?}");
        };
        assert_eq!(anthropic.cache, CacheMode::Off);
    }

    #[test]
    fn unknown_anthropic_choices_are_rejected() {
        let error = config(&[
            ("ANTHROPIC_API_KEY", "k"),
            ("ANTHROPIC_THINKING_DISPLAY", "full"),
        ])
        .expect_err("the config is rejected");
        assert_eq!(
            error,
            "ANTHROPIC_THINKING_DISPLAY is \"full\", but it must be summarized or omitted"
        );

        let error = config(&[("ANTHROPIC_API_KEY", "k"), ("ANTHROPIC_CACHE", "forever")])
            .expect_err("the config is rejected");
        assert_eq!(
            error,
            "ANTHROPIC_CACHE is \"forever\", but it must be short, long or off"
        );
    }

    #[test]
    fn a_missing_anthropic_key_is_named() {
        let error = config(&[]).expect_err("the config is rejected");
        assert!(error.starts_with("ANTHROPIC_API_KEY is not set"), "{error}");
    }

    #[test]
    fn an_empty_variable_counts_as_not_set() {
        let error = config(&[("ANTHROPIC_API_KEY", "")]).expect_err("the config is rejected");
        assert!(error.starts_with("ANTHROPIC_API_KEY is not set"), "{error}");
    }

    #[test]
    fn openai_needs_a_base_url_and_a_model_but_no_key() {
        let config = config(&[
            ("KARAKA_PROVIDER", "openai"),
            ("KARAKA_MODEL", "llama3"),
            ("OPENAI_BASE_URL", "http://localhost:11434/v1"),
        ])
        .expect("the config reads");
        let Provider::OpenAi(openai) = &config.provider else {
            panic!("expected openai, got {config:?}");
        };
        assert_eq!(openai.base_url, "http://localhost:11434/v1");
        assert_eq!(openai.api_key, None);
        assert_eq!(config.model, "llama3");
        // With no route set, the route is the provider's name.
        assert_eq!(config.provider.route(), "openai");
    }

    #[test]
    fn a_route_names_the_provider_it_is_set_for() {
        let deepseek = config(&[
            ("KARAKA_PROVIDER", "openai"),
            ("KARAKA_ROUTE", "deepseek"),
            ("KARAKA_MODEL", "deepseek-chat"),
            ("OPENAI_BASE_URL", "https://api.deepseek.com"),
        ])
        .expect("the config reads");
        assert_eq!(deepseek.provider.route(), "deepseek");

        let team = config(&[("ANTHROPIC_API_KEY", "k"), ("KARAKA_ROUTE", "team")])
            .expect("the config reads");
        assert_eq!(team.provider.route(), "team");
    }

    #[test]
    fn the_plugins_are_the_registry_and_the_provider() {
        let config = config(&[("ANTHROPIC_API_KEY", "k"), ("KARAKA_ROUTE", "team")])
            .expect("the config reads");
        let names: Vec<String> = super::model_plugins(config.provider, Vec::new(), &[], false)
            .iter()
            .map(|plugin| plugin.name().to_owned())
            .collect();
        assert_eq!(names, ["models", "team"]);
    }

    #[test]
    fn openai_reads_its_key_when_set() {
        let config = config(&[
            ("KARAKA_PROVIDER", "openai"),
            ("KARAKA_MODEL", "gpt-test"),
            ("OPENAI_BASE_URL", "https://api.openai.com/v1"),
            ("OPENAI_API_KEY", "sk-test"),
        ])
        .expect("the config reads");
        let Provider::OpenAi(openai) = &config.provider else {
            panic!("expected openai, got {config:?}");
        };
        assert_eq!(openai.api_key.as_deref(), Some("sk-test"));
    }

    #[test]
    fn a_missing_openai_base_url_shows_examples() {
        let error = config(&[("KARAKA_PROVIDER", "openai"), ("KARAKA_MODEL", "m")])
            .expect_err("the config is rejected");
        assert!(error.starts_with("OPENAI_BASE_URL is not set"), "{error}");
        assert!(error.contains("https://api.openai.com/v1"), "{error}");
        assert!(error.contains("https://api.deepseek.com"), "{error}");
        assert!(error.contains("http://localhost:11434/v1"), "{error}");
    }

    #[test]
    fn openai_has_no_default_model() {
        let error = config(&[
            ("KARAKA_PROVIDER", "openai"),
            ("OPENAI_BASE_URL", "http://localhost:11434/v1"),
        ])
        .expect_err("the config is rejected");
        assert!(error.starts_with("KARAKA_MODEL is not set"), "{error}");
    }

    #[test]
    fn an_unknown_provider_is_rejected() {
        let error = config(&[("KARAKA_PROVIDER", "gemini")]).expect_err("the config is rejected");
        assert_eq!(
            error,
            "KARAKA_PROVIDER is \"gemini\", but it must be \"anthropic\", \"deepseek\" or \"openai\""
        );
    }

    #[test]
    fn max_retries_sets_the_providers_retry_policy() {
        let limited = config(&[("ANTHROPIC_API_KEY", "k"), ("KARAKA_MAX_RETRIES", "0")])
            .expect("the config reads");
        let Provider::Anthropic(anthropic) = limited.provider else {
            panic!("expected anthropic");
        };
        assert_eq!(
            anthropic.retry_policy.and_then(|policy| policy.max_retries),
            Some(0)
        );
        let unset = Config::from_env(|name| (name == "ANTHROPIC_API_KEY").then(|| "k".into()))
            .expect("the config reads");
        let Provider::Anthropic(anthropic) = unset.provider else {
            panic!("expected anthropic");
        };
        assert_eq!(anthropic.retry_policy, None);
        let error = config(&[("ANTHROPIC_API_KEY", "k"), ("KARAKA_MAX_RETRIES", "lots")])
            .expect_err("not a number");
        assert!(
            error.starts_with("KARAKA_MAX_RETRIES is \"lots\""),
            "{error}"
        );
    }

    #[test]
    fn max_tokens_must_be_a_positive_number() {
        for bad in ["lots", "-1", "0", "1.5"] {
            let error = config(&[("ANTHROPIC_API_KEY", "k"), ("KARAKA_MAX_TOKENS", bad)])
                .expect_err("the config is rejected");
            assert!(error.starts_with("KARAKA_MAX_TOKENS is"), "{bad}: {error}");
        }
    }

    #[test]
    fn debug_output_leaves_out_the_keys() {
        let config = config(&[("ANTHROPIC_API_KEY", "sk-secret")]).expect("the config reads");
        assert!(!format!("{config:?}").contains("sk-secret"));
    }

    #[test]
    fn deepseek_needs_only_a_key_and_speaks_the_messages_format() {
        let config = config(&[
            ("KARAKA_PROVIDER", "deepseek"),
            ("DEEPSEEK_API_KEY", "sk-test"),
        ])
        .expect("the config reads");
        let Provider::DeepSeek(deepseek) = &config.provider else {
            panic!("expected deepseek, got {config:?}");
        };
        assert_eq!(deepseek.profile, Profile::DeepSeek);
        assert_eq!(deepseek.api_key, "sk-test");
        assert_eq!(deepseek.base_url, None);
        assert_eq!(deepseek.thinking, None);
        assert_eq!(deepseek.thinking_display, None);
        assert_eq!(deepseek.default_max_tokens, None);
        assert_eq!(config.provider.route(), "deepseek");
        assert_eq!(config.model, "deepseek-flash");
    }

    #[test]
    fn every_deepseek_setting_is_read() {
        let config = config(&[
            ("KARAKA_PROVIDER", "deepseek"),
            ("KARAKA_ROUTE", "deepseek-team"),
            ("KARAKA_MODEL", "deepseek-v4-pro"),
            ("KARAKA_MAX_TOKENS", "393216"),
            ("KARAKA_EFFORT", "max"),
            ("DEEPSEEK_API_KEY", "sk-test"),
            ("DEEPSEEK_BASE_URL", "http://localhost:8080/anthropic"),
            ("DEEPSEEK_THINKING", "disabled"),
        ])
        .expect("the config reads");
        let Provider::DeepSeek(deepseek) = &config.provider else {
            panic!("expected deepseek, got {config:?}");
        };
        assert_eq!(
            deepseek.base_url.as_deref(),
            Some("http://localhost:8080/anthropic")
        );
        assert_eq!(deepseek.thinking, Some(DeepSeekThinking::Disabled));
        assert_eq!(config.provider.route(), "deepseek-team");
        assert_eq!(config.model, "deepseek-v4-pro");
        assert_eq!(config.max_tokens, Some(393_216));
        assert_eq!(config.effort, Some(Effort::Max));
    }

    #[test]
    fn a_missing_deepseek_key_is_named() {
        let error = config(&[("KARAKA_PROVIDER", "deepseek")]).expect_err("the config is rejected");
        assert!(error.starts_with("DEEPSEEK_API_KEY is not set"), "{error}");
    }

    #[test]
    fn an_unknown_deepseek_thinking_setting_is_rejected() {
        let error = config(&[
            ("KARAKA_PROVIDER", "deepseek"),
            ("DEEPSEEK_API_KEY", "k"),
            ("DEEPSEEK_THINKING", "on"),
        ])
        .expect_err("the config is rejected");
        assert_eq!(
            error,
            "DEEPSEEK_THINKING is \"on\", but it must be enabled or disabled"
        );
    }

    #[test]
    fn the_deepseek_plugin_is_named_after_its_route() {
        let config = config(&[("KARAKA_PROVIDER", "deepseek"), ("DEEPSEEK_API_KEY", "k")])
            .expect("the config reads");
        let names: Vec<String> = super::model_plugins(config.provider, Vec::new(), &[], false)
            .iter()
            .map(|plugin| plugin.name().to_owned())
            .collect();
        assert_eq!(names, ["models", "deepseek"]);
    }

    #[test]
    fn debug_output_leaves_out_the_deepseek_key() {
        let config = config(&[
            ("KARAKA_PROVIDER", "deepseek"),
            ("DEEPSEEK_API_KEY", "sk-secret"),
        ])
        .expect("the config reads");
        assert!(!format!("{config:?}").contains("sk-secret"));
    }

    #[test]
    fn the_sessions_owner_takes_all_three_ids_and_only_the_user_asks_for_one() {
        let key = ("ANTHROPIC_API_KEY", "k");
        assert_eq!(config(&[key]).unwrap().owner, None);
        let owner = config(&[
            key,
            ("KARAKA_APPLICATION_ID", "play-this-life"),
            ("KARAKA_TENANT_ID", "tenant"),
            ("KARAKA_USER_ID", "user"),
        ])
        .unwrap()
        .owner
        .unwrap();
        assert_eq!(owner.application_id.as_str(), "play-this-life");
        assert_eq!(owner.tenant_id.as_str(), "tenant");
        assert_eq!(owner.user_id.as_str(), "user");
        // Play This Life's environment sets these two for its rows; alone
        // they name no owner.
        for given in [
            &[("KARAKA_APPLICATION_ID", "play-this-life")][..],
            &[("KARAKA_APPLICATION_ID", "a"), ("KARAKA_TENANT_ID", "t")],
        ] {
            let mut settings = vec![key];
            settings.extend_from_slice(given);
            assert_eq!(config(&settings).unwrap().owner, None);
        }
        assert_eq!(
            config(&[key, ("KARAKA_USER_ID", "user")]).unwrap_err(),
            "KARAKA_USER_ID names the owner of the run's session with KARAKA_APPLICATION_ID and KARAKA_TENANT_ID, so it needs both; KARAKA_APPLICATION_ID and KARAKA_TENANT_ID are not set"
        );
        assert_eq!(
            config(&[key, ("KARAKA_APPLICATION_ID", "a"), ("KARAKA_USER_ID", "u")]).unwrap_err(),
            "KARAKA_USER_ID names the owner of the run's session with KARAKA_APPLICATION_ID and KARAKA_TENANT_ID, so it needs both; KARAKA_TENANT_ID is not set"
        );
    }

    #[test]
    fn the_old_servers_variable_is_refused() {
        assert_eq!(
            config(&[
                ("ANTHROPIC_API_KEY", "k"),
                ("KARAKA_MCP_SERVERS", "servers.yml")
            ])
            .unwrap_err(),
            "KARAKA_MCP_SERVERS is no longer read: list its servers as mcp-client rows in the file KARAKA_PLUGINS names"
        );
    }

    #[test]
    fn serve_listens_on_karakas_defaults_or_the_variables() {
        use super::listen;
        let read = |vars: &'static [(&'static str, &'static str)]| {
            listen(move |name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            })
        };
        let default = read(&[]).unwrap();
        assert_eq!((default.host(), default.port()), ("127.0.0.1", 8787));
        let set = read(&[("KARAKA_HOST", "::1"), ("KARAKA_PORT", "0")]).unwrap();
        assert_eq!((set.host(), set.port()), ("::1", 0));
        assert_eq!(
            read(&[("KARAKA_PORT", "70000")]).unwrap_err(),
            "KARAKA_PORT is \"70000\", but it must be a port number from 0 to 65535"
        );
        assert!(
            read(&[("KARAKA_HOST", "0.0.0.0")])
                .unwrap_err()
                .contains("is an unspecified (wildcard) address")
        );
    }
}
