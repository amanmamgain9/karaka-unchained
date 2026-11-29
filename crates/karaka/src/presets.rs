//! `KARAKA_PRESETS`: agent presets read from a YAML file of preset rows.
//!
//! The file is a list of presets, each shaped like a dsh `agent-preset`
//! row's config, as Play This Life declares its presets:
//!
//! ```yaml
//! - id: coach
//!   name: Coach
//!   description: Keeps a person on track.
//!   order: 1
//!   plugins:
//!     - name: persona
//!       config:
//!         prefix: You are a patient coach.
//!     - name: tool-policy
//!       config:
//!         allow: [todo_write]
//! ```
//!
//! A plugin row names one of four plugins, by its short name or its
//! package's, and may give an `id` for diagnostics:
//!
//! - `persona` (`@deepseek-ai/dsh-persona`): `prefix` (required), `suffix`,
//!   `complete`, `includeRuntimeContext`;
//! - `tool-policy` (`@karaka-ai/agent/tool-policy`): `mode` (`native`),
//!   `allow`, `deny`;
//! - `skill-filesystem` (`@deepseek-ai/dsh-skill-filesystem`):
//!   `includeDefaultRoots`, `customSkillDirs`, `watch`. A relative
//!   directory is read from the file's own directory;
//! - `mcp-client` (`@deepseek-ai/dsh-mcp-client`): an MCP server, with
//!   dsh's config: `transport` (`stdio` or `streamable-http`),
//!   `serverName`, `command`, `args`, `env`, `cwd` or `url`, `headers`,
//!   `toolCallTimeoutMs`, `failOnStartupError`, `maxInstructionBytes` and
//!   `reconnect`. Its tools and instructions are the preset's alone.
//! - `tool-ask-user` (`@deepseek-ai/dsh-tool-ask-user`): the question
//!   tool for this preset's agents alone, with `mode` (`legacy` or
//!   `timed`) and `timeout`, as dsh's web-app presets carry it. With a
//!   presets file, only a preset's row mounts the tool, as Karaka's
//!   profile mounts it nowhere else.
//!
//! Servers every session sees are `mcp-client` rows of the global plugins
//! file, `KARAKA_PLUGINS` (`plugins.rs`), as dsh's global `mcp-client`
//! rows.
//!
//! Anything else, an unknown key included, fails the start with a message
//! that says where. `KARAKA_PRESET` names the default preset; without it,
//! the file's first preset is the default.

use std::path::{Path, PathBuf};

use karaka_agent_presets::{
    AgentPresetsConfig, AgentPresetsPlugin, PresetContext, PresetDefinition, PresetFuture,
    PresetPlugin,
};
use karaka_kernel::PortId;
use karaka_mcp_client::{McpServerConfig, McpServerPresetPlugin};
use karaka_persona::Persona;
use karaka_skill_filesystem::{SkillFilesystemConfig, SkillFilesystemPresetPlugin};
use karaka_tool_ask_user::{AskUserConfig, AskUserPresetPlugin};
use karaka_tool_policy::{ToolMode, ToolPolicy};
use serde_json::{Map, Number, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// The registry's plugin for the presets in the file at `path`, with
/// `default` as the default preset, or the file's first. `watch_skills` is
/// a `skill-filesystem` row's `watch` when it gives none.
///
/// # Errors
///
/// A file that doesn't read or parse, a row that doesn't fit, or a default
/// the file has no preset for, each said with where it is.
pub fn load(
    path: &Path,
    default: Option<&str>,
    watch_skills: bool,
) -> Result<AgentPresetsPlugin, String> {
    let at = format!("KARAKA_PRESETS ({})", path.display());
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("{at}: couldn't read it: {error}"))?;
    let base = path.parent().unwrap_or(Path::new("."));
    parse(&text, &at, base, default, watch_skills)
}

/// [`load`] for the file's `text`; `at` names the file in errors, and
/// `base` is where relative directories are read from.
pub fn parse(
    text: &str,
    at: &str,
    base: &Path,
    default: Option<&str>,
    watch_skills: bool,
) -> Result<AgentPresetsPlugin, String> {
    let documents =
        YamlLoader::load_from_str(text).map_err(|error| format!("{at}: not YAML: {error}"))?;
    let rows = match documents.first().map(json) {
        Some(Value::Array(rows)) => rows,
        _ => return Err(format!("{at}: must be a list of presets")),
    };
    if rows.is_empty() {
        return Err(format!("{at}: holds no presets"));
    }
    build(&rows, at, base, default, watch_skills, "KARAKA_PRESET")
}

