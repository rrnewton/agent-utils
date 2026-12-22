//! Project configuration for the `local-ci-hub` front door: the TOML
//! `local-ci-hub.toml` shape the Python edition established
//! (`py/local_ci_hub/config.py`), with the same sections, defaults and
//! discovery order.
//!
//! Two deliberate tightenings over the Python loader, both named in
//! #2467: unknown keys refuse (every section denies unknown fields, as
//! [`crate::deployment`] already does for deployment data), and a
//! `[receipt] digest_command` refuses — digests are computed by the
//! one canonical serializer in [`crate::digest`], never delegated to a
//! subprocess (a delegated digest may exist only as a test oracle).
//!
//! Relative paths resolve against the configuration root (the config
//! file's directory), exactly as the Python loader resolves them.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Built-in default project name.
pub const DEFAULT_NAME: &str = "example";
/// Built-in default ledger team.
pub const DEFAULT_TEAM: &str = "team";
/// Built-in default ledger location, relative to the config root.
pub const DEFAULT_LEDGER_PATH: &str = "ci-ledger";
/// Built-in default producer name.
pub const DEFAULT_PRODUCER: &str = "local-ci-hub";
/// Built-in default validate admission slots.
pub const DEFAULT_ADMISSION_SLOTS: u32 = 2;

/// Raw `[project]` section.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectSection {
    name: Option<String>,
    #[serde(default)]
    repos: Vec<toml::Value>,
    repo: Option<String>,
}

/// Raw `[validate]` section.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidateSection {
    command: Option<Vec<String>>,
    #[serde(default)]
    cells: Vec<String>,
    admission_slots: Option<u32>,
    journal_root: Option<String>,
    full_dag_path: Option<String>,
    full_label: Option<String>,
    branch: Option<String>,
    remote: Option<String>,
    fetch_floor: Option<bool>,
    disk_floor_bytes: Option<u64>,
    mem_available_floor_bytes: Option<u64>,
    max_loadavg_1m: Option<f64>,
    cleanup_pending_max: Option<u32>,
    child_deadline_seconds: Option<u64>,
    scope_command: Option<Vec<String>>,
    #[serde(default)]
    scope_commands: BTreeMap<String, Vec<String>>,
}

/// Raw `[ledger.location]` table.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerLocation {
    path: Option<String>,
    repo_path: Option<String>,
}

/// Raw `[ledger]` section.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerSection {
    #[serde(default)]
    location: LedgerLocation,
    team: Option<String>,
    publish: Option<String>,
    evidence_root: Option<String>,
    #[serde(default)]
    counted_repos: Vec<String>,
    repo: Option<String>,
    #[serde(default)]
    repo_aliases: Vec<String>,
    producer: Option<String>,
    producers: Option<Vec<String>>,
}

/// Raw `[remote]` section.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteSection {
    provider: Option<String>,
    #[serde(default)]
    workflows: Vec<String>,
}

/// Raw `[receipt]` section.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptSection {
    qualifying: Option<Vec<String>>,
    require_full_evidence: Option<bool>,
    release_payload: Option<toml::Table>,
    digest_command: Option<Vec<String>>,
    admission_kinds: Option<Vec<String>>,
    #[serde(default)]
    known_gaps: Vec<String>,
    #[serde(default)]
    era_records: Vec<String>,
}

/// Raw `[health]` section.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct HealthSection {
    #[serde(default)]
    probes: Vec<toml::Table>,
}

/// Raw `[metrics]` section (see [`crate::green_hours`]).
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct MetricsSection {
    store_dir: Option<String>,
    repo: Option<String>,
    #[serde(default)]
    workflows: Vec<String>,
    runs_dir: Option<String>,
    artifacts_dir: Option<String>,
    remote: Option<String>,
    landing_branch: Option<String>,
    matrix_prefix: Option<String>,
    journal_dir_field: Option<String>,
    journal_layout: Option<String>,
    daily_spool: Option<String>,
    #[serde(default)]
    lines: Vec<MetricsLine>,
}

/// Raw `[[metrics.lines]]` entry: one measured line.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct MetricsLine {
    name: Option<String>,
    kind: Option<String>,
    repo: Option<String>,
    branch: Option<String>,
}

/// Raw `[land]` section.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct LandSection {
    state_dir: Option<String>,
}

