//! Deployment configuration for the `local-ci-hub` front door.
//!
//! Deployment vocabulary (repository location, pinned head, field names,
//! fixture producers) arrives as data in a JSON file, never as literals
//! in clause logic. The front door reads the file through `--config`;
//! this module owns its shape, validation, and mapping back to the
//! documented command-line flags so tests can pin that mapping without
//! running the binary.

use serde::Deserialize;
use std::path::Path;

/// Built-in default for `--repo`.
pub const DEFAULT_REPO: &str = ".";
/// Built-in default for `--git-ref`.
pub const DEFAULT_GIT_REF: &str = "HEAD";
/// Built-in default for `--binding-tree-field`.
pub const DEFAULT_BINDING_TREE_FIELD: &str = "tree";
/// Built-in default for `--evidence-head-field`.
pub const DEFAULT_EVIDENCE_HEAD_FIELD: &str = "validated_head_sha";

/// One configured store connector (`stores[]` entry).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    /// Connector id (cursor authority for its reads).
    pub id: String,
    /// `record`, `publish`, or `local`.
    pub role: String,
    /// `memory`, `local`, `git`, or `wire`.
    pub kind: String,
    /// Local store root (kind `local`).
    pub root: Option<String>,
    /// Checkout/repo path (kind `git`).
    pub repo: Option<String>,
    /// Evidence archive root for object fetch.
    pub evidence_root: Option<String>,
    /// Plugin command argv (kind `wire`).
    pub command: Option<Vec<String>>,
}

/// Publication settings (`publish` object).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishSettings {
    /// Dedicated clean checkout of the ledger repository.
    pub checkout: String,
    /// Remote name (default `origin`).
    pub remote: Option<String>,
    /// Branch name (default `main`).
    pub branch: Option<String>,
    /// Publish attempts (default 5).
    pub attempts: Option<u32>,
    /// Seconds to wait for the publisher checkout flock
    /// (default 60, maximum 86400). Older binaries refuse a
    /// config naming this field at all (unknown fields are
    /// denied), so omit it in configs shared with them.
    pub lock_wait_seconds: Option<u64>,
    /// Committer/author name (explicit, never inherited).
    pub identity_name: String,
    /// Committer/author email.
    pub identity_email: String,
    /// One final commit-message attribution line, when required.
    pub attribution: Option<String>,
    /// Serialized-writer command argv (`<argv> publish <commit>`),
    /// replacing the direct push.
    pub writer: Option<Vec<String>>,
}

/// One deployment's front-door settings, as stored in a `--config` file.
///
/// Every field is optional in the file: an absent key (or, for the two
/// path-or-null keys, an explicit `null`) keeps the built-in default.
/// List keys replace, never append to, any default list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentConfig {
    /// Git repository holding the ledger shards (`--repo`).
    pub repo: Option<String>,
    /// Ref or commit whose git objects are the read authority
    /// (`--git-ref`).
    pub git_ref: Option<String>,
    /// Evidence archive root holding `run-evidence/` objects
    /// (`--evidence-root`); `null` means no evidence source.
    pub evidence_root: Option<String>,
    /// Field naming the validated tree for derived evidence bindings
    /// (`--binding-tree-field`).
    pub binding_tree_field: Option<String>,
    /// Extra base-evidence field names (repeatable `--base-field`).
    #[serde(default)]
    pub base_fields: Vec<String>,
    /// Admission-fixture producer names (repeatable
    /// `--fixture-producer`).
    #[serde(default)]
    pub fixture_producers: Vec<String>,
    /// Field naming the validated head for typed evidence
    /// canonicalization (`--evidence-head-field`).
    pub evidence_head_field: Option<String>,
    /// Index file path (`--index`); `null` means an ephemeral
    /// in-memory index.
    pub index: Option<String>,
    /// Configured store connectors (fan-out write set).
    #[serde(default)]
    pub stores: Vec<StoreConfig>,
    /// Connector id that is the single read authority.
    pub read_authority: Option<String>,
    /// Local spool directory for publish-bound batches.
    pub spool_dir: Option<String>,
    /// Publication settings, when publishing to git.
    pub publish: Option<PublishSettings>,
}

fn require_non_empty(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("deployment config field {field} must not be empty"));
    }
    Ok(())
}

impl DeploymentConfig {
    /// Parse and validate one config document (JSON text).
    pub fn from_json(text: &str) -> Result<Self, String> {
        let config: Self =
            serde_json::from_str(text).map_err(|e| format!("invalid deployment config: {e}"))?;
        config.validate()?;
        Ok(config)
    }