/// The presets a patch file's `@deepseek-ai/dsh-agent-preset` rows give,
/// each row's config being a preset (`id`, `name`, `description`,
/// `order`, `plugins`), with the `agent-preset-registry` row's `default`.
pub fn from_rows(
    rows: &[Value],
    at: &str,
    base: &Path,
    default: Option<&str>,
    watch_skills: bool,
) -> Result<AgentPresetsPlugin, String> {
    build(
        rows,
        at,
        base,
        default,
        watch_skills,
        "the agent-preset-registry row's default",
    )
}

fn build(
    rows: &[Value],
    at: &str,
    base: &Path,
    default: Option<&str>,
    watch_skills: bool,
    default_from: &str,
) -> Result<AgentPresetsPlugin, String> {
    let mut definitions = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        definitions.push(preset(
            row,
            &format!("{at}: preset {}", index + 1),
            base,
            watch_skills,
        )?);
    }
    let ids: Vec<String> = definitions
        .iter()
        .map(|definition| definition.id.clone())
        .collect();
    let default = match default {
        Some(id) if ids.iter().any(|known| known == id) => id.to_owned(),
        Some(id) => {
            return Err(format!(
                "{default_from} is \"{id}\", but {at} has no such preset; its presets are {}",
                ids.join(", ")
            ));
        }
        None => ids[0].clone(),
    };
    Ok(definitions.into_iter().fold(
        AgentPresetsPlugin::new(AgentPresetsConfig::new(default)),
        AgentPresetsPlugin::preset,
    ))
}

fn preset(
    row: &Value,
    at: &str,
    base: &Path,
    watch_skills: bool,
) -> Result<PresetDefinition, String> {
    let row = object(row, at, &["id", "name", "description", "order", "plugins"])?;
    let id = string(row, "id", at)?.ok_or(format!("{at} needs an \"id\""))?;
    let at = format!("{at} (\"{id}\")");
    let mut plugins: Vec<Box<dyn PresetPlugin>> = Vec::new();
    let rows = match row.get("plugins") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(rows)) => rows.clone(),
        Some(_) => return Err(format!("{at}: \"plugins\" must be a list")),
    };
    let mut expanded = Vec::new();
    for (index, plugin) in rows.iter().enumerate() {
        expand(
            plugin,
            format!("{at}, plugin {}", index + 1),
            base,
            &mut Vec::new(),
            &mut expanded,
        )?;
    }
    for (plugin, place, base) in &expanded {
        plugins.push(plugin_row(plugin, place, base, watch_skills)?);
    }
    let order = match row.get("order") {
        None | Some(Value::Null) => None,
        Some(Value::Number(order)) => order.as_f64(),
        Some(_) => return Err(format!("{at}: \"order\" must be a number")),
    };
    Ok(PresetDefinition {
        name: string(row, "name", &at)?,
        description: string(row, "description", &at)?,
        order,
        plugins,
        id,
    })
}

/// The include's names. (dsh: the `cordis:include` builtin,
/// `boot/app-boot/src/index.ts:781`, and its package,
/// `compatibility-preflight.ts:132`.)
const INCLUDE: [&str; 2] = ["cordis:include", "@deepseek-ai/cordis-plugin-include"];

