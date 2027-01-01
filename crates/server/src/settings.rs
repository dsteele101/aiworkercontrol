//! Settings persisted in `aiworkercontrol.toml`.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_backend::{Auth, ConfigError, ModelOption, Provider, ProviderConfig};
use serde::{Deserialize, Serialize};
use worker_pool::{
    Balancing, ClaimOrder, DEFAULT_MAX_UNREVIEWED_REWORKS, DEFAULT_STALL_AFTER, PoolConfig,
    Project, Research, UsageLimits,
};

use crate::ServerError;

/// The settings file's name, inside the root directory.
pub const SETTINGS_FILE: &str = "aiworkercontrol.toml";

/// Everything the user configures in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// How many workers to run.
    pub workers: usize,
    /// The provider workers use.
    pub active: Provider,
    /// Per-provider settings; one entry for each provider.
    pub providers: Vec<ProviderSettings>,
    /// The known projects. Relative paths are relative to the root.
    #[serde(default)]
    pub projects: Vec<Project>,
    /// Where to find the agent CLIs; `PATH` when unset.
    #[serde(default)]
    pub cli_dir: Option<PathBuf>,
    /// Agent runs an item may use before it goes on hold.
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    /// Items on hold at which workers stop taking new items from `open`.
    #[serde(default = "default_max_held")]
    pub max_held: usize,
    /// Turns an item uses before each further rework reassesses all the
    /// feedback so far; 0 is off.
    #[serde(default)]
    pub reassess_after_turns: u32,
    /// When plan usage warns, stops runs, and fails over.
    #[serde(default)]
    pub limits: UsageLimits,
    /// Providers to fail over to at the stop level, in order, or under a
    /// balancing scheme, to share the work with.
    #[serde(default)]
    pub fallbacks: Vec<Provider>,
    /// How work is spread across the active provider and the fallbacks.
    #[serde(default)]
    pub balancing: Balancing,
    /// Days a rejected suggestion for the agent instructions is kept, in
    /// case the user changes their mind.
    #[serde(default = "default_retention_days")]
    pub suggestion_retention_days: u32,
    /// Act on every inline comment on a pull request's latest commit, not
    /// only on reviews that request changes (which a non-maintainer cannot
    /// make).
    #[serde(default)]
    pub follow_all_comments: bool,
    /// Give the agent the tail of the failed CI runs' logs along with the
    /// names of the failing checks.
    #[serde(default)]
    pub follow_ci_logs: bool,
    /// Reworks in a row with no reviewer asking for changes (only conflicts,
    /// bot comments or CI) before an item is put on hold. Zero never holds.
    #[serde(default = "default_max_unreviewed_reworks")]
    pub max_unreviewed_reworks: u32,
    /// The order in which new items are taken from `open`.
    #[serde(default)]
    pub claim_order: ClaimOrder,
    /// How many workers research projects instead of taking items, and
    /// what they look at.
    #[serde(default)]
    pub research: Research,
    /// Restart into a new build of the app when its `main` branch moves on.
    #[serde(default)]
    pub auto_update: bool,
}

/// The default for [`Settings::suggestion_retention_days`].
pub const DEFAULT_RETENTION_DAYS: u32 = 14;

fn default_max_unreviewed_reworks() -> u32 {
    DEFAULT_MAX_UNREVIEWED_REWORKS
}

fn default_retention_days() -> u32 {
    DEFAULT_RETENTION_DAYS
}

/// The default for [`Settings::max_turns`].
pub const DEFAULT_MAX_TURNS: u32 = 3;

fn default_max_turns() -> u32 {
    DEFAULT_MAX_TURNS
}

/// The default for [`Settings::max_held`].
pub const DEFAULT_MAX_HELD: usize = 10;

fn default_max_held() -> usize {
    DEFAULT_MAX_HELD
}

fn default_enabled() -> bool {
    true
}

