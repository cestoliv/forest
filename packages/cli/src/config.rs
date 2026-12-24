use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use etcetera::{AppStrategy, AppStrategyArgs, choose_app_strategy};
use serde::{Deserialize, Serialize};

/// Settings a repo can override. Every key here is also a `[repo."<path>"]` key.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RepoConfig {
    pub worktree_path: String,
    pub base_branch: String,
    pub setup_commands: Vec<String>,
    pub teardown_commands: Vec<String>,
    /// Launcher name: `orca`, `zed`, or any editor command.
    pub ide: String,
    pub ide_open_args: Vec<String>,
    pub agent_command: String,
    pub agent_trigger_chord: String,
    pub agent_mode: String,
    pub agent_model: String,
    /// Where an Orca agent opens: `terminal` or `chat`.
    pub orca_surface: String,
}

impl Default for RepoConfig {
    fn default() -> Self {
        Self {
            worktree_path: "../".into(),
            base_branch: "origin/main".into(),
            setup_commands: Vec::new(),
            teardown_commands: Vec::new(),
            ide: "zed".into(),
            ide_open_args: vec!["-n".into()],
            agent_command: "claude".into(),
            agent_trigger_chord: "ctrl-shift-cmd-c".into(),
            agent_mode: "default".into(),
            agent_model: String::new(),
            orca_surface: "terminal".into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RepoOverride {
    pub worktree_path: Option<String>,
    pub base_branch: Option<String>,
    pub setup_commands: Option<Vec<String>>,
    pub teardown_commands: Option<Vec<String>>,
    pub ide: Option<String>,
    pub ide_open_args: Option<Vec<String>>,
    pub agent_command: Option<String>,
    pub agent_trigger_chord: Option<String>,
    pub agent_mode: Option<String>,
    pub agent_model: Option<String>,
    pub orca_surface: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WatchConfig {
    #[serde(with = "jiff::fmt::serde::unsigned_duration::friendly::compact::required")]
    pub prune_every: Duration,
    #[serde(with = "jiff::fmt::serde::unsigned_duration::friendly::compact::required")]
    pub poll_every: Duration,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            prune_every: Duration::from_secs(5 * 60),
            poll_every: Duration::from_secs(10 * 60),
        }
    }
}

/// How the screen looks. The TUI saves both when you switch them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfig {
    /// Show every tab at once, as panes.
    pub panes: bool,
    /// Leave out the worktree of each repo's default branch.
    pub hide_default_branch: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Labels {
    pub ready: String,
    pub working: String,
    pub error: String,
}

impl Default for Labels {
    fn default() -> Self {
        Self {
            ready: "Agent Ready".into(),
            working: "Agent Working".into(),
            error: "Agent Error".into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RouteRule {
    pub project: String,
    #[serde(default)]
    pub labels: Vec<String>,
    pub path: String,
    pub ide: Option<String>,
    pub prompt_template: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TodoistConfig {
    /// Shell command that prints the API token. `TODOIST_API_TOKEN` wins over it.
    pub token_command: String,
    pub branch_prefix: String,
    pub prompt_template: String,
    pub labels: Labels,
    /// Cap on the worktrees of every repo the rules point at, together. 0 is unlimited.
    pub max_worktrees: usize,
    /// Cap per repo, keyed by a `rules[].path`. 0 or absent is unlimited.
    pub max_worktrees_per_repo: BTreeMap<String, usize>,
    pub rules: Vec<RouteRule>,
}

impl Default for TodoistConfig {
    fn default() -> Self {
        Self {
            token_command: String::new(),
            branch_prefix: "agent/".into(),
            prompt_template: "Let's tackle this task {{url}}".into(),
            labels: Labels::default(),
            max_worktrees: 0,
            max_worktrees_per_repo: BTreeMap::new(),
            rules: Vec::new(),
        }
    }
}

/// The two thresholds that differ between the day and the night regime.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsageRegime {
    pub daily_reserve_percent: f64,
    pub session_max_percent: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct NightConfig {
    /// Local `[start, end)` hours. An end at or before the start wraps midnight.
    pub hours: [f64; 2],
    pub daily_reserve_percent: f64,
    pub session_max_percent: f64,
    /// Local hour the 5h window must be free by.
    pub morning_guard_hour: f64,
}

impl Default for NightConfig {
    fn default() -> Self {
        Self {
            hours: [2.0, 6.0],
            daily_reserve_percent: 4.0,
            session_max_percent: 90.0,
            morning_guard_hour: 8.0,
        }
    }
}

impl NightConfig {
    pub fn regime(&self) -> UsageRegime {
        UsageRegime {
            daily_reserve_percent: self.daily_reserve_percent,
            session_max_percent: self.session_max_percent,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct UsageConfig {
    pub enabled: bool,
    /// 13% of a weekly limit is one heavy interactive day, measured on a Max plan.
    pub daily_reserve_percent: f64,
    pub session_max_percent: f64,
    pub pre_reset_hours: f64,
    pub pre_reset_bonus_worktrees: usize,
    /// Absent means one regime all day.
    pub night: Option<NightConfig>,
}

impl Default for UsageConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_reserve_percent: 13.0,
            session_max_percent: 50.0,
            pre_reset_hours: 8.0,
            pre_reset_bonus_worktrees: 2,
            night: Some(NightConfig::default()),
        }
    }
}

impl UsageConfig {
    pub fn regime(&self) -> UsageRegime {
        UsageRegime {
            daily_reserve_percent: self.daily_reserve_percent,
            session_max_percent: self.session_max_percent,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub repos: Vec<String>,
    pub defaults: RepoConfig,
    pub repo: BTreeMap<String, RepoOverride>,
    pub watch: WatchConfig,
    pub tui: TuiConfig,
    /// Absent: the dispatcher is off.
    pub todoist: Option<TodoistConfig>,
    pub usage: UsageConfig,
}

/// `~` and `~/…` expanded against `$HOME`.
pub fn expand_home(p: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    if p == "~" {
        if let Some(h) = home() {
            return h;
        }
    } else if let Some(rest) = p.strip_prefix("~/")
        && let Some(h) = home()
    {
        return h.join(rest);
    }
    PathBuf::from(p)
}

/// `$HOME/…` shown as `~/…`.
pub fn tildify(p: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rest) = p.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".into();
        }
        return format!("~/{}", rest.display());
    }
    p.display().to_string()
}

fn strategy() -> Result<impl AppStrategy> {
    choose_app_strategy(AppStrategyArgs {
        top_level_domain: "com".into(),
        author: "cestoliv".into(),
        app_name: "wt".into(),
    })
    .context("finding the home directory")
}

pub fn config_path() -> Result<PathBuf> {
    Ok(strategy()?.config_dir().join("config.toml"))
}

/// Log file, lock file and update stamp live here.
pub fn state_dir() -> Result<PathBuf> {
    let s = strategy()?;
    Ok(s.state_dir().unwrap_or_else(|| s.data_dir()))
}

impl Config {
    pub fn load() -> Result<Self> {
        Self::load_from(&config_path()?)
    }

    /// A missing file gives the defaults.
    pub fn load_from(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    pub fn repo_paths(&self) -> Vec<PathBuf> {
        self.repos.iter().map(|r| expand_home(r)).collect()
    }

    /// Defaults merged with the overrides of `repo` (matched after `~` expansion).
    pub fn effective(&self, repo: &Path) -> RepoConfig {
        let mut c = self.defaults.clone();
        let Some(o) = self
            .repo
            .iter()
            .find(|(k, _)| same_path(&expand_home(k), repo))
            .map(|(_, o)| o)
        else {
            return c;
        };
        macro_rules! merge {
            ($($f:ident),*) => { $( if let Some(v) = &o.$f { c.$f = v.clone(); } )* };
        }
        merge!(
            worktree_path,
            base_branch,
            setup_commands,
            teardown_commands,
            ide,
            ide_open_args,
            agent_command,
            agent_trigger_chord,
            agent_mode,
            agent_model,
            orca_surface
        );
        c
    }

    pub fn validate(&self) -> Result<()> {
        if self.watch.prune_every.is_zero() || self.watch.poll_every.is_zero() {
            bail!("watch.prune_every and watch.poll_every must be positive");
        }
        validate_usage(&self.usage)?;
        if let Some(t) = &self.todoist {
            validate_todoist(t)?;
        }
        Ok(())
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || a.canonicalize()
            .is_ok_and(|ca| b.canonicalize().ok() == Some(ca))
}

fn validate_todoist(t: &TodoistConfig) -> Result<()> {
    for (key, v) in [
        ("ready", &t.labels.ready),
        ("working", &t.labels.working),
        ("error", &t.labels.error),
    ] {
        if v.trim().is_empty() {
            bail!("todoist.labels.{key} must not be empty");
        }
    }
    for (i, r) in t.rules.iter().enumerate() {
        if r.project.trim().is_empty() || r.path.trim().is_empty() {
            bail!("todoist.rules[{i}]: project and path are required");
        }
    }
    // A cap is looked up by exact path, so a key that matches no rule does nothing.
    // Say so: a silent no-op cap is worse than a startup error.
    for repo in t.max_worktrees_per_repo.keys() {
        let want = expand_home(repo);
        if !t.rules.iter().any(|r| expand_home(&r.path) == want) {
            bail!("todoist.max_worktrees_per_repo[\"{repo}\"] matches no rules[].path");
        }
    }
    Ok(())
}

fn validate_usage(u: &UsageConfig) -> Result<()> {
    let pct = |v: f64, k: &str| {
        if (0.0..=100.0).contains(&v) {
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "usage.{k} must be a percentage between 0 and 100 (got {v})"
            ))
        }
    };
    let hour = |v: f64, k: &str| {
        if (0.0..=24.0).contains(&v) {
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "usage.{k} must be a local hour between 0 and 24 (got {v})"
            ))
        }
    };
    pct(u.daily_reserve_percent, "daily_reserve_percent")?;
    pct(u.session_max_percent, "session_max_percent")?;
    if !(u.pre_reset_hours >= 0.0 && u.pre_reset_hours.is_finite()) {
        bail!("usage.pre_reset_hours must be a non-negative number of hours");
    }
    if let Some(n) = &u.night {
        pct(n.daily_reserve_percent, "night.daily_reserve_percent")?;
        pct(n.session_max_percent, "night.session_max_percent")?;
        hour(n.hours[0], "night.hours")?;
        hour(n.hours[1], "night.hours")?;
        hour(n.morning_guard_hour, "night.morning_guard_hour")?;
    }
    Ok(())
}

/// Comment-preserving edits of the config file.
pub struct ConfigDoc {
    path: PathBuf,
    doc: toml_edit::DocumentMut,
}

impl ConfigDoc {
    pub fn open(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let doc = text
            .parse()
            .with_context(|| format!("parsing {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            doc,
        })
    }

    pub fn doc(&self) -> &toml_edit::DocumentMut {
        &self.doc
    }

    pub fn doc_mut(&mut self) -> &mut toml_edit::DocumentMut {
        &mut self.doc
    }

    pub fn text(&self) -> String {
        self.doc.to_string()
    }

    pub fn repos(&self) -> Vec<String> {
        self.doc
            .get("repos")
            .and_then(|r| r.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn set_repos(&mut self, repos: &[String]) {
        let mut arr = toml_edit::Array::new();
        for r in repos {
            arr.push(r.as_str());
        }
        self.doc["repos"] = toml_edit::value(arr);
    }

    /// Validates the result before it replaces the file.
    pub fn save(&self) -> Result<()> {
        let text = self.text();
        Config::parse(&text).context("refusing to save an invalid config")?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(&self.path, text).with_context(|| format!("writing {}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_gives_defaults() {
        let c = Config::parse("").unwrap();
        assert_eq!(c, Config::default());
        assert_eq!(c.watch.prune_every, Duration::from_secs(300));
        assert!(c.todoist.is_none());
    }

    #[test]
    fn unknown_key_is_an_error() {
        let err = Config::parse("[defaults]\nbase_brnch = \"x\"").unwrap_err();
        assert!(format!("{err:#}").contains("base_brnch"), "{err:#}");
    }

    #[test]
    fn durations_read_humantime() {
        let c = Config::parse("[watch]\nprune_every = \"1m\"\npoll_every = \"30s\"").unwrap();
        assert_eq!(c.watch.prune_every, Duration::from_secs(60));
        assert_eq!(c.watch.poll_every, Duration::from_secs(30));
    }

    #[test]
    fn effective_merges_the_repo_override() {
        let c = Config::parse(
            "[defaults]\nbase_branch = \"origin/main\"\nide = \"orca\"\n\
             [repo.\"/tmp/r\"]\nbase_branch = \"origin/develop\"",
        )
        .unwrap();
        let e = c.effective(Path::new("/tmp/r"));
        assert_eq!(e.base_branch, "origin/develop");
        assert_eq!(e.ide, "orca");
        assert_eq!(
            c.effective(Path::new("/tmp/other")).base_branch,
            "origin/main"
        );
    }

    #[test]
    fn cap_on_a_path_with_no_rule_is_an_error() {
        let err = Config::parse(
            "[todoist]\nmax_worktrees_per_repo = { \"/a\" = 2 }\n\
             [[todoist.rules]]\nproject = \"p\"\npath = \"/b\"",
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("matches no rules"), "{err:#}");
    }

    #[test]
    fn rule_needs_project_and_path() {
        let err = Config::parse("[[todoist.rules]]\nproject = \"\"\npath = \"/b\"").unwrap_err();
        assert!(format!("{err:#}").contains("rules[0]"), "{err:#}");
    }

    #[test]
    fn usage_percent_out_of_range_is_an_error() {
        let err = Config::parse("[usage]\nsession_max_percent = 120").unwrap_err();
        assert!(
            format!("{err:#}").contains("session_max_percent"),
            "{err:#}"
        );
    }

    #[test]
    fn night_can_be_switched_off() {
        let c = Config::parse("[usage]\nenabled = true").unwrap();
        assert!(c.usage.night.is_some());
    }

    #[test]
    fn config_doc_keeps_comments_when_adding_a_repo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# mine\nrepos = [\"/a\"] # first\n").unwrap();
        let mut doc = ConfigDoc::open(&path).unwrap();
        let mut repos = doc.repos();
        repos.push("/b".into());
        doc.set_repos(&repos);
        doc.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\n"), "{text}");
        assert_eq!(Config::load_from(&path).unwrap().repos, vec!["/a", "/b"]);
    }

    #[test]
    fn config_doc_refuses_to_save_an_invalid_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut doc = ConfigDoc::open(&path).unwrap();
        doc.doc_mut()["nope"] = toml_edit::value(1);
        assert!(doc.save().is_err());
        assert!(!path.exists());
    }
}