/// One preset plugin row, with every `cordis:include` in it read, each in
/// place of its row; a row with `disabled: true` left out. Each row keeps
/// the place errors name it by and the directory its relative paths are
/// read from. (dsh: the `Include` plugin, `vendor/include/src/index.ts`.)
///
/// An include's `config.path` is a URL relative to its tree's base: for a
/// preset's own rows, the base of the registry's context, which in a
/// profile is the profile's directory; for the rows of an included file,
/// that file's directory. dsh resolves it as a URL, and checks nothing
/// about where it leads.
fn expand(
    row: &Value,
    at: String,
    base: &Path,
    open: &mut Vec<PathBuf>,
    out: &mut Vec<(Value, String, PathBuf)>,
) -> Result<(), String> {
    let Value::Object(map) = row else {
        return Err(format!("{at} must be a mapping"));
    };
    match map.get("disabled") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => return Ok(()),
        Some(_) => return Err(format!("{at}: \"disabled\" must be true or false")),
    }
    let name = map.get("name").and_then(Value::as_str).unwrap_or("");
    if !INCLUDE.contains(&name) {
        if name.starts_with("./") || name.starts_with("../") || name.starts_with('/') {
            return Err(format!(
                "{at} ({name}): is named by a file path, a module dsh imports; Karaka runs only \
                 the plugins built into it, so name one of those by its package"
            ));
        }
        let mut row = map.clone();
        row.remove("disabled");
        out.push((Value::Object(row), at, base.to_path_buf()));
        return Ok(());
    }
    let at = format!("{at} ({name})");
    let empty = Value::Object(Map::new());
    let config = object(
        map.get("config").unwrap_or(&empty),
        &at,
        &["path", "patches", "initial", "enableLogs"],
    )?;
    if config.contains_key("initial") {
        return Err(format!(
            "{at}: \"initial\" writes the file when it is missing, which Karaka doesn't do; \
             write the file"
        ));
    }
    let path = string(config, "path", &at)?.ok_or(format!("{at} needs a \"path\""))?;
    let path = path.strip_prefix("file://").unwrap_or(&path);
    let filename = PathBuf::from(karaka_launch_environment::absolute(
        &base.join(path).to_string_lossy(),
    ));
    let shown = filename.display().to_string();
    match filename.extension().and_then(|ext| ext.to_str()) {
        Some("yml" | "yaml" | "json") => {}
        other => {
            return Err(format!(
                "{at}: extension \"{}\" not supported",
                other.map(|ext| format!(".{ext}")).unwrap_or_default()
            ));
        }
    }
    if open.contains(&filename) {
        return Err(format!("{at}: {shown} includes itself"));
    }
    let text = match std::fs::read_to_string(&filename) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("{at}: config file not found: {shown}"));
        }
        Err(error) => return Err(format!("{at}: {shown}: {error}")),
    };
    let rows = crate::patch::entry_list(&text, &shown).map_err(|error| format!("{at}: {error}"))?;
    let patches = match config.get("patches") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(patches)) => patches.clone(),
        Some(_) => return Err(format!("{at}: \"patches\" must be a list")),
    };
    let rows = crate::patch::apply(rows, &patches, &mut |line| {
        eprintln!("karaka: {at}: {line}");
    });
    let inner = filename
        .parent()
        .map_or_else(|| base.to_path_buf(), Path::to_path_buf);
    open.push(filename.clone());
    for (index, row) in rows.iter().enumerate() {
        expand(
            row,
            format!("{shown}: row {}", index + 1),
            &inner,
            open,
            out,
        )?;
    }
    open.pop();
    Ok(())
}

fn plugin_row(
    row: &Value,
    at: &str,
    base: &Path,
    watch_skills: bool,
) -> Result<Box<dyn PresetPlugin>, String> {
    let row = object(row, at, &["id", "name", "config"])?;
    let name = string(row, "name", at)?.ok_or(format!("{at} needs a \"name\""))?;
    let empty = Value::Object(Map::new());
    let config = match row.get("config") {
        None | Some(Value::Null) => &empty,
        Some(config) => config,
    };
    let at = format!("{at} ({name})");
    let plugin: Box<dyn PresetPlugin> = match name.as_str() {
        "persona" | "@deepseek-ai/dsh-persona" => Box::new(persona(config, &at)?),
        "tool-policy" | "@karaka-ai/agent/tool-policy" => Box::new(tool_policy(config, &at)?),
        "skill-filesystem" | "@deepseek-ai/dsh-skill-filesystem" => {
            Box::new(skill_filesystem(config, &at, base, watch_skills)?)
        }
        "mcp-client" | "@deepseek-ai/dsh-mcp-client" => Box::new(McpServerPresetPlugin::new(
            McpServerConfig::from_json(config, &at)?,
        )),
        "tool-ask-user" | "@deepseek-ai/dsh-tool-ask-user" => {
            Box::new(AskUserPresetPlugin::new(ask_user(config, &at)?))
        }
        other => {
            return Err(format!(
                "{at}: unknown plugin \"{other}\"; a preset may use persona, tool-policy, \
                 skill-filesystem, mcp-client and tool-ask-user"
            ));
        }
    };
    Ok(match string(row, "id", &at)? {
        Some(id) => Box::new(Labelled { id, plugin }),
        None => plugin,
    })
}