/// The whole TOML document, pre-defaulting.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    metrics: MetricsSection,
    #[serde(default)]
    project: ProjectSection,
    #[serde(default)]
    validate: ValidateSection,
    #[serde(default)]
    ledger: LedgerSection,
    #[serde(default)]
    remote: RemoteSection,
    #[serde(default)]
    receipt: ReceiptSection,
    #[serde(default)]
    health: HealthSection,
    #[serde(default)]
    land: LandSection,
}

/// One project's validated configuration, with Python-edition defaults
/// applied and relative paths resolved against `root`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectConfig {
    /// The file this config was loaded from (the would-be path when
    /// no file exists and defaults apply).
    pub path: PathBuf,
    /// Root relative paths resolved against.
    pub root: PathBuf,
    /// True when a real file was parsed; false for local-only defaults.
    pub loaded: bool,
    /// `[project] name`.
    pub name: String,
    /// `[project] repos` (opaque project data, carried verbatim).
    pub repos: Vec<toml::Value>,
    /// Repository name rows are judged for (`[project] repo`, else
    /// `[ledger] repo`).
    pub repo: Option<String>,
    /// `[validate] command`.
    pub validate_command: Vec<String>,
    /// `[validate] cells`.
    pub cells: Vec<String>,
    /// `[validate] admission_slots`.
    pub admission_slots: u32,
    /// `[validate] branch`: the landing branch whose observed tip
    /// is the run engine's admission floor.
    pub validate_branch: String,
    /// `[validate] remote`: the remote whose tracking ref names the
    /// floor, when the floor is not a local branch.
    pub validate_remote: Option<String>,
    /// `[validate] fetch_floor`: fetch the floor ref under the
    /// admission lock before observing it (default true when a
    /// remote is configured).
    pub fetch_floor: bool,
    /// `[validate] disk_floor_bytes`: free bytes the state
    /// filesystem must hold for a run to be admitted (0 disables).
    pub disk_floor_bytes: u64,
    /// `[validate] mem_available_floor_bytes`: available host RAM
    /// in bytes required for a run to be admitted (0 disables).
    pub mem_available_floor_bytes: u64,
    /// `[validate] max_loadavg_1m`: optional 1-minute host load
    /// average ceiling above which admission refuses (`None` disables).
    pub max_loadavg_1m: Option<f64>,
    /// `[validate] cleanup_pending_max`: journaled cleanup debt
    /// beyond which admission refuses (absent means unbounded).
    pub cleanup_pending_max: Option<u32>,
    /// `[validate] child_deadline_seconds`: validator deadline whose
    /// expiry is could-not-run, never a failure (0/absent: none).
    pub child_deadline_seconds: u64,
    /// `[validate] scope_command`: optional argv run in the
    /// materialized checkout to classify the validation scope.
    pub scope_command: Option<Vec<String>>,
    /// `[validate] scope_commands`: optional map from classified
    /// scope name to validator command argv override.
    pub scope_commands: BTreeMap<String, Vec<String>>,
    /// Resolved `[ledger.location] path`/`repo_path`: the checkout or
    /// directory holding the ledger shards.
    pub ledger_dir: PathBuf,
    /// Whether `[ledger.location]` named a path at all (the read side
    /// only lets an explicit location steer its `--repo` default).
    pub ledger_dir_explicit: bool,
    /// `[ledger] team`.
    pub team: String,
    /// `[ledger] publish` (`none` | `git`).
    pub publish: String,
    /// Resolved `[ledger] evidence_root`, when present.
    pub evidence_root: Option<PathBuf>,
    /// `[ledger] counted_repos`: repositories whose rows count toward
    /// verdicts (empty counts every repository).
    pub counted_repos: Vec<String>,
    /// `[ledger] repo_aliases`.
    pub repo_aliases: Vec<String>,
    /// `[ledger] producer`.
    pub producer: String,
    /// `[ledger] producers`.
    pub producers: Vec<String>,
    /// `[remote] provider` (`none` | `github`).
    pub provider: String,
    /// `[remote] workflows`.
    pub workflows: Vec<String>,
    /// `[receipt] qualifying` rules (subset of `local-ledger-pass`,
    /// `remote-pass`).
    pub qualifying: Vec<String>,
    /// `[receipt] require_full_evidence` (legacy switch, kept so
    /// existing configurations still load).
    pub require_full_evidence: bool,
    /// `[receipt.release_payload]` (project data, carried verbatim).
    pub release_payload: Option<toml::Table>,
    /// `[receipt] admission_kinds`.
    pub admission_kinds: Vec<String>,
    /// `[receipt] known_gaps`.
    pub known_gaps: Vec<String>,
    /// `[receipt] era_records`.
    pub era_records: Vec<String>,
    /// `[health] probes` (project data, carried verbatim).
    pub probes: Vec<toml::Table>,
    /// Resolved `[land] state_dir`.
    pub state_dir: PathBuf,
    /// Whether `[land] state_dir` was explicit in the file.
    /// Without one, a loaded config resolves its state root
    /// from the host-limits file (its `paths.state_root`, or
    /// the built-in), so retained runs are never silently
    /// orphaned by a host-file edit: `run doctor` reports the
    /// divergence when handles sit under another root.
    pub state_dir_explicit: bool,
    /// The green-hours configuration built from `[metrics]` plus
    /// the shared keys it falls back to.
    pub metrics: crate::green_hours::GreenHoursConfig,
    /// The green-time (form B) inputs built from `[metrics]`.
    pub green_time: crate::green_hours::GreenTimeInputs,
}

