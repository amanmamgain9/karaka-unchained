//! A dsh patch file, `--patch <file>`, over the binary's built-in rows, as
//! dsh's CLI composes a profile's rows and a `--patch` overlay. (dsh:
//! `loadOverlayPatches` and `parsePatchList`, `boot/app-boot/src/index.ts:
//! 520-583`; `applyEntryPatches`, `vendor/include/src/index.ts:57-118`.)
//!
//! The built-in rows play the part of Karaka's TypeScript profile
//! (`packages/karaka/agent/cordis.patch.yml`): the same ids and package
//! names, each with the config the profile computes, computed here from the
//! same variables, so a file written for that profile patches them.
//!
//! - **The file** is a top-level YAML list of patch entries.
//! - **A patch with `insert`** appends its rows at the root, or, with an
//!   `id`, to that group's rows. Inserted rows are indexed at once, so a
//!   later patch may target them.
//! - **Any other patch** needs an `id`, and sets each of its fields on the
//!   row with that id, replacing the field whole (`config` too, not merged).
//!   A patch whose `name` differs from the row's, or whose row is missing,
//!   is warned about and skipped.
//! - **`!!js` values** need a JavaScript engine: each is refused, with its
//!   line and column.
//! - **A row named by a file path** (`./…`, `../…`, absolute), which dsh
//!   imports as a module, is refused, naming the row.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use yaml_rust2::YamlLoader;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::Marker;

use crate::plugins::GlobalPlugins;
use crate::presets::json;

/// One composed run of the patch file over the built-in rows.
#[derive(Debug)]
pub struct Composition {
    pub global: GlobalPlugins,
    /// The agent preset rows' configs, in order, and the registry's default.
    pub presets: Vec<Value>,
    pub default_preset: Option<String>,
    /// Where the sessions are kept, from the `sessions` row: `None` when it
    /// is turned off.
    pub sessions: Option<PathBuf>,
    /// Whether the session logs are raw lines (`compression: none`).
    pub raw_sessions: bool,
    /// The `system-prompt` row's config.
    pub system_prompt: SystemPromptRow,
    /// The `webserver` row's address.
    pub host: String,
    pub port: u16,
}

/// What the `system-prompt` row says. (dsh: `system-prompt`'s config.)
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemPromptRow {
    pub include_harness_identity: Option<bool>,
    pub include_runtime_context: Option<bool>,
    pub persona_prefix: Option<String>,
}

/// Reads the patch file at `path`. (dsh: `loadOverlayPatches`.)
///
/// # Errors
///
/// A file that can't be read, isn't YAML, holds a `!!js` value, isn't a
/// list of mappings, or names a row by a file path; each in dsh's words
/// where dsh has them.
pub fn load(path: &Path) -> Result<Vec<Value>, String> {
    let file = path.display().to_string();
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read overlay {file}: {error}"))?;
    parse(&text, &file)
}

/// [`load`] for the file's `text`; `file` names it in errors.
pub fn parse(text: &str, file: &str) -> Result<Vec<Value>, String> {
    check_no_js(text, file)?;
    let documents = YamlLoader::load_from_str(text)
        .map_err(|error| format!("failed to parse overlay {file}: {error}"))?;
    let Some(Value::Array(patches)) = documents.first().map(json) else {
        return Err(format!(
            "overlay {file} must be a top-level YAML array of loader patch entries"
        ));
    };
    for (index, patch) in patches.iter().enumerate() {
        if !patch.is_object() {
            return Err(format!(
                "overlay entry {} in {file} must be a mapping (a loader patch entry)",
                index + 1
            ));
        }
    }
    Ok(patches)
}

/// An included file's rows: a top-level list of entries, YAML or JSON.
/// (dsh: `Include.read`, `vendor/include/src/index.ts:212-232`.)
///
/// # Errors
///
/// A `!!js` value, a file that doesn't parse, or one that isn't a list.
pub fn entry_list(text: &str, file: &str) -> Result<Vec<Value>, String> {
    check_no_js(text, file)?;
    let documents =
        YamlLoader::load_from_str(text).map_err(|error| format!("{file}: not YAML: {error}"))?;
    match documents.first().map(json) {
        Some(Value::Array(rows)) => Ok(rows),
        _ => Err(format!(
            "config file must be a top-level array of entries: {file}"
        )),
    }
}