fn persona(config: &Value, at: &str) -> Result<Persona, String> {
    let config = object(
        config,
        at,
        &["prefix", "suffix", "complete", "includeRuntimeContext"],
    )?;
    let mut persona =
        Persona::new(string(config, "prefix", at)?.ok_or(format!("{at} needs a \"prefix\""))?);
    if let Some(suffix) = string(config, "suffix", at)? {
        persona.suffix = suffix;
    }
    if let Some(complete) = boolean(config, "complete", at)? {
        persona.complete = complete;
    }
    if let Some(include) = boolean(config, "includeRuntimeContext", at)? {
        persona.include_runtime_context = include;
    }
    Ok(persona)
}

/// A `tool-ask-user` row's `mode` and `timeout`, as dsh's schema reads
/// them (`tool-ask-user/src/index.ts:23-26`).
fn ask_user(config: &Value, at: &str) -> Result<AskUserConfig, String> {
    let map = object(config, at, &["mode", "timeout"])?;
    let timeout = match map.get("timeout") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => number.as_f64(),
        Some(_) => return Err(format!("{at}: \"timeout\" must be a number")),
    };
    karaka_tool_ask_user::resolve_config(string(map, "mode", at)?.as_deref(), timeout)
        .map_err(|error| format!("{at}: {error}"))
}

fn tool_policy(config: &Value, at: &str) -> Result<ToolPolicy, String> {
    let config = object(config, at, &["mode", "allow", "deny"])?;
    match string(config, "mode", at)?.as_deref() {
        None | Some("native") => {}
        Some("ptc") => {
            return Err(format!(
                "{at}: mode \"ptc\" isn't supported yet; it waits on dsh's tool presentation"
            ));
        }
        Some(other) => {
            return Err(format!(
                "{at}: \"mode\" must be \"native\", not \"{other}\""
            ));
        }
    }
    // An omitted list stays omitted, so it masks nothing.
    Ok(ToolPolicy {
        mode: ToolMode::Native,
        allow: strings(config, "allow", at)?,
        deny: strings(config, "deny", at)?,
    })
}

fn skill_filesystem(
    config: &Value,
    at: &str,
    base: &Path,
    watch_skills: bool,
) -> Result<SkillFilesystemPresetPlugin, String> {
    let config = object(
        config,
        at,
        &["includeDefaultRoots", "customSkillDirs", "watch"],
    )?;
    let mut skills = SkillFilesystemConfig {
        watch: watch_skills,
        ..SkillFilesystemConfig::default()
    };
    if let Some(include) = boolean(config, "includeDefaultRoots", at)? {
        skills.include_default_roots = include;
    }
    if let Some(watch) = boolean(config, "watch", at)? {
        skills.watch = watch;
    }
    if let Some(dirs) = strings(config, "customSkillDirs", at)? {
        skills.custom_skill_dirs = dirs
            .into_iter()
            .map(|dir| base.join(dir).to_string_lossy().into_owned())
            .collect();
    }
    skills
        .validate()
        .map_err(|error| format!("{at}: {error}"))?;
    Ok(SkillFilesystemPresetPlugin::new(skills))
}

/// A plugin row with an `id` of its own, which its diagnostics name.
struct Labelled {
    id: String,
    plugin: Box<dyn PresetPlugin>,
}

impl PresetPlugin for Labelled {
    fn name(&self) -> &str {
        self.plugin.name()
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn requires(&self) -> Vec<PortId> {
        self.plugin.requires()
    }

    fn setup<'a, 'p>(&'a self, ctx: &'a PresetContext<'a, 'p>) -> PresetFuture<'a> {
        self.plugin.setup(ctx)
    }
}

/// `value` as a mapping holding only `keys`.
pub(crate) fn object<'a>(
    value: &'a Value,
    at: &str,
    keys: &[&str],
) -> Result<&'a Map<String, Value>, String> {
    let Value::Object(map) = value else {
        return Err(format!("{at} must be a mapping"));
    };
    if let Some(unknown) = map.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(format!(
            "{at}: unknown key \"{unknown}\"; it may have {}",
            keys.join(", ")
        ));
    }
    Ok(map)
}

pub(crate) fn string(
    map: &Map<String, Value>,
    key: &str,
    at: &str,
) -> Result<Option<String>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{at}: \"{key}\" must be a string")),
    }
}

pub(crate) fn boolean(
    map: &Map<String, Value>,
    key: &str,
    at: &str,
) -> Result<Option<bool>, String> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("{at}: \"{key}\" must be true or false")),
    }
}

pub(crate) fn strings(
    map: &Map<String, Value>,
    key: &str,
    at: &str,
) -> Result<Option<Vec<String>>, String> {
    let wrong = || format!("{at}: \"{key}\" must be a list of strings");
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or_else(wrong))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(wrong()),
    }
}