    /// Load and validate the config file at `path`.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read deployment config {}: {e}", path.display()))?;
        Self::from_json(&text)
    }

    /// Check every present value is usable as deployment data.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(value) = &self.repo {
            require_non_empty("repo", value)?;
        }
        if let Some(value) = &self.git_ref {
            require_non_empty("git_ref", value)?;
        }
        if let Some(value) = &self.evidence_root {
            require_non_empty("evidence_root", value)?;
        }
        if let Some(value) = &self.binding_tree_field {
            require_non_empty("binding_tree_field", value)?;
        }
        for value in &self.base_fields {
            require_non_empty("base_fields", value)?;
        }
        for value in &self.fixture_producers {
            require_non_empty("fixture_producers", value)?;
        }
        if let Some(value) = &self.evidence_head_field {
            require_non_empty("evidence_head_field", value)?;
        }
        if let Some(value) = &self.index {
            require_non_empty("index", value)?;
        }
        if let Some(value) = &self.spool_dir {
            require_non_empty("spool_dir", value)?;
        }
        if let Some(value) = &self.read_authority {
            require_non_empty("read_authority", value)?;
            if !self.stores.iter().any(|s| s.id == *value) {
                return Err("deployment config read_authority names no configured store".to_owned());
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        for store in &self.stores {
            require_non_empty("stores[].id", &store.id)?;
            if !ids.insert(store.id.clone()) {
                return Err(format!(
                    "deployment config duplicates store id {:?}",
                    store.id
                ));
            }
            if !matches!(store.role.as_str(), "record" | "publish" | "local") {
                return Err(format!(
                    "deployment config store {:?} has unknown role {:?}",
                    store.id, store.role
                ));
            }
            match store.kind.as_str() {
                "memory" => {}
                "local" => match &store.root {
                    Some(root) => require_non_empty("stores[].root", root)?,
                    None => return Err("deployment config local store needs root".to_owned()),
                },
                "git" => match &store.repo {
                    Some(repo) => require_non_empty("stores[].repo", repo)?,
                    None => return Err("deployment config git store needs repo".to_owned()),
                },
                "wire" => match &store.command {
                    Some(command) if !command.is_empty() => {}
                    _ => return Err("deployment config wire store needs a command".to_owned()),
                },
                other => {
                    return Err(format!(
                        "deployment config store {:?} has unknown kind {other:?}",
                        store.id
                    ))
                }
            }
            if let Some(root) = &store.evidence_root {
                require_non_empty("stores[].evidence_root", root)?;
            }
        }
        if let Some(publish) = &self.publish {
            require_non_empty("publish.checkout", &publish.checkout)?;
            require_non_empty("publish.identity_name", &publish.identity_name)?;
            require_non_empty("publish.identity_email", &publish.identity_email)?;
            if publish.writer.as_ref().is_some_and(|w| w.is_empty()) {
                return Err("deployment config publish.writer is empty".to_owned());
            }
            if publish.attempts == Some(0) {
                return Err("deployment config publish.attempts must be at least 1".to_owned());
            }
            if publish.lock_wait_seconds == Some(0) {
                return Err(
                    "deployment config publish.lock_wait_seconds must be at least 1".to_owned(),
                );
            }
            if publish.lock_wait_seconds.is_some_and(|s| s > 86_400) {
                return Err(
                    "deployment config publish.lock_wait_seconds must be at most 86400".to_owned(),
                );
            }
        }
        Ok(())
    }

    /// The documented flags this config stands for, in help order.
    ///
    /// Absent scalars and a `null` evidence root or index emit no flag:
    /// they mean "keep the default" (`--evidence-root` unset, ephemeral
    /// index). Empty lists emit no repeatable flag.
    pub fn flags(&self) -> Vec<String> {
        let mut flags: Vec<String> = Vec::new();
        if let Some(value) = &self.repo {
            flags.push("--repo".to_owned());
            flags.push(value.clone());
        }
        if let Some(value) = &self.git_ref {
            flags.push("--git-ref".to_owned());
            flags.push(value.clone());
        }
        if let Some(value) = &self.evidence_root {
            flags.push("--evidence-root".to_owned());
            flags.push(value.clone());
        }
        if let Some(value) = &self.binding_tree_field {
            flags.push("--binding-tree-field".to_owned());
            flags.push(value.clone());
        }
        for value in &self.base_fields {
            flags.push("--base-field".to_owned());
            flags.push(value.clone());
        }
        for value in &self.fixture_producers {
            flags.push("--fixture-producer".to_owned());
            flags.push(value.clone());
        }
        if let Some(value) = &self.evidence_head_field {
            flags.push("--evidence-head-field".to_owned());
            flags.push(value.clone());
        }
        if let Some(value) = &self.index {
            flags.push("--index".to_owned());
            flags.push(value.clone());
        }
        flags
    }
}