fn resolve(root: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

impl ProjectConfig {
    /// Local-only defaults for a project with no config file, exactly
    /// as the Python loader's no-file branch: ledger under
    /// `<root>/ci-ledger`, state under `<root>/ignored/local-ci-hub`.
    pub fn defaults(root: &Path) -> Self {
        let mut config = Self::from_raw(RawConfig::default(), root.to_path_buf(), false)
            .expect("default raw config is valid");
        config.path = PathBuf::from("local-ci-hub.toml");
        config.ledger_dir = root.join(DEFAULT_LEDGER_PATH);
        config.state_dir = root.join("ignored/local-ci-hub");
        config
    }

    /// Parse and validate one TOML document, resolving relative paths
    /// against `root`.
    pub fn from_toml(text: &str, root: &Path) -> Result<Self, String> {
        let raw: RawConfig =
            toml::from_str(text).map_err(|e| format!("invalid project config: {e}"))?;
        Self::from_raw(raw, root.to_path_buf(), true)
    }

    /// Load and validate the config file at `path`; relative paths
    /// resolve against the file's directory.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read project config {}: {e}", path.display()))?;
        let root = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let mut config = Self::from_toml(&text, &root)?;
        config.path = path.to_path_buf();
        Ok(config)
    }

    /// The repository identities whose rows count toward verdicts:
    /// `counted_repos ∪ repo_aliases ∪ {repo}`, exactly the Python
    /// receipt allow-list. The set may be empty (then no row naming
    /// a repository counts); callers with no project config at all
    /// keep the deployment reader's count-everything default instead.
    pub fn counted_repo_set(&self) -> BTreeSet<String> {
        let mut set: BTreeSet<String> = self.counted_repos.iter().cloned().collect();
        set.extend(self.repo_aliases.iter().cloned());
        if let Some(repo) = &self.repo {
            set.insert(repo.clone());
        }
        set
    }

    /// Discover a project config under `base`, in the Python loader's
    /// order: `local-ci-hub.toml`, then `ci/local-ci-hub.toml`.
    pub fn discover(base: &Path) -> Option<PathBuf> {
        [
            base.join("local-ci-hub.toml"),
            base.join("ci/local-ci-hub.toml"),
        ]
        .into_iter()
        .find(|candidate| candidate.exists())
    }

    fn from_raw(raw: RawConfig, root: PathBuf, loaded: bool) -> Result<Self, String> {
        if raw.receipt.digest_command.is_some() {
            return Err(
                "project config [receipt] digest_command is refused: digests are \
                 computed by the core's one canonical serializer, never delegated \
                 to a subprocess"
                    .to_owned(),
            );
        }
        let qualifying = raw
            .receipt
            .qualifying
            .unwrap_or_else(|| vec!["local-ledger-pass".to_owned()]);
        let unknown: Vec<&String> = qualifying
            .iter()
            .filter(|q| q.as_str() != "local-ledger-pass" && q.as_str() != "remote-pass")
            .collect();
        if !unknown.is_empty() {
            return Err(format!(
                "unknown qualifying rules: {}",
                unknown
                    .iter()
                    .map(|q| q.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(max_load) = raw.validate.max_loadavg_1m {
            if !max_load.is_finite() || max_load <= 0.0 {
                return Err(
                    "project config [validate] max_loadavg_1m must be a finite positive number"
                        .to_owned(),
                );
            }
        }
        if let Some(cmd) = &raw.validate.scope_command {
            if cmd.is_empty() {
                return Err("project config [validate] scope_command must not be empty".to_owned());
            }
        }
        for (scope, cmd) in &raw.validate.scope_commands {
            if scope.trim().is_empty() {
                return Err(
                    "project config [validate] scope_commands key must not be empty".to_owned(),
                );
            }
            if cmd.is_empty() {
                return Err(format!(
                    "project config [validate] scope_commands.{scope} must not be empty"
                ));
            }
        }
        let provider = raw.remote.provider.unwrap_or_else(|| "none".to_owned());
        if provider == "none" && qualifying.iter().any(|q| q == "remote-pass") {
            return Err("qualifying includes remote-pass but remote.provider is none".to_owned());
        }
        let ledger_explicit = raw.ledger.location.path.clone().or(raw
            .ledger
            .location
            .repo_path
            .clone());
        let ledger_dir_explicit = ledger_explicit.is_some();
        let ledger_raw = ledger_explicit.unwrap_or_else(|| DEFAULT_LEDGER_PATH.to_owned());
        let state_dir_explicit = raw.land.state_dir.is_some();
        let state_dir = match &raw.land.state_dir {
            Some(value) => resolve(&root, value),
            // A loaded config without an explicit state_dir
            // resolves through the host-limits file (its
            // paths.state_root or the built-in), so every
            // instance on the host shares one state root.
            None if loaded => crate::host_limits::resolved_state_root(),
            None => root.join("ignored/local-ci-hub"),
        };
        let metrics = {
            let m = &raw.metrics;
            let team = raw
                .ledger
                .team
                .clone()
                .unwrap_or_else(|| DEFAULT_TEAM.to_owned());
            let primary_branch = m
                .landing_branch
                .clone()
                .unwrap_or_else(|| "main".to_owned());
            let mut lines: Vec<crate::green_hours::LineConfig> = m
                .lines
                .iter()
                .map(|line| crate::green_hours::LineConfig {
                    name: line.name.clone().unwrap_or_else(|| DEFAULT_NAME.to_owned()),
                    kind: line.kind.clone().unwrap_or_else(|| "validate".to_owned()),
                    repo: line
                        .repo
                        .as_deref()
                        .map(|value| resolve(&root, value))
                        .unwrap_or_else(|| root.clone()),
                    branch: line
                        .branch
                        .clone()
                        .unwrap_or_else(|| primary_branch.clone()),
                })
                .collect();
            if lines.is_empty() {
                lines.push(crate::green_hours::LineConfig {
                    name: raw
                        .project
                        .name
                        .clone()
                        .unwrap_or_else(|| DEFAULT_NAME.to_owned()),
                    kind: "validate".to_owned(),
                    repo: root.clone(),
                    branch: primary_branch,
                });
            }
            crate::green_hours::GreenHoursConfig {
                team,
                runs_dir: m
                    .runs_dir
                    .as_deref()
                    .map(|value| resolve(&root, value))
                    .unwrap_or_else(|| root.join("ignored/validate/runs")),
                artifacts_dir: m
                    .artifacts_dir
                    .as_deref()
                    .map(|value| resolve(&root, value))
                    .unwrap_or_else(|| root.join("ignored/validate/artifacts")),
                lines,
                rule: crate::green_hours::Rule::CommitState,
                push_records: None,
                classifications: None,
                full_dag_path: raw.validate.full_dag_path.clone(),
                full_label: raw
                    .validate
                    .full_label
                    .clone()
                    .unwrap_or_else(|| "full".to_owned()),
                matrix_prefix: m.matrix_prefix.clone().unwrap_or_else(|| "e2e.".to_owned()),
                journal_dir_field: m
                    .journal_dir_field
                    .clone()
                    .unwrap_or_else(|| "journal_dir".to_owned()),
                journal_layout: m
                    .journal_layout
                    .clone()
                    .unwrap_or_else(|| "{run}/dag-runner".to_owned()),
                daily_spool: m.daily_spool.as_deref().map(|value| resolve(&root, value)),
                remote: m.remote.clone().unwrap_or_else(|| "origin".to_owned()),
            }
        };
        let green_time = {
            let store_dir = raw
                .metrics
                .store_dir
                .as_deref()
                .map(|value| resolve(&root, value))
                .unwrap_or_else(|| root.join("ignored/ci-hub"));
            let repo = raw
                .metrics
                .repo
                .clone()
                .or_else(|| raw.project.repo.clone())
                .or_else(|| raw.ledger.repo.clone())
                .unwrap_or_default();
            let mut inputs = crate::green_hours::GreenTimeInputs::from_store_dir(store_dir, repo);
            inputs.branch = raw
                .metrics
                .landing_branch
                .clone()
                .unwrap_or_else(|| "main".to_owned());
            inputs.workflows = raw.metrics.workflows.clone();
            inputs.ledger_repo = root.clone();
            inputs.evidence_root = raw
                .ledger
                .evidence_root
                .as_deref()
                .map(|value| resolve(&root, value));
            // Same rule as the read side: a loaded project config
            // carries its allow-list even when empty.
            inputs.counted_repos = if !loaded {
                None
            } else {
                let mut set: std::collections::BTreeSet<String> =
                    raw.ledger.counted_repos.iter().cloned().collect();
                set.extend(raw.ledger.repo_aliases.iter().cloned());
                if let Some(repo) = raw.project.repo.clone().or_else(|| raw.ledger.repo.clone()) {
                    set.insert(repo);
                }
                Some(set)
            };
            inputs
        };
        Ok(Self {
            path: PathBuf::from("local-ci-hub.toml"),
            loaded,
            root: root.clone(),
            name: raw.project.name.unwrap_or_else(|| DEFAULT_NAME.to_owned()),
            repos: raw.project.repos,
            repo: raw.project.repo.or(raw.ledger.repo),
            validate_command: raw
                .validate
                .command
                .unwrap_or_else(|| vec!["make".to_owned(), "validate".to_owned()]),
            cells: raw.validate.cells,
            admission_slots: raw
                .validate
                .admission_slots
                .unwrap_or(DEFAULT_ADMISSION_SLOTS),
            validate_branch: raw
                .validate
                .branch
                .clone()
                .unwrap_or_else(|| "main".to_owned()),
            validate_remote: raw.validate.remote.clone(),
            fetch_floor: raw.validate.fetch_floor.unwrap_or(true),
            disk_floor_bytes: raw.validate.disk_floor_bytes.unwrap_or(0),
            mem_available_floor_bytes: raw.validate.mem_available_floor_bytes.unwrap_or(0),
            max_loadavg_1m: raw.validate.max_loadavg_1m,
            cleanup_pending_max: raw.validate.cleanup_pending_max,
            child_deadline_seconds: raw.validate.child_deadline_seconds.unwrap_or(0),
            scope_command: raw.validate.scope_command,
            scope_commands: raw.validate.scope_commands,
            ledger_dir: resolve(&root, &ledger_raw),
            ledger_dir_explicit,
            team: raw.ledger.team.unwrap_or_else(|| DEFAULT_TEAM.to_owned()),
            publish: raw.ledger.publish.unwrap_or_else(|| "none".to_owned()),
            evidence_root: raw
                .ledger
                .evidence_root
                .as_deref()
                .map(|value| resolve(&root, value)),
            counted_repos: raw.ledger.counted_repos,
            repo_aliases: raw.ledger.repo_aliases,
            producer: raw
                .ledger
                .producer
                .unwrap_or_else(|| DEFAULT_PRODUCER.to_owned()),
            producers: raw
                .ledger
                .producers
                .unwrap_or_else(|| vec![DEFAULT_PRODUCER.to_owned()]),
            provider,
            workflows: raw.remote.workflows,
            qualifying,
            require_full_evidence: raw.receipt.require_full_evidence.unwrap_or(true),
            release_payload: raw.receipt.release_payload,
            admission_kinds: raw
                .receipt
                .admission_kinds
                .unwrap_or_else(|| vec!["host-limits-live".to_owned()]),
            known_gaps: raw.receipt.known_gaps,
            era_records: raw.receipt.era_records,
            probes: raw.health.probes,
            green_time,
            metrics,
            state_dir,
            state_dir_explicit,
        })
    }
}