/// One provider's settings. Unlike [`ProviderConfig`], the API key is kept
/// while plan login is selected, so switching back does not lose it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSettings {
    /// The provider.
    pub provider: Provider,
    /// Whether the provider may run work. A disabled provider keeps its
    /// settings but is never active, a fallback, or part of the balancing.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Use the API key rather than the plan login.
    #[serde(default)]
    pub use_api_key: bool,
    /// The API key.
    #[serde(default)]
    pub api_key: String,
    /// The model; the CLI's default when empty.
    #[serde(default)]
    pub model: String,
    /// The effort level; the CLI's default when empty.
    #[serde(default)]
    pub effort: String,
    /// The endpoint, for Deepseek, OpenRouter, OpenAI-compatible and Cloudflare.
    #[serde(default)]
    pub base_url: String,
    /// A token that can read the account's analytics, for Cloudflare's usage.
    #[serde(default)]
    pub analytics_token: String,
    /// Other models a worker may be given, chosen per item by an agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<ModelOption>,
}

/// The alternatives as the settings form shows them, one per line:
/// `model | effort | when to use it`.
pub fn alternatives_text(alternatives: &[ModelOption]) -> String {
    let field = |s: &Option<String>| s.clone().unwrap_or_default();
    alternatives
        .iter()
        .map(|a| {
            format!(
                "{} | {} | {}",
                field(&a.model),
                field(&a.effort),
                field(&a.description)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reads the settings form's alternatives, skipping blank lines. A line
/// that names neither a model nor an effort is skipped too.
pub fn parse_alternatives(text: &str) -> Vec<ModelOption> {
    let opt = |s: Option<&str>| s.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '|');
            let option = ModelOption {
                model: opt(parts.next()),
                effort: opt(parts.next()),
                description: opt(parts.next()),
            };
            (option.model.is_some() || option.effort.is_some()).then_some(option)
        })
        .collect()
}

impl std::fmt::Debug for ProviderSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderSettings")
            .field("provider", &self.provider)
            .field("enabled", &self.enabled)
            .field("use_api_key", &self.use_api_key)
            .field(
                "api_key",
                &if self.api_key.is_empty() { "" } else { "<set>" },
            )
            .field("model", &self.model)
            .field("effort", &self.effort)
            .field("base_url", &self.base_url)
            .field(
                "analytics_token",
                &if self.analytics_token.is_empty() {
                    ""
                } else {
                    "<set>"
                },
            )
            .field("alternatives", &self.alternatives)
            .finish()
    }
}

impl ProviderSettings {
    fn new(provider: Provider) -> Self {
        Self {
            provider,
            enabled: true,
            use_api_key: !provider.supports_plan(),
            api_key: String::new(),
            model: String::new(),
            effort: String::new(),
            base_url: String::new(),
            analytics_token: String::new(),
            alternatives: Vec::new(),
        }
    }

    /// The runnable configuration these settings describe.
    pub fn config(&self) -> ProviderConfig {
        let auth = if self.use_api_key || !self.provider.supports_plan() {
            Auth::ApiKey {
                key: self.api_key.trim().to_string(),
            }
        } else {
            Auth::Plan
        };
        let opt = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        ProviderConfig {
            provider: self.provider,
            auth,
            model: opt(&self.model),
            effort: opt(&self.effort),
            base_url: opt(&self.base_url),
            analytics_token: opt(&self.analytics_token),
            alternatives: self.alternatives.clone(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            workers: 1,
            active: Provider::Anthropic,
            providers: Provider::ALL.map(ProviderSettings::new).to_vec(),
            projects: Vec::new(),
            cli_dir: None,
            max_turns: DEFAULT_MAX_TURNS,
            max_held: DEFAULT_MAX_HELD,
            reassess_after_turns: 0,
            limits: UsageLimits::default(),
            fallbacks: Vec::new(),
            balancing: Balancing::default(),
            suggestion_retention_days: DEFAULT_RETENTION_DAYS,
            follow_all_comments: false,
            follow_ci_logs: false,
            auto_update: false,
            max_unreviewed_reworks: DEFAULT_MAX_UNREVIEWED_REWORKS,
            claim_order: ClaimOrder::default(),
            research: Research::default(),
        }
    }
}

impl Settings {
    /// Loads the settings from `root`, or the defaults if there is no file.
    pub fn load(root: &Path) -> Result<Self, ServerError> {
        let path = root.join(SETTINGS_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(ServerError::Io { path, source }),
        };
        let mut settings: Self =
            toml::from_str(&text).map_err(|source| ServerError::Parse { path, source })?;
        for provider in Provider::ALL {
            if settings.provider(provider).is_none() {
                settings.providers.push(ProviderSettings::new(provider));
            }
        }
        Ok(settings)
    }