/// A YAML value as JSON, a mapping's keys as strings.
pub(crate) fn json(yaml: &Yaml) -> Value {
    match yaml {
        Yaml::Real(text) => text
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Yaml::Integer(value) => Value::Number((*value).into()),
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Boolean(value) => Value::Bool(*value),
        Yaml::Array(items) => Value::Array(items.iter().map(json).collect()),
        Yaml::Hash(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| {
                    let key = match key {
                        Yaml::String(text) | Yaml::Real(text) => text.clone(),
                        other => json(other).to_string(),
                    };
                    (key, json(value))
                })
                .collect(),
        ),
        Yaml::Alias(_) | Yaml::Null | Yaml::BadValue => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::parse;

    fn refused(text: &str) -> String {
        match parse(text, "presets.yml", Path::new("/base"), None, false) {
            Ok(_) => panic!("expected {text:?} to be refused"),
            Err(message) => message,
        }
    }

    #[test]
    fn a_file_of_rows_parses() {
        let text = "
- id: coach
  name: Coach
  order: 2
  plugins:
    - name: persona
      config: { prefix: Coach., suffix: '', complete: false, includeRuntimeContext: true }
    - id: policy
      name: '@karaka-ai/agent/tool-policy'
      config: { mode: native, allow: [todo_write] }
    - name: skill-filesystem
      config: { includeDefaultRoots: false, customSkillDirs: [skills], watch: false }
- id: plain
";
        assert!(parse(text, "presets.yml", Path::new("/base"), None, false).is_ok());
        assert!(
            parse(
                text,
                "presets.yml",
                Path::new("/base"),
                Some("plain"),
                false
            )
            .is_ok()
        );
    }

    #[test]
    fn mistakes_are_said_with_where_they_are() {
        for (text, message) in [
            ("{}", "presets.yml: must be a list of presets"),
            ("[]", "presets.yml: holds no presets"),
            ("- name: x", "presets.yml: preset 1 needs an \"id\""),
            (
                "- id: a\n  colour: red",
                "presets.yml: preset 1: unknown key \"colour\"; it may have id, name, description, order, plugins",
            ),
            (
                "- id: a\n  plugins: [{ name: shell }]",
                "presets.yml: preset 1 (\"a\"), plugin 1 (shell): unknown plugin \"shell\"; a preset may use persona, tool-policy, skill-filesystem, mcp-client and tool-ask-user",
            ),
            (
                "- id: a\n  plugins: [{ name: persona }]",
                "presets.yml: preset 1 (\"a\"), plugin 1 (persona) needs a \"prefix\"",
            ),
            (
                "- id: a\n  plugins: [{ name: tool-ask-user, config: { mode: chatty } }]",
                "presets.yml: preset 1 (\"a\"), plugin 1 (tool-ask-user): mode must be legacy or timed",
            ),
            (
                "- id: a\n  plugins: [{ name: '@deepseek-ai/dsh-tool-ask-user', config: { mode: timed, timeout: 0 } }]",
                "presets.yml: preset 1 (\"a\"), plugin 1 (@deepseek-ai/dsh-tool-ask-user): timeout must be -1 or a positive integer up to 2147483 seconds",
            ),
            (
                "- id: a\n  plugins: [{ name: persona, config: { prefix: 1 } }]",
                "presets.yml: preset 1 (\"a\"), plugin 1 (persona): \"prefix\" must be a string",
            ),
            (
                "- id: a\n  plugins: [{ name: tool-policy, config: { allow: read } }]",
                "presets.yml: preset 1 (\"a\"), plugin 1 (tool-policy): \"allow\" must be a list of strings",
            ),
            (
                "- id: a\n  plugins: [{ name: tool-policy, config: { mode: ptc } }]",
                "presets.yml: preset 1 (\"a\"), plugin 1 (tool-policy): mode \"ptc\" isn't supported yet; it waits on dsh's tool presentation",
            ),
        ] {
            assert_eq!(refused(text), message, "{text}");
        }
        let Err(message) = parse(
            "- id: a\n- id: b",
            "presets.yml",
            Path::new("/"),
            Some("c"),
            false,
        ) else {
            panic!("expected an unknown default to be refused");
        };
        assert_eq!(
            message,
            "KARAKA_PRESET is \"c\", but presets.yml has no such preset; its presets are a, b"
        );
    }
}
