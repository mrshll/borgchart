//! The template format: `template.yaml` plus one Markdown file per role.
//!
//! See `docs/format.md` for the format itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diag::Report;
use crate::frontmatter;
use crate::names::{is_plain_word, is_valid_env_name, is_valid_id};
use crate::paths::{is_executable, resolve_within};
use crate::yaml;

pub const TEAM_FILE: &str = "template.yaml";

pub(crate) fn missing_template(dir: &Path) -> String {
    format!(
        "{} is not a team template folder (no {TEAM_FILE} in it)",
        dir.display()
    )
}

/// Reasoning-effort words accepted after a model name.
pub const EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vendor {
    Claude,
    Codex,
}

impl Vendor {
    pub fn as_str(self) -> &'static str {
        match self {
            Vendor::Claude => "claude",
            Vendor::Codex => "codex",
        }
    }

    /// The vendor's name in messages.
    pub fn display_name(self) -> &'static str {
        match self {
            Vendor::Claude => "Claude",
            Vendor::Codex => "Codex",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Posture {
    Vendor,
    Locked,
}

// ---- raw file shapes -------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TeamFileRaw {
    default: Option<Vendor>,
    #[serde(
        default = "default_vendor_memory",
        deserialize_with = "parse_vendor_memory"
    )]
    vendor_memory: bool,
    includes: Option<String>,
    bus: Option<BusRaw>,
    #[serde(default)]
    plugins: BTreeMap<String, PluginRaw>,
    roles: BTreeMap<String, RoleRaw>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BusRaw {
    alert: Option<AlertRaw>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AlertRaw {
    plugin: String,
    action: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginRaw {
    path: Option<String>,
    command: Option<String>,
    process: Option<Vec<String>>,
    delivers_to: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    actions: BTreeMap<String, String>,
}

/// The template key that enables restricted access.
pub const RESTRICTED_KEY: &str = "restricted_access";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleRaw {
    prompt: Option<String>,
    #[serde(rename = "template")]
    team: Option<String>,
    vendor: Option<Vendor>,
    parent: Option<String>,
    start: Option<bool>,
    #[serde(default)]
    interactive: bool,
    #[serde(default)]
    remote_control: bool,
    max: Option<usize>,
    #[serde(rename = "restricted_access")]
    restricted_access: Option<bool>,
    #[serde(default)]
    plugins: BTreeMap<String, Vec<String>>,
    connectors: Option<ConnectorsRaw>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    worktree: bool,
}

/// Preserve field presence when checking team roles: even an empty grant
/// or a false agent option must be refused instead of silently ignored.
#[derive(Deserialize)]
struct RoleFieldNames {
    #[serde(default)]
    roles: BTreeMap<String, BTreeMap<String, serde::de::IgnoredAny>>,
}

#[derive(Debug, Deserialize)]
#[serde(
    untagged,
    expecting = "`connectors` must be a list of server names, or a map of server name to a list of tool names"
)]
enum ConnectorsRaw {
    Names(Vec<String>),
    Tools(BTreeMap<String, Vec<String>>),
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FrontmatterRaw {
    #[serde(default)]
    models: ModelsRaw,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelsRaw {
    claude: Option<String>,
    codex: Option<String>,
}

impl FrontmatterRaw {
    fn pins(self) -> impl Iterator<Item = Result<(Vendor, Model), String>> {
        [
            (Vendor::Claude, self.models.claude),
            (Vendor::Codex, self.models.codex),
        ]
        .into_iter()
        .filter_map(|(vendor, value)| value.map(|v| parse_model(&v).map(|model| (vendor, model))))
    }
}

/// Parse inline role frontmatter using the same schema and model rules as role files.
pub fn parse_role_frontmatter(yaml: &str) -> Result<BTreeMap<Vendor, Model>, String> {
    yaml::parse::<FrontmatterRaw>(yaml)?.pins().collect()
}

// ---- resolved template ---------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Team {
    /// The template folder, with symlinks resolved.
    pub dir: PathBuf,
    /// The template's name: its folder's name (see [`team_name`]).
    pub name: String,
    /// SHA-256 of `template.yaml` as it was read and parsed.
    pub file_sha256: String,
    /// Canonical catalog include directory, captured during validation.
    pub catalog_includes: Option<PathBuf>,
    pub default_vendor: Vendor,
    pub vendor_memory: bool,
    /// Optional alert settings; every team has a coordination bus.
    pub bus: Option<BusConfig>,
    pub roles: BTreeMap<String, Role>,
    pub team_roles: BTreeMap<String, TeamRole>,
    pub plugins: BTreeMap<String, Plugin>,
}

impl Team {
    /// The first change a declared role or plugin needs before it can schedule runs.
    pub(crate) fn schedulable(&self, role: &Role, plugin: &Plugin) -> Result<(), String> {
        let name = &plugin.name;
        match role.grants.get(name) {
            Some(Grant::All) => {}
            Some(Grant::Actions(actions)) if actions.iter().any(|a| a == "done") => {}
            _ => {
                return Err(format!(
                    "grant role `{}` plugin `{name}`'s `done` action",
                    role.id
                ));
            }
        }
        if !plugin.actions.contains_key("done") {
            return Err(format!("declare a `done` action on plugin `{name}`"));
        }
        if plugin.process.is_none() {
            return Err(format!("add a `process` to plugin `{name}`"));
        }
        if role.start {
            return Err("set `start: false` on the role".into());
        }
        if role.worktree {
            return Err("remove `worktree: true` from the role".into());
        }
        let parent = Some(role.id.as_str());
        if self
            .roles
            .values()
            .any(|r| r.built_in_for.is_none() && r.parent.as_deref() == parent)
            || self
                .team_roles
                .values()
                .any(|r| r.parent.as_deref() == parent)
        {
            return Err("choose a role that is not another role's parent".into());
        }
        if let Some(child) = self.roles.values().find(|r| r.parent.as_deref() == parent)
            && let Some(plugin) = &child.built_in_for
        {
            return Err(format!(
                "`{}` (built in for plugin `{plugin}`) has it as parent; schedule a different role",
                child.id
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BusConfig {
    /// The plugin action brg invokes to alert a person (never a member's).
    pub alert: Option<AlertConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlertConfig {
    pub plugin: String,
    pub action: String,
}

/// Whether a command-line argument is a path: it starts with `/`, `./`,
/// `../` or `~/`. Anything else is a name.
pub fn is_path(arg: &str) -> bool {
    arg.starts_with('/') || arg.starts_with("./") || arg.starts_with("../") || arg.starts_with("~/")
}

/// The templates in the search paths: each subfolder holding a `template.yaml`,
/// with its name, in search-path order.
pub fn list(search: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for root in search {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(TEAM_FILE).is_file())
            .collect();
        found.sort();
        for dir in found {
            let dir = dir.canonicalize().unwrap_or(dir);
            if !out.iter().any(|(_, d)| d == &dir) {
                out.push((team_name(&dir), dir));
            }
        }
    }
    out
}

/// Find a template: a path (see [`is_path`]) to its folder, or a name looked up
/// in every search path. Two folders with the name are refused, listing
/// both; brg never picks the first.
pub fn find(arg: &str, search: &[PathBuf]) -> Result<PathBuf, String> {
    if is_path(arg) {
        let path = match arg.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(rest),
            None => PathBuf::from(arg),
        };
        if !path.join(TEAM_FILE).is_file() {
            return Err(missing_template(&path));
        }
        return Ok(path.canonicalize().unwrap_or(path));
    }
    if arg.contains('/') {
        return Err(format!(
            "`{arg}` is not a template's name; for a folder, write `./{arg}`"
        ));
    }
    let matches: Vec<PathBuf> = list(search)
        .into_iter()
        .filter(|(name, _)| name == arg)
        .map(|(_, dir)| dir)
        .collect();
    match matches.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!(
            "no template `{arg}` in {}; for a folder, give its path (`./{arg}`)",
            if search.is_empty() {
                "the search paths (none are set)".to_string()
            } else {
                search
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        )),
        many => Err(format!(
            "more than one template is called `{arg}`; name one by its path: {}",
            many.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The name a template goes by: its folder's name, lowercased, with anything
/// outside `[a-z0-9_-]` turned into `-` (at most 32 characters).
pub fn team_name(dir: &Path) -> String {
    let clean: String = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .trim_start_matches(['-', '_'])
        .chars()
        .take(32)
        .collect();
    if clean.is_empty() {
        "team".to_string()
    } else {
        clean
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Role {
    pub id: String,
    pub vendor: Vendor,
    /// The role file's choices for each vendor, before create-time overrides.
    pub pins: BTreeMap<Vendor, Model>,
    pub model: Option<Model>,
    pub parent: Option<String>,
    pub start: bool,
    /// Inbox-only delivery, recorded at each member's start.
    pub interactive: bool,
    /// Start Claude Remote Control with the member's full address as its name.
    pub remote_control: bool,
    /// Kept members, running or stopped, allowed for this role.
    pub max: usize,
    pub posture: Posture,
    pub grants: BTreeMap<String, Grant>,
    pub connectors: Connectors,
    pub prompt_file: Option<PathBuf>,
    /// The plugin this built-in role serves, if it has no role file.
    pub built_in_for: Option<String>,
    /// SHA-256 of the role file as read, or of the built-in instruction.
    pub prompt_sha256: String,
    /// The member body with includes resolved: its standing instruction.
    pub instruction: String,
    /// The files its instruction was read from, in order: the role file,
    /// then each include and other template's role file where it appears.
    pub sources: Vec<PathBuf>,
    /// The same files nested under the file that includes them, for text output.
    #[serde(skip)]
    pub(crate) source_tree: Vec<RoleSource>,
    /// Extra arguments for the vendor CLI.
    pub args: Vec<String>,
    /// Each member works in its own git worktree, which brg adds when it
    /// issues the member; otherwise members work in the team's working folder.
    pub worktree: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct RoleSource {
    pub file: PathBuf,
    pub includes: Vec<RoleSource>,
}

impl RoleSource {
    fn collect_paths(&self, paths: &mut Vec<PathBuf>) {
        paths.push(self.file.clone());
        for source in &self.includes {
            source.collect_paths(paths);
        }
    }
}

/// A role filled by child teams, prepared before their first start.
#[derive(Debug, Clone, Serialize)]
pub struct TeamRole {
    pub name: String,
    pub dir: PathBuf,
    pub parent: Option<String>,
    pub max: usize,
    /// Each child team works in its own git worktree, which brg adds when it
    /// creates the child team; otherwise child teams work in this team's working folder.
    pub worktree: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Model {
    pub name: String,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Grant {
    /// Every action of the plugin (`["*"]`), or its whole command when it has none.
    All,
    Actions(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Connectors {
    /// Whether the role explicitly declared connectors, including an empty list.
    pub declared: bool,
    /// Server names as the vendor's `mcp list` prints them, each with the
    /// tools allowed in restricted access (empty when only names were given).
    pub servers: BTreeMap<String, Vec<String>>,
    /// Whether tool names were given (the map form).
    pub with_tools: bool,
}

impl Connectors {
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Plugin {
    pub name: String,
    /// `None` for a plugin whose commands run from `PATH`.
    pub location: Option<PluginLocation>,
    pub command: Option<String>,
    pub process: Option<Vec<String>>,
    pub delivers_to: Option<String>,
    /// Every name the plugin gets, in order.
    pub env: Vec<String>,
    /// The plain values the template gives; every other name is a secret.
    pub values: BTreeMap<String, String>,
    /// Explicit registered secret names, keyed by environment name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    aliases: BTreeMap<String, String>,
    pub actions: BTreeMap<String, Action>,
}

impl Plugin {
    /// The environment and registered names for each secret.
    pub fn secrets(&self) -> impl Iterator<Item = (&String, &String)> {
        self.env
            .iter()
            .filter(|env| !self.values.contains_key(*env))
            .map(|env| (env, self.aliases.get(env).unwrap_or(env)))
    }

    fn run_role(&self, vendor: Vendor) -> Option<Role> {
        self.process.as_ref()?;
        let parent = self.delivers_to.as_ref()?;
        self.actions.get("done")?;
        let instruction = include_str!("run_role.md");
        Some(Role {
            id: format!("{}-run", self.name),
            vendor,
            pins: BTreeMap::new(),
            model: None,
            parent: Some(parent.clone()),
            start: false,
            interactive: false,
            remote_control: false,
            max: usize::MAX,
            posture: Posture::Vendor,
            grants: BTreeMap::from([(self.name.clone(), Grant::Actions(vec!["done".into()]))]),
            connectors: Connectors {
                declared: true,
                ..Connectors::default()
            },
            prompt_file: None,
            built_in_for: Some(self.name.clone()),
            prompt_sha256: crate::config_snapshot::sha256_hex(instruction.as_bytes()),
            instruction: instruction.into(),
            sources: Vec::new(),
            source_tree: Vec::new(),
            args: Vec::new(),
            worktree: false,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub enum PluginLocation {
    /// A directory inside the template, relative to the template dir.
    Team(String),
    /// `shared:<name>`, resolved under the configuration's `plugins_dir`.
    Shared(String),
    /// A validated directory under the declaring catalog's real shared folder.
    Catalog(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Action {
    pub line: String,
    /// The literal words before the first placeholder; the only part enforced.
    pub prefix: Vec<String>,
}

impl Action {
    pub fn command(&self) -> &str {
        &self.prefix[0]
    }
}

/// Parse an action line such as `slackbot escalate <ts> <severity> <reason>`.
pub fn parse_action(line: &str) -> Result<Action, String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let mut prefix = Vec::new();
    let mut seen_placeholder = false;
    for word in &words {
        let is_placeholder = word.len() > 2 && word.starts_with('<') && word.ends_with('>');
        if is_placeholder {
            let inner = &word[1..word.len() - 1];
            if !inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(format!("placeholder `{word}` must be `<name>`"));
            }
            seen_placeholder = true;
        } else if seen_placeholder {
            // Literal words after a placeholder are documentation only.
            continue;
        } else if is_plain_word(word) {
            prefix.push((*word).to_string());
        } else {
            return Err(format!(
                "`{word}` is not a plain word; action lines may only use letters, digits and `._:/@%+=,-` before the first placeholder"
            ));
        }
    }
    if prefix.is_empty() {
        return Err("action line must start with a command".into());
    }
    if prefix[0].contains('/') {
        return Err(format!(
            "the command `{}` must be a bare name in the plugin's directory, not a path",
            prefix[0]
        ));
    }
    Ok(Action {
        line: words.join(" "),
        prefix,
    })
}

/// Parse `"opus high"` into a model name and optional effort.
pub fn parse_model(value: &str) -> Result<Model, String> {
    let words: Vec<&str> = value.split_whitespace().collect();
    match words.as_slice() {
        [name] => Ok(Model {
            name: (*name).to_string(),
            effort: None,
        }),
        [name, effort] if EFFORTS.contains(effort) => Ok(Model {
            name: (*name).to_string(),
            effort: Some((*effort).to_string()),
        }),
        [_, effort] => Err(format!(
            "unknown effort `{effort}` (expected one of {})",
            EFFORTS.join(", ")
        )),
        _ => Err(format!(
            "model `{value}` must be `<model>` or `<model> <effort>`"
        )),
    }
}

fn secret_alias(value: &serde_json::Value) -> Option<&str> {
    let fields = value.as_object().filter(|fields| fields.len() == 1)?;
    let name = fields.get("secret")?.as_str()?;
    is_valid_env_name(name).then_some(name)
}

pub(crate) fn plugin_secret_names(dir: &Path) -> Result<Vec<(String, String, String)>, String> {
    let file = dir.join(TEAM_FILE);
    let raw: TeamFileRaw = read_text(&file)
        .and_then(|text| yaml::parse(&text))
        .map_err(|_| format!("cannot read plugin declarations in {}", file.display()))?;
    Ok(raw
        .plugins
        .into_iter()
        .flat_map(|(plugin, spec)| {
            spec.env.into_iter().filter_map(move |(env, value)| {
                let name = if value.is_null() {
                    env.clone()
                } else {
                    secret_alias(&value)?.to_owned()
                };
                Some((plugin.clone(), env, name))
            })
        })
        .collect())
}

/// Load and check a template directory. Problems go into `report`; a template is
/// returned only when there were no errors.
pub fn load(dir: &Path, report: &mut Report) -> Option<Team> {
    let config = crate::config::load(report)?;
    load_with(dir, &config.teams, None, report)
}

/// Resolve names through the configured catalog. Own-only callers may supply
/// their frozen paths to retain references whose definitions are unavailable.
pub(crate) fn load_with(
    dir: &Path,
    search: &[PathBuf],
    frozen: Option<&BTreeMap<String, PathBuf>>,
    report: &mut Report,
) -> Option<Team> {
    let real = dir.canonicalize();
    let dir = real.as_deref().unwrap_or(dir);
    let team_file = dir.join(TEAM_FILE);
    if !team_file.exists() {
        report.error(Some(&team_file), missing_template(dir));
        return None;
    }
    let text = match read_text(&team_file) {
        Ok(text) => text,
        Err(e) => {
            report.error(Some(&team_file), e);
            return None;
        }
    };
    let raw: TeamFileRaw = match yaml::parse(&text) {
        Ok(raw) => raw,
        Err(e) => {
            report.error(Some(&team_file), e);
            return None;
        }
    };
    let errors_before = report.errors().count();
    if raw.roles.values().any(|role| role.team.is_some()) {
        let fields: RoleFieldNames = match yaml::parse(&text) {
            Ok(fields) => fields,
            Err(e) => {
                report.error(Some(&team_file), e);
                return None;
            }
        };
        for (id, role) in &raw.roles {
            if role.team.is_none() {
                continue;
            }
            for field in fields.roles[id].keys() {
                if !["template", "parent", "start", "max", "worktree"].contains(&field.as_str()) {
                    report.error(
                        Some(&team_file),
                        format!("role `{id}`: remove `{field}`; a team role takes only `template`, `parent`, `start`, `max` and `worktree`"),
                    );
                }
            }
        }
    }
    let default_vendor = raw.default.unwrap_or(Vendor::Claude);

    let includes_dir = raw
        .includes
        .clone()
        .unwrap_or_else(|| "includes".to_string());

    let catalog_includes = if includes_dir.starts_with("catalog:") {
        match resolve_asset(dir, &includes_dir) {
            Ok(path) if path.is_dir() => Some(path),
            Ok(_) => {
                report.error(Some(&team_file), "includes must name a directory");
                None
            }
            Err(e) => {
                report.error(Some(&team_file), e);
                None
            }
        }
    } else {
        None
    };

    // Plugins first, so member grants can be checked against them.
    let mut plugins = BTreeMap::new();
    for (name, p) in &raw.plugins {
        if let Some(plugin) = load_plugin(dir, &team_file, name, p, &raw.roles, report) {
            plugins.insert(name.clone(), plugin);
        }
    }

    let mut roles = BTreeMap::new();
    let mut team_roles = BTreeMap::new();
    for (id, m) in &raw.roles {
        if let Some(path) = &m.team {
            if let Some(role) = load_team_role(search, frozen, &team_file, id, m, path, report) {
                team_roles.insert(id.clone(), role);
            }
            continue;
        }
        if let Some(member) = load_role(
            dir,
            search,
            &team_file,
            &includes_dir,
            default_vendor,
            id,
            m,
            &raw,
            report,
        ) {
            roles.insert(id.clone(), member);
        }
    }

    for plugin in plugins.values() {
        let Some(role) = plugin.run_role(default_vendor) else {
            continue;
        };
        let id = &role.id;
        if !is_valid_id(id) {
            report.error(Some(&team_file), format!("plugin `{}`: shorten its name to 28 characters or fewer to make room for `-run`", plugin.name));
        } else if raw.roles.contains_key(id) {
            report.error(
                Some(&team_file),
                format!("role `{id}` is built in for scheduled runs; rename the declared role"),
            );
        } else {
            roles.insert(id.clone(), role);
        }
    }
    check_parents(&team_file, &raw.roles, report);
    for name in raw.roles.keys() {
        if crate::names::conflicts_with_member_id(name, |base| {
            raw.roles.contains_key(base) || roles.contains_key(base)
        }) {
            report.error(
                Some(&team_file),
                format!(
                    "role `{name}` also names a member of another role; give it a different name"
                ),
            );
        }
    }

    if report.errors().count() > errors_before {
        return None;
    }
    Some(Team {
        dir: dir.to_path_buf(),
        name: team_name(dir),
        file_sha256: crate::config_snapshot::sha256_hex(text.as_bytes()),
        default_vendor,
        vendor_memory: raw.vendor_memory,
        catalog_includes,
        bus: raw.bus.map(|b| BusConfig {
            alert: b.alert.map(|a| AlertConfig {
                plugin: a.plugin,
                action: a.action,
            }),
        }),
        roles,
        team_roles,
        plugins,
    })
}

fn resolve_asset(dir: &Path, path: &str) -> Result<PathBuf, String> {
    let Some(relative) = path.strip_prefix("catalog:") else {
        return resolve_within(dir, path);
    };
    let Some(relative) = relative.strip_prefix("shared/") else {
        return Err("catalog assets must start with `catalog:shared/`".into());
    };
    let catalog = dir.parent().ok_or("template has no catalog directory")?;
    let shared = catalog.join("shared");
    let metadata = std::fs::symlink_metadata(&shared)
        .map_err(|e| format!("cannot read catalog shared folder: {e}"))?;
    if metadata.file_type().is_symlink() {
        return Err("catalog shared folder must not be a symlink".into());
    }
    resolve_within(&shared, relative)
}

fn parse_vendor_memory<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::Bool(value) => Ok(value),
        _ => Err(serde::de::Error::custom("`vendor_memory` needs a boolean")),
    }
}

fn default_vendor_memory() -> bool {
    true
}

/// Read an ancestor template without resolving its roles or plugins.
pub(crate) fn vendor_memory(dir: &Path) -> Result<bool, String> {
    let path = dir.join(TEAM_FILE);
    read_text(&path)
        .and_then(|text| yaml::parse::<TeamFileRaw>(&text))
        .map(|raw| raw.vendor_memory)
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn read_text(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot read: {e}"))?;
    if meta.len() as usize > yaml::MAX_FILE_BYTES {
        return Err(format!(
            "file is larger than {} bytes",
            yaml::MAX_FILE_BYTES
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read: {e}"))?;
    Ok(text)
}

fn load_plugin(
    dir: &Path,
    team_file: &Path,
    name: &str,
    p: &PluginRaw,
    roles: &BTreeMap<String, RoleRaw>,
    report: &mut Report,
) -> Option<Plugin> {
    let before = report.errors().count();
    let at = |msg: String| format!("plugin `{name}`: {msg}");
    if !is_valid_id(name) {
        report.error(
            Some(team_file),
            at("name must match `[a-z][a-z0-9_-]{0,31}`".into()),
        );
    }

    let location = match p.path.as_deref() {
        None => None,
        Some(path) => match path.strip_prefix("shared:") {
            Some(shared) if is_valid_id(shared) => Some(PluginLocation::Shared(shared.to_string())),
            Some(shared) => {
                report.error(
                    Some(team_file),
                    at(format!(
                        "`shared:{shared}` must name a plugin like `shared:slackbot`"
                    )),
                );
                None
            }
            None => match resolve_asset(dir, path) {
                Ok(real) if real.is_dir() => Some(if path.starts_with("catalog:") {
                    PluginLocation::Catalog(real)
                } else {
                    PluginLocation::Team(path.to_string())
                }),
                Ok(_) => {
                    report.error(Some(team_file), at(format!("`{path}` is not a directory")));
                    None
                }
                Err(e) => {
                    report.error(Some(team_file), at(e));
                    None
                }
            },
        },
    };

    let mut env = Vec::new();
    let mut values = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    for (name, value) in &p.env {
        if !is_valid_env_name(name) {
            report.error(
                Some(team_file),
                at(format!("env name `{name}` must match `[A-Z_][A-Z0-9_]*`")),
            );
        }
        match value {
            serde_json::Value::Null => {}
            plain @ (serde_json::Value::String(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::Bool(_)) => {
                values.insert(
                    name.clone(),
                    plain.as_str().map_or(plain.to_string(), str::to_string),
                );
            }
            _ => match secret_alias(value) {
                Some(alias) => {
                    aliases.insert(name.clone(), alias.to_owned());
                }
                None => report.error(
                    Some(team_file),
                    at(format!(
                        "env `{name}`: give a plain value, leave it empty, or use {{secret: REGISTERED_NAME}}. The alias allows only the `secret` key, and REGISTERED_NAME must match `[A-Z_][A-Z0-9_]*`"
                    )),
                ),
            },
        }
        env.push(name.clone());
    }

    let mut actions = BTreeMap::new();
    for (action_name, line) in &p.actions {
        if !is_valid_id(action_name) {
            report.error(
                Some(team_file),
                at(format!(
                    "action name `{action_name}` must match `[a-z][a-z0-9_-]{{0,31}}`"
                )),
            );
        }
        match parse_action(line) {
            Ok(action) => {
                actions.insert(action_name.clone(), action);
            }
            Err(e) => report.error(Some(team_file), at(format!("action `{action_name}`: {e}"))),
        }
    }

    if let Some(command) = &p.command
        && (!is_plain_word(command) || command.contains('/'))
    {
        report.error(
            Some(team_file),
            at(format!("command `{command}` must be a bare name")),
        );
    }

    if let Some(process) = &p.process
        && process.is_empty()
    {
        report.error(Some(team_file), at("`process` must not be empty".into()));
    }

    match (&p.delivers_to, &p.process) {
        (Some(_), None) => report.error(
            Some(team_file),
            at("`delivers_to` needs a `process`".into()),
        ),
        (Some(target), Some(_)) if !roles.contains_key(target) => report.error(
            Some(team_file),
            at(format!("`delivers_to: {target}` is not a role")),
        ),
        (Some(target), Some(_)) if roles[target].team.is_some() => report.error(
            Some(team_file),
            at(format!(
                "`{target}` is a team role; name an agent role for `delivers_to`"
            )),
        ),
        (Some(target), Some(_)) if roles[target].max.unwrap_or(1) > 1 => report.error(
            Some(team_file),
            at(format!(
                "`delivers_to: {target}` needs a role with `max: 1`"
            )),
        ),
        _ => {}
    }

    // Commands that live in a template-local plugin directory must exist and be executable.
    let local_dir = match &location {
        Some(PluginLocation::Team(rel)) => Some(dir.join(rel)),
        Some(PluginLocation::Catalog(path)) => Some(path.clone()),
        _ => None,
    };
    if let Some(plugin_dir) = local_dir {
        let mut commands: Vec<&str> = actions.values().map(Action::command).collect();
        if let Some(command) = &p.command {
            commands.push(command);
        }
        commands.sort();
        commands.dedup();
        for command in commands {
            check_executable(&plugin_dir, command, team_file, &at, report);
        }
        if let Some(process) = &p.process
            && let Some(program) = process.first()
        {
            let program = program.strip_prefix("./").unwrap_or(program);
            check_executable(&plugin_dir, program, team_file, &at, report);
        }
    }

    if report.errors().count() > before {
        return None;
    }
    Some(Plugin {
        name: name.to_string(),
        location,
        command: p.command.clone(),
        process: p.process.clone(),
        delivers_to: p.delivers_to.clone(),
        env,
        values,
        aliases,
        actions,
    })
}

fn check_executable(
    plugin_dir: &Path,
    rel: &str,
    team_file: &Path,
    at: &dyn Fn(String) -> String,
    report: &mut Report,
) {
    match resolve_within(plugin_dir, rel) {
        Ok(real) if is_executable(&real) => {}
        Ok(_) => report.error(Some(team_file), at(format!("`{rel}` is not executable"))),
        Err(e) => report.error(Some(team_file), at(e)),
    }
}

#[allow(clippy::too_many_arguments)]
fn load_team_role(
    search: &[PathBuf],
    frozen: Option<&BTreeMap<String, PathBuf>>,
    team_file: &Path,
    id: &str,
    role: &RoleRaw,
    path: &str,
    report: &mut Report,
) -> Option<TeamRole> {
    let load = || -> Result<TeamRole, String> {
        if !is_valid_id(id) {
            return Err("name must match `[a-z][a-z0-9_-]{0,31}`".into());
        }
        if role.prompt.is_some() {
            return Err("choose either `prompt` or `template`".into());
        }
        if role.start == Some(true) {
            return Err("a team role must have `start: false` or omit `start`; create and prepare each child team before starting it".into());
        }
        if path.is_empty()
            || path.contains(['/', ':', '\\'])
            || matches!(path, "." | "..")
            || is_path(path)
        {
            return Err("`template` must be a template name from the configured templates directories, not a path or shared: reference".into());
        }
        let dir = find(path, search)
            .or_else(|error| frozen.and_then(|paths| paths.get(id)).cloned().ok_or(error))?;
        if role.max == Some(0) {
            return Err("`max` must be at least 1".into());
        }
        Ok(TeamRole {
            name: path.to_string(),
            dir,
            parent: role.parent.clone(),
            max: role.max.unwrap_or(1),
            worktree: role.worktree,
        })
    };
    match load() {
        Ok(role) => Some(role),
        Err(error) => {
            report.error(Some(team_file), format!("role `{id}`: {error}"));
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn load_role(
    dir: &Path,
    search: &[PathBuf],
    team_file: &Path,
    includes_dir: &str,
    default_vendor: Vendor,
    id: &str,
    m: &RoleRaw,
    raw: &TeamFileRaw,
    report: &mut Report,
) -> Option<Role> {
    let before = report.errors().count();
    let at = |msg: String| format!("role `{id}`: {msg}");
    if !is_valid_id(id) {
        report.error(
            Some(team_file),
            at("name must match `[a-z][a-z0-9_-]{0,31}`".into()),
        );
    }
    let vendor = m.vendor.unwrap_or(default_vendor);

    let posture = if m.restricted_access.unwrap_or(false) {
        Posture::Locked
    } else {
        Posture::Vendor
    };

    // Grants.
    let mut grants = BTreeMap::new();
    for (plugin_name, granted) in &m.plugins {
        let Some(plugin) = raw.plugins.get(plugin_name) else {
            report.error(
                Some(team_file),
                at(format!("grants undeclared plugin `{plugin_name}`")),
            );
            continue;
        };
        if granted.is_empty() {
            report.error(
                Some(team_file),
                at(format!(
                    "grant for `{plugin_name}` is empty; list action names, or `\"*\"` for all"
                )),
            );
            continue;
        }
        if granted.iter().any(|a| a == "*") {
            if granted.len() > 1 {
                report.error(
                    Some(team_file),
                    at(format!(
                        "grant for `{plugin_name}`: `\"*\"` must be the only entry"
                    )),
                );
            }
            if plugin.actions.is_empty() && plugin.command.is_none() {
                report.error(
                    Some(team_file),
                    at(format!("plugin `{plugin_name}` has no actions, so it needs a `command` for `\"*\"` grants")),
                );
            }
            grants.insert(plugin_name.clone(), Grant::All);
            continue;
        }
        for action in granted {
            if !plugin.actions.contains_key(action) {
                report.error(
                    Some(team_file),
                    at(format!(
                        "grants undeclared action `{action}` of plugin `{plugin_name}`"
                    )),
                );
            }
        }
        grants.insert(plugin_name.clone(), Grant::Actions(granted.clone()));
    }

    // Connectors.
    let connectors = match &m.connectors {
        None => Connectors::default(),
        Some(ConnectorsRaw::Names(names)) => Connectors {
            declared: true,
            servers: names.iter().map(|n| (n.clone(), Vec::new())).collect(),
            with_tools: false,
        },
        Some(ConnectorsRaw::Tools(map)) => Connectors {
            declared: true,
            servers: map.clone(),
            with_tools: true,
        },
    };
    for (server, tools) in &connectors.servers {
        if server.trim().is_empty() {
            report.error(
                Some(team_file),
                at("connector names must not be empty".into()),
            );
        }
        if connectors.with_tools && tools.is_empty() {
            report.error(
                Some(team_file),
                at(format!("connector `{server}` lists no tools")),
            );
        }
    }

    let max = m.max.unwrap_or(1);
    if max == 0 {
        report.error(Some(team_file), at("`max` must be at least 1".into()));
    }

    // Role file.
    let Some(prompt) = m.prompt.as_deref() else {
        report.error(Some(team_file), at("needs a `prompt` or `template`".into()));
        return None;
    };
    let prompt_path = match resolve_within(dir, prompt) {
        Ok(p) => Some(p),
        Err(e) => {
            report.error(Some(team_file), at(format!("prompt {e}")));
            None
        }
    };
    let mut pins = BTreeMap::new();
    let mut instruction = String::new();
    let mut prompt_sha256 = String::new();
    let mut source_tree = Vec::new();
    if let Some(prompt_path) = &prompt_path {
        let shown = dir.join(prompt);
        if let Some((front, body, sha)) = read_role_file(
            dir,
            includes_dir,
            &shown,
            prompt_path,
            &mut RoleImports {
                search,
                chain: Vec::new(),
            },
            &mut source_tree,
            report,
        ) {
            prompt_sha256 = sha;
            let has_vendor_pin = match vendor {
                Vendor::Claude => front.models.claude.is_some(),
                Vendor::Codex => front.models.codex.is_some(),
            };
            for pin in front.pins() {
                match pin {
                    Ok((vendor, model)) => {
                        pins.insert(vendor, model);
                    }
                    Err(e) => report.error(Some(&shown), e),
                }
            }
            if !has_vendor_pin {
                report.warning(
                    Some(&shown),
                    format!(
                        "no `models.{}` entry; the vendor's default model will be used",
                        vendor.as_str()
                    ),
                );
            }
            instruction = body;
        }
    }

    if report.errors().count() > before {
        return None;
    }
    let mut sources = Vec::new();
    for source in &source_tree {
        source.collect_paths(&mut sources);
    }
    Some(Role {
        id: id.to_string(),
        vendor,
        model: pins.get(&vendor).cloned(),
        pins,
        parent: m.parent.clone(),
        start: m.start.unwrap_or(true),
        interactive: m.interactive,
        remote_control: m.remote_control,
        max,
        posture,
        grants,
        connectors,
        prompt_file: Some(dir.join(prompt)),
        built_in_for: None,
        prompt_sha256,
        instruction,
        sources,
        source_tree,
        args: m.args.clone(),
        worktree: m.worktree,
    })
}

/// Only the current branch counts toward the import limit and cycle check.
struct RoleImports<'a> {
    search: &'a [PathBuf],
    // Displayed path for diagnostics, canonical path for cycle detection.
    chain: Vec<(PathBuf, PathBuf)>,
}

impl RoleImports<'_> {
    fn refusal(&self, target: impl std::fmt::Display, real: Option<&Path>) -> Option<String> {
        let reason = if self
            .chain
            .iter()
            .any(|(_, path)| Some(path.as_path()) == real)
        {
            "role-file import cycle"
        } else if self.chain.len() > 3 {
            "role-file imports may be up to three levels deep: a member's role file may import a role file (level 1), which may import another (level 2), which may import another (level 3)"
        } else {
            return None;
        };
        let chain = self
            .chain
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect::<Vec<_>>()
            .join(" -> ");
        Some(format!("{reason}: {chain} -> {target}"))
    }
}

fn read_role_file(
    dir: &Path,
    includes_dir: &str,
    shown: &Path,
    real: &Path,
    imports: &mut RoleImports<'_>,
    sources: &mut Vec<RoleSource>,
    report: &mut Report,
) -> Option<(FrontmatterRaw, String, String)> {
    if let Some(reason) = imports.refusal(shown.display(), Some(real)) {
        report.error(Some(shown), reason);
        return None;
    }
    let mut includes = Vec::new();
    let text = match read_text(real) {
        Ok(t) => t,
        Err(e) => {
            report.error(Some(shown), e);
            return None;
        }
    };
    let split = match frontmatter::split(&text) {
        Ok(s) => s,
        Err(e) => {
            report.error(Some(shown), e);
            return None;
        }
    };
    let front: FrontmatterRaw = if split.frontmatter.trim().is_empty() {
        FrontmatterRaw::default()
    } else {
        match yaml::parse(&split.frontmatter) {
            Ok(f) => f,
            Err(e) => {
                report.error(Some(shown), e);
                return None;
            }
        }
    };
    imports.chain.push((shown.to_owned(), real.to_owned()));
    let body = resolve_includes(
        dir,
        includes_dir,
        shown,
        &split.body,
        imports,
        &mut includes,
        report,
    );
    imports.chain.pop();
    let body = body?;
    sources.push(RoleSource {
        file: shown.to_path_buf(),
        includes,
    });
    Some((
        front,
        body,
        crate::config_snapshot::sha256_hex(text.as_bytes()),
    ))
}

/// Own-line `{{includes/<stem>}}` directives, one level deep.
fn include_stem(line: &str) -> Option<&str> {
    line.trim().strip_prefix("{{includes/")?.strip_suffix("}}")
}

/// Own-line `{{templates/<template>/<role>}}` directives: another template's role file.
fn team_role_ref(line: &str) -> Option<&str> {
    line.trim().strip_prefix("{{templates/")?.strip_suffix("}}")
}

/// The expanded body of the role file `reference` (`<template>/<role>`) names,
/// found like a `template:` reference. Its frontmatter is left behind, and its
/// includes resolve in its own template.
fn team_role_body(
    reference: &str,
    imports: &mut RoleImports<'_>,
    shown: &Path,
    sources: &mut Vec<RoleSource>,
    report: &mut Report,
) -> Option<String> {
    let directive = format!("{{{{templates/{reference}}}}}");
    let mut fail = |at: &Path, msg: String| {
        let message = imports
            .refusal(&directive, None)
            .unwrap_or_else(|| format!("`{directive}`: {msg}"));
        report.error(Some(at), message);
        None
    };
    let named = |team: &str| {
        !team.is_empty()
            && team
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    };
    let Some((team, role)) = reference
        .split_once('/')
        .filter(|(team, role)| named(team) && is_valid_id(role))
    else {
        return fail(
            shown,
            "bad template role reference; write `{{templates/<template>/<role>}}` with a template's name and one of its roles".into(),
        );
    };
    let other = match find(team, imports.search) {
        Ok(dir) => dir,
        Err(e) => return fail(shown, e),
    };
    let team_file = other.join(TEAM_FILE);
    let raw: TeamFileRaw = match read_text(&team_file).and_then(|text| yaml::parse(&text)) {
        Ok(raw) => raw,
        Err(e) => return fail(shown, format!("{}: {e}", team_file.display())),
    };
    let Some(prompt) = raw.roles.get(role).and_then(|m| m.prompt.as_deref()) else {
        return fail(
            shown,
            format!(
                "template `{team}` has no role `{role}` with a role file in {}",
                team_file.display()
            ),
        );
    };
    let real = match resolve_within(&other, prompt) {
        Ok(real) => real,
        Err(e) => {
            return fail(
                shown,
                format!("role `{role}`'s prompt {e} ({})", team_file.display()),
            );
        }
    };
    let includes_dir = raw.includes.as_deref().unwrap_or("includes");
    let other_shown = other.join(prompt);
    read_role_file(
        &other,
        includes_dir,
        &other_shown,
        &real,
        imports,
        sources,
        report,
    )
    .map(|(_, body, _)| body)
}

fn resolve_includes(
    dir: &Path,
    includes_dir: &str,
    shown: &Path,
    body: &str,
    imports: &mut RoleImports<'_>,
    sources: &mut Vec<RoleSource>,
    report: &mut Report,
) -> Option<String> {
    let mut out = String::new();
    let mut ok = true;
    for line in body.split_inclusive('\n') {
        if let Some(reference) = team_role_ref(line) {
            let Some(text) = team_role_body(reference, imports, shown, sources, report) else {
                ok = false;
                continue;
            };
            if out.len() + text.len() > yaml::MAX_FILE_BYTES {
                report.error(
                    Some(shown),
                    format!(
                        "instruction is larger than {} bytes once includes are expanded",
                        yaml::MAX_FILE_BYTES
                    ),
                );
                return None;
            }
            out.push_str(&text);
            if !text.is_empty() && !text.ends_with('\n') {
                out.push('\n');
            }
            continue;
        }
        let Some(stem) = include_stem(line) else {
            out.push_str(line);
            continue;
        };
        if !stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
            || stem.starts_with('.')
        {
            report.error(Some(shown), format!("bad include name `{stem}`"));
            ok = false;
            continue;
        }
        let rel = format!("{includes_dir}/{stem}.md");
        // The include as the template names it: a catalog path is under its catalog.
        let listed = match rel.strip_prefix("catalog:") {
            Some(rest) => dir.parent().unwrap_or(dir).join(rest),
            None => dir.join(&rel),
        };
        match resolve_asset(dir, &rel) {
            Ok(real) => match read_text(&real) {
                Ok(text) => {
                    sources.push(RoleSource {
                        file: listed.clone(),
                        includes: Vec::new(),
                    });
                    let text = text.replace("\r\n", "\n");
                    if let Some(reference) = text.lines().find(|l| team_role_ref(l).is_some()) {
                        report.error(
                            Some(&listed),
                            format!(
                                "`{}`: an include can't take another template's role file; put the line in the role file that includes this one, {}",
                                reference.trim(),
                                shown.display()
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    if text.lines().any(|l| include_stem(l).is_some()) {
                        report.error(
                            Some(&listed),
                            "includes are one level deep; this include contains another include",
                        );
                        ok = false;
                        continue;
                    }
                    if out.len() + text.len() > yaml::MAX_FILE_BYTES {
                        report.error(
                            Some(shown),
                            format!(
                                "instruction is larger than {} bytes once includes are expanded",
                                yaml::MAX_FILE_BYTES
                            ),
                        );
                        return None;
                    }
                    out.push_str(&text);
                    if !text.ends_with('\n') {
                        out.push('\n');
                    }
                }
                Err(e) => {
                    report.error(Some(&dir.join(&rel)), e);
                    ok = false;
                }
            },
            Err(e) => {
                report.error(Some(shown), format!("include {e}"));
                ok = false;
            }
        }
    }
    if out.len() > yaml::MAX_FILE_BYTES {
        report.error(
            Some(shown),
            format!(
                "instruction is larger than {} bytes once includes are expanded",
                yaml::MAX_FILE_BYTES
            ),
        );
        return None;
    }
    ok.then_some(out)
}

fn check_parents(team_file: &Path, roles: &BTreeMap<String, RoleRaw>, report: &mut Report) {
    for (id, m) in roles {
        let Some(parent) = &m.parent else { continue };
        if parent == id {
            report.error(Some(team_file), format!("role `{id}`: is its own parent"));
            continue;
        }
        if !roles.contains_key(parent) {
            report.error(
                Some(team_file),
                format!("role `{id}`: parent `{parent}` is not a role"),
            );
        } else if roles[parent].team.is_some() {
            report.error(
                Some(team_file),
                format!("role `{id}`: parent `{parent}` is a team role; name an agent role"),
            );
        } else if roles[parent].max.unwrap_or(1) > 1 {
            report.error(
                Some(team_file),
                format!("role `{id}`: parent `{parent}` needs `max: 1`"),
            );
        }
    }
    // Cycle detection: walk up from each member.
    for start in roles.keys() {
        let mut seen = vec![start.as_str()];
        let mut current = start.as_str();
        while let Some(parent) = roles.get(current).and_then(|m| m.parent.as_deref()) {
            if !roles.contains_key(parent) || parent == current {
                break;
            }
            if seen.contains(&parent) {
                if parent == start {
                    report.error(
                        Some(team_file),
                        format!("parent cycle: {} -> {parent}", seen.join(" -> ")),
                    );
                }
                break;
            }
            seen.push(parent);
            current = parent;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_prefix() {
        let a = parse_action("slackbot escalate <ts> <severity> <reason>").unwrap();
        assert_eq!(a.prefix, vec!["slackbot", "escalate"]);
        assert_eq!(a.command(), "slackbot");
    }

    #[test]
    fn action_rejects_metacharacters_and_paths() {
        assert!(parse_action("slackbot read; rm").is_err());
        assert!(parse_action("./slackbot read <ts>").is_err());
        assert!(parse_action("<ts>").is_err());
        assert!(parse_action("slackbot <bad name>").is_err());
    }

    #[test]
    fn models() {
        assert_eq!(
            parse_model("opus high").unwrap(),
            Model {
                name: "opus".into(),
                effort: Some("high".into())
            }
        );
        assert_eq!(parse_model("haiku").unwrap().effort, None);
        assert!(parse_model("opus extreme").is_err());
        assert!(parse_model("a b c").is_err());
    }
}