    /// Writes the settings to `root`, readable by the owner only since they
    /// hold API keys.
    pub fn save(&self, root: &Path) -> Result<(), ServerError> {
        let path = root.join(SETTINGS_FILE);
        let tmp = root.join(format!(".{SETTINGS_FILE}.tmp"));
        let text = toml::to_string_pretty(self).map_err(ServerError::Serialize)?;
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |source| ServerError::Io { path, source }
        };
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io(&tmp))?;
        file.write_all(text.as_bytes()).map_err(io(&tmp))?;
        file.sync_all().map_err(io(&tmp))?;
        fs::rename(&tmp, &path).map_err(io(&path))
    }

    /// The settings of `provider`.
    pub fn provider(&self, provider: Provider) -> Option<&ProviderSettings> {
        self.providers.iter().find(|p| p.provider == provider)
    }

    /// The settings of `provider`, for editing.
    pub fn provider_mut(&mut self, provider: Provider) -> &mut ProviderSettings {
        let index = match self.providers.iter().position(|p| p.provider == provider) {
            Some(index) => index,
            None => {
                self.providers.push(ProviderSettings::new(provider));
                self.providers.len() - 1
            }
        };
        &mut self.providers[index]
    }

    /// The active provider's configuration, checked to be runnable.
    pub fn active_config(&self) -> Result<ProviderConfig, String> {
        if !self.is_enabled(self.active) {
            return Err(format!("{} is disabled", self.active.label()));
        }
        let config = self
            .provider(self.active)
            .cloned()
            .unwrap_or_else(|| ProviderSettings::new(self.active))
            .config();
        config.validate().map_err(|e: ConfigError| e.to_string())?;
        Ok(config)
    }

    /// Whether `provider` may run work.
    pub fn is_enabled(&self, provider: Provider) -> bool {
        self.provider(provider).is_none_or(|p| p.enabled)
    }

    /// The pool configuration, with project paths resolved against `root`.
    /// An unrunnable active provider is passed through as is; check
    /// [`Settings::active_config`] before starting.
    /// Fallbacks that are the active provider, repeated, disabled, or not
    /// runnable (no API key, say) are left out.
    pub fn pool_config(&self, root: &Path) -> PoolConfig {
        let config = |provider| {
            self.provider(provider)
                .cloned()
                .unwrap_or_else(|| ProviderSettings::new(provider))
                .config()
        };
        let provider = config(self.active);
        let mut fallbacks: Vec<ProviderConfig> = Vec::new();
        for &p in &self.fallbacks {
            let fallback = config(p);
            if p != self.active
                && self.is_enabled(p)
                && !fallbacks.iter().any(|f| f.provider == p)
                && fallback.validate().is_ok()
            {
                fallbacks.push(fallback);
            }
        }
        let projects = self
            .projects
            .iter()
            .map(|p| Project {
                spec_dir: resolve(root, &p.spec_dir),
                repo: resolve(root, &p.repo),
                ..p.clone()
            })
            .collect();
        PoolConfig {
            workers: self.workers,
            provider,
            projects,
            cli_dir: self.cli_dir.clone(),
            max_turns: self.max_turns.max(1),
            max_held: self.max_held.max(1),
            reassess_after_turns: self.reassess_after_turns,
            limits: self.limits.clone(),
            fallbacks,
            balancing: self.balancing.clone(),
            stall_after: DEFAULT_STALL_AFTER,
            suggestion_retention: Duration::from_secs(
                u64::from(self.suggestion_retention_days) * 24 * 60 * 60,
            ),
            follow_all_comments: self.follow_all_comments,
            follow_ci_logs: self.follow_ci_logs,
            max_unreviewed_reworks: self.max_unreviewed_reworks,
            claim_order: self.claim_order,
            research: self.research.clone(),
        }
    }
}

/// `path` against `root`, with `..` and symlinks resolved when it exists,
/// so `../phase` reads as `/home/me/dev/phase` in results and logs.
fn resolve(root: &Path, path: &Path) -> PathBuf {
    let joined = root.join(path);
    fs::canonicalize(&joined).unwrap_or(joined)
}