/// Refuses every `!!js` scalar, with where it is.
fn check_no_js(text: &str, file: &str) -> Result<(), String> {
    struct Js(Vec<(Marker, String)>);
    impl MarkedEventReceiver for Js {
        fn on_event(&mut self, event: Event, mark: Marker) {
            if let Event::Scalar(value, _, _, Some(tag)) = event
                && tag.handle == "tag:yaml.org,2002:"
                && tag.suffix == "js"
            {
                self.0.push((mark, value));
            }
        }
    }
    let mut found = Js(Vec::new());
    // A parse error is reported by the real parse that follows.
    let _ = Parser::new_from_str(text).load(&mut found, true);
    let Some((mark, value)) = found.0.first() else {
        return Ok(());
    };
    let more = match found.0.len() {
        1 => String::new(),
        n => format!(" (and {} more)", n - 1),
    };
    Err(format!(
        "{file}: line {}, column {}: the !!js value `{}` needs a JavaScript engine, which Karaka \
         doesn't have; write the value it computes{more}",
        mark.line(),
        mark.col(),
        value.trim()
    ))
}

/// dsh's patch algorithm over `rows`. A patch that can't apply is told to
/// `warn` and skipped. (dsh: `applyEntryPatches`.)
pub fn apply(mut rows: Vec<Value>, patches: &[Value], warn: &mut dyn FnMut(&str)) -> Vec<Value> {
    for patch in patches {
        let Value::Object(patch) = patch else {
            continue;
        };
        let id = patch.get("id").and_then(Value::as_str).map(str::to_owned);
        if let Some(insert) = patch.get("insert") {
            let inserted = insert.as_array().cloned().unwrap_or_default();
            match &id {
                Some(id) => match find(&mut rows, id) {
                    None => warn(&format!("patch insert: entry \"{id}\" not found")),
                    Some(target) if target.get("group") != Some(&Value::Bool(true)) => {
                        warn(&format!("patch insert: entry \"{id}\" is not a group"));
                    }
                    Some(target) => {
                        let config = target
                            .entry("config")
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if !config.is_array() {
                            *config = Value::Array(Vec::new());
                        }
                        if let Value::Array(children) = config {
                            children.extend(inserted);
                        }
                    }
                },
                None => rows.extend(inserted),
            }
            continue;
        }
        let Some(id) = id else {
            warn("patch: id is required for non-insert patches");
            continue;
        };
        let Some(target) = find(&mut rows, &id) else {
            warn(&format!("patch: entry \"{id}\" not found"));
            continue;
        };
        if let Some(name) = patch.get("name").and_then(Value::as_str)
            && Some(name) != target.get("name").and_then(Value::as_str)
        {
            let expected = target.get("name").cloned().unwrap_or(Value::Null);
            warn(&format!(
                "patch: name mismatch for \"{id}\" (expected {expected}, got \"{name}\"), skipping"
            ));
            continue;
        }
        // The row is the file's now, not only the profile's computation.
        target.remove(BUILTIN);
        for (key, value) in patch {
            if key != "id" {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    rows
}

/// The row with `id`, at the root or in a group's rows. (dsh: the patch's
/// `entryMap`; a later row of one id wins, as the map's last set does.)
fn find<'a>(rows: &'a mut [Value], id: &str) -> Option<&'a mut Map<String, Value>> {
    let mut found: Option<&'a mut Map<String, Value>> = None;
    for row in rows.iter_mut() {
        let Value::Object(map) = row else { continue };
        let is_group = map.get("group") == Some(&Value::Bool(true));
        if map.get("id").and_then(Value::as_str) == Some(id) && !is_group {
            found = Some(map);
            continue;
        }
        if is_group {
            if map.get("id").and_then(Value::as_str) == Some(id) {
                found = Some(map);
                continue;
            }
            if let Some(Value::Array(children)) = map.get_mut("config")
                && let Some(child) = find(children, id)
            {
                found = Some(child);
            }
        }
    }
    found
}

/// The built-in rows: Karaka's TypeScript profile's, with each `!!js`
/// value computed here from the variables it reads. (`packages/karaka/
/// agent/cordis.patch.yml`.)
pub fn builtin_rows(var: &dyn Fn(&str) -> Option<String>, dsh_home: &str) -> Vec<Value> {
    let parsed = |name: &str, default: Value| {
        var(name)
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(default)
    };
    let mcp_url = var("KARAKA_MCP_URL");
    let mcp_server = var("KARAKA_MCP_SERVER_NAME").unwrap_or_else(|| "application".into());
    let browser_auth = var("KARAKA_BROWSER_AUTH");
    let mut application_http = json!({ "path": "/v1",
        "browserOrigins": parsed("KARAKA_BROWSER_ORIGINS", json!([])),
        "browserAgentIds": parsed("KARAKA_BROWSER_AGENT_IDS", json!([])) });
    if browser_auth.is_some() {
        application_http["browserPath"] = json!("/karaka/browser");
    }
    let mut application_mcp = json!({ "serverName": mcp_server,
        "allow": parsed("KARAKA_MCP_ALLOW", json!([])),
        "deny": parsed("KARAKA_MCP_DENY", json!([])),
        "failOnStartupError": true });
    if let Some(id) = var("KARAKA_MCP_APPLICATION_ID") {
        application_mcp["applicationId"] = json!(id);
    }
    if let Some(url) = &mcp_url {
        application_mcp["url"] = json!(url);
    }
    vec![
        json!({ "id": "karaka-startup", "name": "@karaka-ai/transport-http/startup" }),
        json!({ "id": "timer", "name": "@deepseek-ai/cordis-plugin-timer" }),
        json!({ "id": "credentials", "name": "@deepseek-ai/dsh-credentials-local" }),
        json!({ "id": "llm", "name": "@deepseek-ai/dsh-llm" }),
        json!({ "id": "deepseek-extensions", "name": "@deepseek-ai/dsh-deepseek-llm-api-extensions" }),
        json!({ "id": "session-log-deepseek", "name": "@deepseek-ai/dsh-session-log-deepseek",
                "config": { "enabled": false } }),
        json!({ "id": "llm-deepseek", "name": "@deepseek-ai/dsh-llm-deepseek-api-key",
                "config": { "apiKeyEnv": "DEEPSEEK_API_KEY", "thinking": "disabled" } }),
        json!({ "id": "llm-retry", "name": "@deepseek-ai/dsh-llm-retry" }),
        json!({ "id": "session", "name": "@deepseek-ai/dsh-session" }),
        json!({ "id": "session-projection", "name": "@deepseek-ai/dsh-session-projection" }),
        json!({ "id": "sessions", "name": "@deepseek-ai/dsh-session-persistence-jsonl",
                "config": { "root": karaka_launch_environment::join(dsh_home, "sessions"),
                            "compression": "none" } }),
        json!({ "id": "session-query", "name": "@deepseek-ai/dsh-session-query-sqlite",
                "config": { "path": ":memory:", "openAt": "never" } }),
        json!({ "id": "storage", "name": "@deepseek-ai/dsh-storage" }),
        json!({ "id": "tools", "name": "@deepseek-ai/dsh-tools" }),
        json!({ "id": "system-prompt", "name": "@deepseek-ai/dsh-system-prompt",
                "config": { "includeHarnessIdentity": false, "includeRuntimeContext": false,
                            "personaPrefix": var("KARAKA_SYSTEM_PROMPT").unwrap_or_else(|| {
                                "You are a helpful assistant. Use application tools when they can answer the request.".into()
                            }) } }),
        json!({ "id": "agent", "name": "@deepseek-ai/dsh-agent" }),
        json!({ "id": "agent-default-model", "name": "@deepseek-ai/dsh-agent-default-model",
                "config": { "provider": "deepseek-official",
                            "model": var("KARAKA_MODEL").unwrap_or_else(|| "deepseek-flash".into()) },
                "__karakaBuiltin": true }),
        json!({ "id": "application-catalog", "name": "@karaka-ai/mcp-application/catalog",
                "config": { "servers": if mcp_url.is_some() { json!([mcp_server]) } else { json!([]) } } }),
        json!({ "id": "agent-preset-registry", "name": "@deepseek-ai/dsh-agent-preset-registry",
                "config": { "default": "application" } }),
        json!({ "id": "preset-application", "name": "@deepseek-ai/dsh-agent-preset",
                "config": { "id": "application", "name": "Application",
                            "description": "Application-owned tools with the upstream DSH agent engine.",
                            "plugins": [{ "id": "tool-policy", "name": "@karaka-ai/agent/tool-policy",
                                          "config": { "mode": "native",
                                                      "allow": parsed("KARAKA_PRESET_TOOL_ALLOW", json!([])) } }] } }),
        json!({ "id": "agent-loop", "name": "@deepseek-ai/dsh-agent-loop", "config": { "agents": [] } }),
        json!({ "id": "identity", "name": "@karaka-ai/identity" }),
        json!({ "id": "server-auth", "name": "@karaka-ai/server-auth",
                "config": { "applications": parsed("KARAKA_APPLICATIONS", json!([])) } }),
        json!({ "id": "application-mcp", "name": "@karaka-ai/mcp-application",
                "disabled": mcp_url.is_none(), "config": application_mcp }),
        json!({ "id": "webserver", "name": "@deepseek-ai/dsh-host-webserver", "inject": ["karakaStartup"],
                "config": { "host": var("KARAKA_HOST").unwrap_or_else(|| "127.0.0.1".into()),
                            "port": var("KARAKA_PORT").and_then(|port| port.trim().parse::<u16>().ok()).unwrap_or(8787) } }),
        json!({ "id": "browser-auth", "name": "@karaka-ai/browser-auth",
                "disabled": browser_auth.is_none(),
                "config": browser_auth.as_deref().and_then(|text| serde_json::from_str::<Value>(text).ok()).unwrap_or_else(|| json!({})) }),
        json!({ "id": "application-http", "name": "@karaka-ai/transport-http",
                "inject": ["agentPresets"], "config": application_http }),
    ]
}

/// Marks a built-in row the patch file didn't touch, whose computed value
/// may come from a variable the file's rows would otherwise refuse.
pub const BUILTIN: &str = "__karakaBuiltin";

/// The rows the binary mounts whatever the file says, and which a patch
/// may name, but not configure or turn off: Karaka's own parts of dsh's
/// engine. (dsh: the profile's rows with no config of Karaka's.)
const INTRINSIC: [&str; 16] = [
    "@karaka-ai/transport-http/startup",
    "@deepseek-ai/cordis-plugin-timer",
    "@deepseek-ai/dsh-credentials-local",
    "@deepseek-ai/dsh-llm",
    "@deepseek-ai/dsh-llm-retry",
    "@deepseek-ai/dsh-session",
    "@deepseek-ai/dsh-session-projection",
    "@deepseek-ai/dsh-storage",
    "@deepseek-ai/dsh-tools",
    "@deepseek-ai/dsh-agent",
    "@deepseek-ai/dsh-agent-loop",
    "@karaka-ai/identity",
    "@deepseek-ai/dsh-fs-local",
    "@deepseek-ai/dsh-skill",
    "@deepseek-ai/dsh-tool-skill",
    "@deepseek-ai/dsh-user-questions",
];

/// Turns the composed rows into the binary's settings.
///
/// # Errors
///
/// A row named by a file path, a row the binary doesn't have, or one whose
/// config it can't honour, naming the row.
pub fn compose(rows: &[Value], file: &str, dsh_home: &str) -> Result<Composition, String> {
    let mut global_rows: Vec<(String, Value)> = Vec::new();
    let mut presets = Vec::new();
    let mut default_preset = None;
    let mut sessions = Some(PathBuf::from(karaka_launch_environment::join(
        dsh_home, "sessions",
    )));
    let mut raw_sessions = true;
    let mut system_prompt = SystemPromptRow::default();
    let (mut host, mut port) = ("127.0.0.1".to_owned(), 8787);
    for (index, row) in rows.iter().enumerate() {
        let Value::Object(map) = row else {
            return Err(format!("{file}: row {} must be a mapping", index + 1));
        };
        let id = map.get("id").and_then(Value::as_str).unwrap_or("");
        let name = map.get("name").and_then(Value::as_str).unwrap_or(id);
        let place = format!(
            "{file}: row \"{}\" ({name})",
            if id.is_empty() { name } else { id }
        );
        if name.starts_with("./") || name.starts_with("../") || name.starts_with('/') {
            return Err(format!(
                "{place}: is named by a file path, a module dsh imports; Karaka runs only the \
                 plugins built into it, so name one of those by its package"
            ));
        }
        let disabled = map.get("disabled") == Some(&Value::Bool(true));
        if let Some(other) = map
            .get("disabled")
            .filter(|value| !value.is_boolean() && !value.is_null())
        {
            return Err(format!(
                "{place}: \"disabled\" must be true or false, not {other}"
            ));
        }
        let config = map.get("config").cloned().unwrap_or(Value::Null);
        let empty = |config: &Value| match config {
            Value::Null => true,
            Value::Object(map) => map.is_empty(),
            _ => false,
        };
        match name {
            _ if INTRINSIC.contains(&name) => {
                if disabled {
                    return Err(format!(
                        "{place}: is part of Karaka's engine, which can't run without it"
                    ));
                }
                let agents_only =
                    name == "@deepseek-ai/dsh-agent-loop" && config == json!({ "agents": [] });
                if !empty(&config) && !agents_only {
                    return Err(format!(
                        "{place}: Karaka's {name} takes no config here; remove its \"config\""
                    ));
                }
            }
            "@deepseek-ai/dsh-working-directory" => {
                if disabled || !empty(&config) {
                    return Err(format!(
                        "{place}: Karaka's working directory is the process's own, and can't be \
                         configured or turned off"
                    ));
                }
            }
            "@deepseek-ai/dsh-session-persistence-jsonl" => {
                if disabled {
                    sessions = None;
                    continue;
                }
                let map = crate::presets::object(&config, &place, &["root", "compression"])?;
                if let Some(root) = crate::presets::string(map, "root", &place)? {
                    sessions = Some(PathBuf::from(root));
                }
                raw_sessions = match crate::presets::string(map, "compression", &place)?.as_deref()
                {
                    None | Some("zstd") => false,
                    Some("none") => true,
                    Some(_) => {
                        return Err(format!("{place}: \"compression\" must be none or zstd"));
                    }
                };
            }
            "@deepseek-ai/dsh-system-prompt" => {
                if disabled {
                    return Err(format!(
                        "{place}: Karaka can't run without its system prompt"
                    ));
                }
                let map = crate::presets::object(
                    &config,
                    &place,
                    &[
                        "includeHarnessIdentity",
                        "includeRuntimeContext",
                        "personaPrefix",
                    ],
                )?;
                system_prompt = SystemPromptRow {
                    include_harness_identity: crate::presets::boolean(
                        map,
                        "includeHarnessIdentity",
                        &place,
                    )?,
                    include_runtime_context: crate::presets::boolean(
                        map,
                        "includeRuntimeContext",
                        &place,
                    )?,
                    persona_prefix: crate::presets::string(map, "personaPrefix", &place)?,
                };
            }
            "@deepseek-ai/dsh-host-webserver" => {
                if disabled {
                    return Err(format!("{place}: Karaka can't serve without its webserver"));
                }
                let map = crate::presets::object(&config, &place, &["host", "port"])?;
                if let Some(value) = crate::presets::string(map, "host", &place)? {
                    host = value;
                }
                if let Some(value) = map.get("port") {
                    port = value
                        .as_u64()
                        .and_then(|port| u16::try_from(port).ok())
                        .ok_or(format!(
                            "{place}: \"port\" must be a port number from 0 to 65535"
                        ))?;
                }
            }
            "@deepseek-ai/dsh-agent-preset-registry" => {
                if disabled {
                    continue;
                }
                let map = crate::presets::object(&config, &place, &["default"])?;
                default_preset = crate::presets::string(map, "default", &place)?;
            }
            "@deepseek-ai/dsh-agent-preset" => {
                if !disabled {
                    presets.push((place, config));
                }
            }
            _ => {
                // The rows `KARAKA_PLUGINS` takes, by their package names;
                // its parser adds the name to the place.
                let place = format!("{file}: row \"{}\"", if id.is_empty() { name } else { id });
                global_rows.push((place, row.clone()));
            }
        }
    }
    let global = crate::plugins::parse_rows(&global_rows, file)?;
    Ok(Composition {
        global,
        presets: presets.into_iter().map(|(_, config)| config).collect(),
        default_preset,
        sessions,
        raw_sessions,
        system_prompt,
        host,
        port,
    })
}

/// The profile the built-in rows stand for: Karaka's.
pub const PROFILE: &str = "karaka";

/// The profile's directory, `$DSH_HOME/profiles/karaka`, where dsh's root
/// include sits and so where a preset's includes are resolved from. (dsh:
/// `resolveProfileDir`, `boot/app-boot/src/profile.ts:169-176`, and the
/// root include's `ctx.baseUrl`, `index.ts:1222`.)
pub fn profile_dir(dsh_home: &str) -> String {
    karaka_launch_environment::join(
        &karaka_launch_environment::join(dsh_home, "profiles"),
        PROFILE,
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{apply, compose, parse};

    fn applied(
        rows: serde_json::Value,
        patches: serde_json::Value,
    ) -> (serde_json::Value, Vec<String>) {
        let mut warnings = Vec::new();
        let rows = apply(
            rows.as_array().unwrap().clone(),
            patches.as_array().unwrap(),
            &mut |line| warnings.push(line.to_owned()),
        );
        (json!(rows), warnings)
    }

    /// dsh's `applyEntryPatches`: a field is replaced whole, `config` too;
    /// `insert` appends at the root or to a group; a later patch reaches an
    /// inserted row; a missing row or a name mismatch is warned about.
    #[test]
    fn patches_apply_as_dshs_include_applies_them() {
        let (rows, warnings) = applied(
            json!([
                { "id": "a", "name": "pkg-a", "config": { "x": 1, "y": 2 } },
                { "id": "g", "name": "cordis:group", "group": true, "config": [{ "id": "c", "name": "pkg-c" }] },
            ]),
            json!([
                { "id": "a", "config": { "y": 3 } },
                { "id": "c", "disabled": true },
                { "insert": [{ "id": "b", "name": "pkg-b" }] },
                { "id": "g", "insert": [{ "id": "d", "name": "pkg-d" }] },
                { "id": "b", "config": { "z": 4 } },
                { "id": "a", "name": "other", "disabled": true },
                { "id": "missing", "disabled": true },
                { "id": "b", "insert": [{ "id": "e" }] },
                { "config": {} },
            ]),
        );
        assert_eq!(
            rows,
            json!([
                { "id": "a", "name": "pkg-a", "config": { "y": 3 } },
                { "id": "g", "name": "cordis:group", "group": true,
                  "config": [{ "id": "c", "name": "pkg-c", "disabled": true }, { "id": "d", "name": "pkg-d" }] },
                { "id": "b", "name": "pkg-b", "config": { "z": 4 } },
            ])
        );
        assert_eq!(
            warnings,
            [
                "patch: name mismatch for \"a\" (expected \"pkg-a\", got \"other\"), skipping",
                "patch: entry \"missing\" not found",
                "patch insert: entry \"b\" is not a group",
                "patch: id is required for non-insert patches",
            ]
        );
    }

    #[test]
    fn a_js_value_is_refused_with_where_it_is() {
        let error = parse(
            "- id: a\n  config:\n    model: !!js process.env.KARAKA_MODEL ?? 'x'\n    port: !!js Number(1)\n",
            "f.yml",
        )
        .unwrap_err();
        assert_eq!(
            error,
            "f.yml: line 3, column 16: the !!js value `process.env.KARAKA_MODEL ?? 'x'` needs a \
             JavaScript engine, which Karaka doesn't have; write the value it computes (and 1 more)"
        );
        assert_eq!(
            parse("a: 1\n", "f.yml").unwrap_err(),
            "overlay f.yml must be a top-level YAML array of loader patch entries"
        );
        assert_eq!(
            parse("- 1\n", "f.yml").unwrap_err(),
            "overlay entry 1 in f.yml must be a mapping (a loader patch entry)"
        );
    }

    /// Every package name Play This Life's rewrite uses (running-play-this-
    /// life.md, "The rewrite Play This Life will make") is one a patch file
    /// may name: a row's config may still be refused, but never as an
    /// unknown plugin.
    #[test]
    fn the_package_names_play_this_lifes_rewrite_uses_are_known() {
        for name in [
            "@deepseek-ai/dsh-llm-deepseek-api-key",
            "@deepseek-ai/dsh-llm-pi-ai",
            "@deepseek-ai/dsh-agent-default-model",
            "@deepseek-ai/dsh-session-persistence-jsonl",
            "@karaka-ai/browser-auth",
            "@karaka-ai/transport-http",
            "@karaka-ai/mcp-application",
            "@deepseek-ai/dsh-attachment-local",
            "@play-this-life/session-postgres",
            "@play-this-life/assessment-events",
            "@play-this-life/application-run-policy",
            "@deepseek-ai/dsh-working-directory",
            "@deepseek-ai/dsh-tool-todo",
        ] {
            let result = compose(
                &[json!({ "id": "x", "name": name, "config": {} })],
                "f.yml",
                "/h",
            );
            if let Err(error) = result {
                assert!(!error.contains("unknown plugin"), "{name}: {error}");
            }
        }
        for name in [
            "@deepseek-ai/dsh-persona",
            "@deepseek-ai/dsh-skill-filesystem",
            "@deepseek-ai/dsh-tool-ask-user",
            "@karaka-ai/agent/tool-policy",
        ] {
            let preset = json!({ "id": "p", "plugins": [{ "name": name, "config": {} }] });
            let result = crate::presets::from_rows(
                &[preset],
                "f.yml",
                std::path::Path::new("/h"),
                None,
                false,
            );
            if let Err(error) = result {
                assert!(!error.contains("unknown plugin"), "{name}: {error}");
            }
        }
    }

    // Play This Life inserts dsh's approval row with no config; a patch
    // may set its policy, as dsh's base bundle does, but not turn it off.
    #[test]
    fn the_approval_row_takes_dshs_policy() {
        let policy = |row: serde_json::Value| {
            compose(&[row], "f.yml", "/h").map(|composition| {
                composition
                    .global
                    .approval
                    .map(|(_, config)| config.policy.as_str())
            })
        };
        assert_eq!(
            policy(json!({ "id": "approval", "name": "@deepseek-ai/dsh-user-approval" })),
            Ok(Some("ask"))
        );
        assert_eq!(
            policy(
                json!({ "id": "approval", "name": "@deepseek-ai/dsh-user-approval", "config": { "policy": "never" } })
            ),
            Ok(Some("never"))
        );
        assert_eq!(
            policy(json!({ "id": "approval", "name": "@deepseek-ai/dsh-user-approval", "disabled": true })),
            Err("f.yml: row \"approval\" (@deepseek-ai/dsh-user-approval): is part of Karaka's engine, which can't run without it".into())
        );
    }

    #[test]
    fn a_row_named_by_a_path_or_unknown_is_refused() {
        for (row, message) in [
            (
                json!({ "id": "delegated-access", "name": "./plugins/delegated-access/index.mjs" }),
                "f.yml: row \"delegated-access\" (./plugins/delegated-access/index.mjs): is named by a file path, a module dsh imports; Karaka runs only the plugins built into it, so name one of those by its package",
            ),
            (
                json!({ "id": "timer", "name": "@deepseek-ai/cordis-plugin-timer", "disabled": true }),
                "f.yml: row \"timer\" (@deepseek-ai/cordis-plugin-timer): is part of Karaka's engine, which can't run without it",
            ),
        ] {
            assert_eq!(compose(&[row], "f.yml", "/h").unwrap_err(), message);
        }
    }
}