#[cfg(test)]
mod tests {
    // Test code asserts rather than propagating; see Rust code review.
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn missing_file_gives_defaults_for_every_provider() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(dir.path()).unwrap();
        assert_eq!(settings.providers.len(), Provider::ALL.len());
        assert!(!settings.provider(Provider::Anthropic).unwrap().use_api_key);
        assert!(settings.provider(Provider::Deepseek).unwrap().use_api_key);
    }

    #[test]
    fn round_trips_and_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings {
            workers: 3,
            ..Settings::default()
        };
        settings.provider_mut(Provider::OpenAi).api_key = "sk-1".into();
        settings
            .projects
            .push(Project::new("phase", "spec/phase", "../phase"));
        settings.save(dir.path()).unwrap();

        let mode = fs::metadata(dir.path().join(SETTINGS_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(Settings::load(dir.path()).unwrap(), settings);
    }

    #[test]
    fn alternatives_round_trip_through_the_form_text() {
        let text = "opus | high | hard, cross-cutting changes\n\n | | \nhaiku||docs only";
        let parsed = parse_alternatives(text);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].model.as_deref(), Some("opus"));
        assert_eq!(parsed[0].effort.as_deref(), Some("high"));
        assert_eq!(parsed[1].effort, None);
        assert_eq!(parsed[1].description.as_deref(), Some("docs only"));
        assert_eq!(parse_alternatives(&alternatives_text(&parsed)), parsed);
    }

    #[test]
    fn plan_mode_keeps_key_but_does_not_use_it() {
        let mut p = ProviderSettings::new(Provider::Gemini);
        p.api_key = "k".into();
        assert_eq!(p.config().auth, Auth::Plan);
        p.use_api_key = true;
        assert_eq!(p.config().auth, Auth::ApiKey { key: "k".into() });
    }

    #[test]
    fn pool_config_resolves_relative_paths() {
        let mut settings = Settings::default();
        settings
            .projects
            .push(Project::new("phase", "spec/phase", "/abs/phase"));
        let config = settings.pool_config(Path::new("/root"));
        assert_eq!(config.projects[0].spec_dir, Path::new("/root/spec/phase"));
        assert_eq!(config.projects[0].repo, Path::new("/abs/phase"));
    }

    #[test]
    fn pool_config_keeps_only_runnable_distinct_fallbacks() {
        let mut settings = Settings::default();
        settings.provider_mut(Provider::OpenAi).use_api_key = true; // no key
        settings.fallbacks = vec![
            Provider::Anthropic, // the active one
            Provider::Gemini,
            Provider::OpenAi,
            Provider::Gemini,
        ];
        let fallbacks: Vec<_> = settings
            .pool_config(Path::new("/root"))
            .fallbacks
            .iter()
            .map(|f| f.provider)
            .collect();
        assert_eq!(fallbacks, vec![Provider::Gemini]);
    }

    #[test]
    fn disabled_providers_are_not_active_or_fallbacks() {
        let mut settings = Settings {
            fallbacks: vec![Provider::Gemini, Provider::Anthropic],
            ..Settings::default()
        };
        settings.provider_mut(Provider::Gemini).enabled = false;
        let pool = settings.pool_config(Path::new("/root"));
        assert!(pool.fallbacks.is_empty());

        settings.provider_mut(Provider::Anthropic).enabled = false;
        assert_eq!(
            settings.active_config().unwrap_err(),
            "Anthropic (Claude) is disabled"
        );
    }

    #[test]
    fn missing_enabled_field_means_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut text = toml::to_string_pretty(&Settings::default()).unwrap();
        text = text.replace("enabled = true\n", "");
        fs::write(dir.path().join(SETTINGS_FILE), text).unwrap();
        let settings = Settings::load(dir.path()).unwrap();
        assert!(settings.providers.iter().all(|p| p.enabled));
    }

    #[test]
    fn debug_hides_key() {
        let mut p = ProviderSettings::new(Provider::OpenAi);
        p.api_key = "sk-secret".into();
        assert!(!format!("{p:?}").contains("sk-secret"));
    }

    #[test]
    fn pool_config_normalizes_existing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("control");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(dir.path().join("phase")).unwrap();
        let mut settings = Settings::default();
        settings
            .projects
            .push(Project::new("phase", "spec/phase", "../phase"));
        let config = settings.pool_config(&root);
        assert_eq!(
            config.projects[0].repo,
            fs::canonicalize(dir.path().join("phase")).unwrap()
        );
    }
}
