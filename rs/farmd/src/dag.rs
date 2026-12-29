//! Inter-job data-flow dependency graphs lowered to HTCondor DAGMan
//! (`#424 farmd-inter-job-dependencies`, `#425 farmd-htcondor-primary`).
//!
//! A submitted [`GraphManifest`] names nodes and `after` / `input_refs`
//! edges. Cycles, unknown parents, and duplicate node names refuse before
//! any record or schedd job is created. On HTCondor, the validated graph
//! lowers directly to a `.dag` file (`JOB ... DIR ...`, `PARENT ... CHILD`,
//! `RETRY`) submitted via `condor_submit_dag`.

use crate::{safe_id, SubmitBody};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

/// Schema identifier for a submitted dependency-graph manifest.
pub const GRAPH_SCHEMA: &str = "farmd/graph/v1";

/// Reference to a declared output produced by an upstream graph node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputRef {
    /// Upstream node name in the same graph.
    pub from_node: String,
    /// Declared output path (or content hash) from the upstream node.
    pub output: String,
}

fn default_cas_publish() -> bool {
    true
}

fn default_artifact_ttl_secs() -> u64 {
    86_400
}

fn default_required_true() -> bool {
    true
}

/// Minimum retention TTL (seconds) for CAS-published DAG outputs.
pub const MIN_ARTIFACT_TTL_SECS: u64 = 60;
/// Maximum retention TTL (seconds) for CAS-published DAG outputs.
pub const MAX_ARTIFACT_TTL_SECS: u64 = 7 * 86_400;

/// Content-addressed artifact output declaration on a producer graph node.
///
/// Outputs with `cas_publish = true` are hashed on completion and published
/// under the opaque zero-leak CAS key `blobs/sha256/<first2>/<64hex>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactOutput {
    /// Output filename/relative path produced by this node (e.g. `bins-web.tar.zst`).
    pub name: String,
    /// Whether the worker publishes this output into content-addressed storage.
    #[serde(default = "default_cas_publish")]
    pub cas_publish: bool,
    /// Ephemeral CAS retention TTL in seconds (default 24h; allowed 60s..=7d).
    #[serde(default = "default_artifact_ttl_secs")]
    pub ttl_secs: u64,
    /// Optional MIME / media type hint (e.g. `application/zstd`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}

/// Content-addressed artifact input edge on a consumer graph node.
///
/// Either references an upstream node's declared output (`from_node` + `output`,
/// which also implies a DAG dependency edge) or a pre-pinned content digest
/// (`sha256`, 64 lowercase hex), or both (upstream edge + pinned digest check).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactInput {
    /// Upstream node name in the same graph (implies dependency edge when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_node: Option<String>,
    /// Declared output name produced by `from_node`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Optional pre-pinned 64-lowercase-hex SHA-256 content handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Read-only mount/stage path visible to the consumer (e.g. `/inputs/bins-web.tar.zst`).
    pub mount_as: String,
    /// Whether this artifact must be present before the consumer starts.
    #[serde(default = "default_required_true")]
    pub required: bool,
    /// Optional Tier 2 presigned HTTPS/R2 GET fallback URL (for cross-zone consumers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presigned_url: Option<String>,
}

/// Verified content-addressed artifact handle with zero-leak CAS blob key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactBlobHandle {
    /// 64 lowercase hex SHA-256 digest of the artifact bytes.
    pub sha256: String,
    /// Exact byte length of the artifact.
    pub bytes: u64,
}

impl ArtifactBlobHandle {
    /// Build a validated handle, refusing malformed SHA-256 digests.
    pub fn new(sha256: impl Into<String>, bytes: u64) -> Result<Self, String> {
        let sha256 = sha256.into();
        opaque_blob_key(&sha256)?;
        Ok(Self { sha256, bytes })
    }

    /// Return the strictly opaque zero-leak CAS key `blobs/sha256/<ab>/<64hex>`.
    pub fn blob_key(&self) -> Result<String, String> {
        opaque_blob_key(&self.sha256)
    }
}

/// Planned content-addressed artifact transfer edge produced by [`plan_artifact_edges`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedArtifactEdge {
    /// Consumer node name receiving this artifact.
    pub consumer_node: String,
    /// Upstream producer node name (`None` for pre-pinned external CAS blobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer_node: Option<String>,
    /// Declared output name on the producer (`None` for external pre-pinned blobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    /// Pre-pinned SHA-256 digest if known at plan time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Opaque zero-leak CAS key (`blobs/sha256/<ab>/<64hex>`) when `sha256` is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_key: Option<String>,
    /// Read-only destination path inside the consumer job.
    pub mount_as: String,
    /// Whether this input is required before the consumer starts.
    pub required: bool,
    /// Retention TTL in seconds inherited from the producer output (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
}

/// Validate a 64-lowercase-hex SHA-256 digest and format its zero-leak CAS key
/// (`blobs/sha256/<first2>/<64hex>`). Contains zero repo, branch, commit, or
/// experiment identifiers so worker hosts and caches remain anonymous.
pub fn opaque_blob_key(sha256: &str) -> Result<String, String> {
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!(
            "bad-artifact-sha256: expected 64 lowercase hex chars, got {sha256:?}"
        ));
    }
    Ok(format!("blobs/sha256/{}/{}", &sha256[..2], sha256))
}

fn validate_safe_artifact_relpath(path: &str, field: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > 256 {
        return Err(format!(
            "bad-artifact-path: {field} must be 1..=256 bytes, got len {}",
            path.len()
        ));
    }
    if path.starts_with('/') || path.contains('\\') || path.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!(
            "bad-artifact-path: {field} {path:?} must be a clean relative path"
        ));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "bad-artifact-path: {field} {path:?} contains invalid path segment {seg:?}"
            ));
        }
    }
    Ok(())
}

fn validate_safe_mount_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > 256 {
        return Err(format!(
            "bad-artifact-path: mount_as must be 1..=256 bytes, got len {}",
            path.len()
        ));
    }
    if path.contains('\\') || path.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!(
            "bad-artifact-path: mount_as {path:?} contains control chars or backslashes"
        ));
    }
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    if trimmed.is_empty() {
        return Err("bad-artifact-path: mount_as cannot be root '/'".into());
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!(
                "bad-artifact-path: mount_as {path:?} contains invalid path segment {seg:?}"
            ));
        }
    }
    Ok(())
}

/// One node in a submitted dependency graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphNode {
    /// Safe node identifier (unique within the graph).
    pub node: String,
    /// Upstream node names that must succeed before this node runs.
    #[serde(default)]
    pub after: Vec<String>,
    /// Optional references to upstream nodes' declared outputs (each also
    /// implies a dependency edge on `from_node`).
    #[serde(default)]
    pub input_refs: Vec<InputRef>,
    /// Optional content-addressed artifact outputs published by this node.
    #[serde(default)]
    pub artifact_outputs: Vec<ArtifactOutput>,
    /// Optional content-addressed artifact inputs consumed by this node (any
    /// entry with `from_node` also implies a dependency edge on `from_node`).
    #[serde(default)]
    pub artifact_inputs: Vec<ArtifactInput>,
    /// Optional DAGMan retry count on non-zero exit (0 = no DAGMan retries).
    #[serde(default)]
    pub retries: u32,
    /// Job specification for this node.
    pub spec: SubmitBody,
}

/// A multi-stage dependency graph submitted in one request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphManifest {
    /// Must equal [`GRAPH_SCHEMA`] (`farmd/graph/v1`).
    pub schema: String,
    /// Idempotency key for the whole graph.
    pub idempotency_key: String,
    /// Nodes in the graph (1..=512).
    pub nodes: Vec<GraphNode>,
}

/// Durable link between a graph node name and its allocated `farmd` job ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphNodeLink {
    /// Node name inside the graph.
    pub node: String,
    /// Allocated `farmd` job ID (`job-NNNNNN`).
    pub job_id: String,
    /// Normalized deduplicated parent node names.
    pub parents: Vec<String>,
    /// Optional output references from upstream nodes.
    #[serde(default)]
    pub input_refs: Vec<InputRef>,
    /// Optional content-addressed artifact inputs consumed by this node.
    #[serde(default)]
    pub artifact_inputs: Vec<ArtifactInput>,
}

/// Effective dependency-resolved status of one node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedNodeState {
    /// Node name.
    pub node: String,
    /// Effective state (`queued | waiting | blocked | running | succeeded | failed | ...`).
    pub state: String,
    /// Plain explanation (e.g. `"blocked (parent shard_a failed)"`).
    pub reason: String,
}

/// Normalized parent list for one node: union of `after`,
/// `input_refs[].from_node`, and `artifact_inputs[].from_node`, deduplicated
/// in deterministic order.
pub fn effective_parents(node: &GraphNode) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in &node.after {
        set.insert(p.clone());
    }
    for r in &node.input_refs {
        set.insert(r.from_node.clone());
    }
    for a in &node.artifact_inputs {
        if let Some(p) = &a.from_node {
            set.insert(p.clone());
        }
    }
    set.into_iter().collect()
}

/// Validate a [`GraphManifest`] and return node names in deterministic
/// topological order. Refuses cycles, unknown parents, self-edges,
/// duplicate node names, and malformed schemas before anything is stored.
pub fn validate_graph(manifest: &GraphManifest) -> Result<Vec<String>, String> {
    if manifest.schema != GRAPH_SCHEMA {
        return Err(format!(
            "bad-graph-schema: expected {GRAPH_SCHEMA}, got {:?}",
            manifest.schema
        ));
    }
    if !safe_id(&manifest.idempotency_key) {
        return Err(format!(
            "bad-graph-key: idempotency_key {:?} must be a safe id",
            manifest.idempotency_key
        ));
    }
    if manifest.nodes.is_empty() || manifest.nodes.len() > 512 {
        return Err(format!(
            "bad-graph-size: expected 1..=512 nodes, got {}",
            manifest.nodes.len()
        ));
    }
    let mut by_name: BTreeMap<&str, &GraphNode> = BTreeMap::new();
    for n in &manifest.nodes {
        if !safe_id(&n.node) {
            return Err(format!(
                "bad-graph-node: node name {:?} must be a safe id",
                n.node
            ));
        }
        if by_name.insert(n.node.as_str(), n).is_some() {
            return Err(format!("duplicate-graph-node: {:?}", n.node));
        }
        // Validate content-addressed artifact_outputs declared on this node.
        let mut seen_outputs: BTreeSet<&str> = BTreeSet::new();
        for out in &n.artifact_outputs {
            validate_safe_artifact_relpath(&out.name, "artifact_outputs[].name")?;
            if !(MIN_ARTIFACT_TTL_SECS..=MAX_ARTIFACT_TTL_SECS).contains(&out.ttl_secs) {
                return Err(format!(
                    "bad-artifact-ttl: node {:?} output {:?} ttl_secs={} outside {}..={}",
                    n.node, out.name, out.ttl_secs, MIN_ARTIFACT_TTL_SECS, MAX_ARTIFACT_TTL_SECS
                ));
            }
            if !seen_outputs.insert(out.name.as_str()) {
                return Err(format!(
                    "duplicate-artifact-output: node {:?} declares {:?} twice",
                    n.node, out.name
                ));
            }
        }
    }

    let mut in_degree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for &name in by_name.keys() {
        in_degree.insert(name, 0);
        children.insert(name, Vec::new());
    }

    for n in &manifest.nodes {
        // Validate content-addressed artifact_inputs on this node (mount uniqueness,
        // digest syntax, and upstream producer output binding).
        let mut seen_mounts: BTreeSet<&str> = BTreeSet::new();
        for art in &n.artifact_inputs {
            validate_safe_mount_path(&art.mount_as)?;
            if !seen_mounts.insert(art.mount_as.as_str()) {
                return Err(format!(
                    "duplicate-artifact-mount: node {:?} mounts {:?} twice",
                    n.node, art.mount_as
                ));
            }
            if let Some(sha) = &art.sha256 {
                opaque_blob_key(sha)?;
            }
            if let Some(url) = &art.presigned_url {
                crate::cas_resolver::validate_presigned_url(url)?;
            }
            match (&art.from_node, &art.output) {
                (Some(from_node), Some(output)) => {
                    validate_safe_artifact_relpath(output, "artifact_inputs[].output")?;
                    if from_node == &n.node {
                        return Err(format!(
                            "graph-cycle: node {:?} cannot consume its own artifact {:?}",
                            n.node, output
                        ));
                    }
                    let Some(&parent_node) = by_name.get(from_node.as_str()) else {
                        return Err(format!(
                            "unknown-graph-parent: node {:?} artifact_input references missing parent {:?}",
                            n.node, from_node
                        ));
                    };
                    let in_art_outs = parent_node
                        .artifact_outputs
                        .iter()
                        .any(|o| o.name == *output);
                    let in_spec_outs = parent_node.spec.outputs.contains(output);
                    if !in_art_outs && !in_spec_outs {
                        return Err(format!(
                            "unknown-parent-artifact: node {:?} requests {:?} from parent {:?}, which does not declare it",
                            n.node, output, from_node
                        ));
                    }
                }
                (None, None) => {
                    if art.sha256.is_none() {
                        return Err(format!(
                            "bad-artifact-input: node {:?} mount {:?} must set (from_node, output) and/or sha256",
                            n.node, art.mount_as
                        ));
                    }
                }
                _ => {
                    return Err(format!(
                        "bad-artifact-input: node {:?} mount {:?} must set both from_node and output together",
                        n.node, art.mount_as
                    ));
                }
            }
        }

        let parents = effective_parents(n);
        for p in &parents {
            if p == &n.node {
                return Err(format!(
                    "graph-cycle: node {:?} cannot depend on itself",
                    n.node
                ));
            }
            let Some(&parent_node) = by_name.get(p.as_str()) else {
                return Err(format!(
                    "unknown-graph-parent: node {:?} references missing parent {:?}",
                    n.node, p
                ));
            };
            // Verify referenced outputs are declared on the parent when present.
            for r in n.input_refs.iter().filter(|r| &r.from_node == p) {
                if r.output.is_empty() {
                    return Err(format!(
                        "bad-input-ref: node {:?} has empty output ref from {:?}",
                        n.node, p
                    ));
                }
                if !parent_node.spec.outputs.is_empty()
                    && !parent_node.spec.outputs.contains(&r.output)
                {
                    return Err(format!(
                        "unknown-parent-output: node {:?} references {:?} not in parent {:?} outputs {:?}",
                        n.node, r.output, p, parent_node.spec.outputs
                    ));
                }
            }
            children.get_mut(p.as_str()).unwrap().push(n.node.as_str());
            *in_degree.get_mut(n.node.as_str()).unwrap() += 1;
        }
    }

    // Kahn's topological sort with deterministic BTree ordering.
    let mut ready: VecDeque<&str> = in_degree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(&name, _)| name)
        .collect();
    let mut order = Vec::with_capacity(manifest.nodes.len());
    while let Some(cur) = ready.pop_front() {
        order.push(cur.to_string());
        let mut next_ready = Vec::new();
        for &ch in &children[cur] {
            let deg = in_degree.get_mut(ch).unwrap();
            *deg -= 1;
            if *deg == 0 {
                next_ready.push(ch);
            }
        }
        next_ready.sort_unstable();
        for ch in next_ready {
            ready.push_back(ch);
        }
    }
    if order.len() != manifest.nodes.len() {
        let cycle_nodes: Vec<&str> = in_degree
            .into_iter()
            .filter(|(_, deg)| *deg > 0)
            .map(|(n, _)| n)
            .collect();
        return Err(format!(
            "graph-cycle: dependency cycle involving {}",
            cycle_nodes.join(", ")
        ));
    }
    Ok(order)
}

/// Validate a [`GraphManifest`] and return deterministic content-addressed
/// artifact transfer edges ordered by topological consumer node then `mount_as`.
pub fn plan_artifact_edges(manifest: &GraphManifest) -> Result<Vec<PlannedArtifactEdge>, String> {
    let order = validate_graph(manifest)?;
    let by_name: BTreeMap<&str, &GraphNode> = manifest
        .nodes
        .iter()
        .map(|n| (n.node.as_str(), n))
        .collect();
    let mut edges = Vec::new();
    for consumer_name in &order {
        let consumer = by_name[consumer_name.as_str()];
        let mut node_edges = Vec::with_capacity(consumer.artifact_inputs.len());
        for art in &consumer.artifact_inputs {
            let blob_key = match &art.sha256 {
                Some(sha) => Some(opaque_blob_key(sha)?),
                None => None,
            };
            let ttl_secs = match (&art.from_node, &art.output) {
                (Some(p), Some(out_name)) => by_name
                    .get(p.as_str())
                    .and_then(|pn| pn.artifact_outputs.iter().find(|o| o.name == *out_name))
                    .map(|o| o.ttl_secs),
                _ => None,
            };
            node_edges.push(PlannedArtifactEdge {
                consumer_node: consumer.node.clone(),
                producer_node: art.from_node.clone(),
                output_name: art.output.clone(),
                sha256: art.sha256.clone(),
                blob_key,
                mount_as: art.mount_as.clone(),
                required: art.required,
                ttl_secs,
            });
        }
        node_edges.sort_by(|a, b| a.mount_as.cmp(&b.mount_as));
        edges.extend(node_edges);
    }
    Ok(edges)
}

/// Render an HTCondor DAGMan `.dag` file from a validated [`GraphManifest`]
/// and the map of node name -> absolute `job.sub` path.
pub fn render_dagman(
    manifest: &GraphManifest,
    submit_files: &BTreeMap<String, PathBuf>,
) -> Result<String, String> {
    render_dagman_with_pre(manifest, submit_files, &BTreeMap::new())
}

/// Render an HTCondor DAGMan `.dag` file with optional `SCRIPT PRE` commands
/// keyed by node name (used for fail-closed CAS artifact handoff between parent
/// and child nodes).
pub fn render_dagman_with_pre(
    manifest: &GraphManifest,
    submit_files: &BTreeMap<String, PathBuf>,
    pre_scripts: &BTreeMap<String, String>,
) -> Result<String, String> {
    let order = validate_graph(manifest)?;
    let by_name: BTreeMap<&str, &GraphNode> = manifest
        .nodes
        .iter()
        .map(|n| (n.node.as_str(), n))
        .collect();
    let mut out = format!(
        "# Generated by farmd ({GRAPH_SCHEMA}) key={}\n",
        manifest.idempotency_key
    );
    for name in &order {
        let Some(sub) = submit_files.get(name) else {
            return Err(format!("missing-submit-file: no job.sub for node {name:?}"));
        };
        let dir = sub
            .parent()
            .ok_or_else(|| format!("bad-submit-path: {}", sub.display()))?;
        out.push_str(&format!(
            "JOB {name} {} DIR {}\n",
            sub.display(),
            dir.display()
        ));
        if let Some(script) = pre_scripts.get(name) {
            out.push_str(&format!("SCRIPT PRE {name} {script}\n"));
        }
    }
    for name in &order {
        let node = by_name[name.as_str()];
        if node.retries > 0 {
            out.push_str(&format!("RETRY {name} {}\n", node.retries));
        }
    }
    for name in &order {
        let node = by_name[name.as_str()];
        let parents = effective_parents(node);
        if !parents.is_empty() {
            out.push_str(&format!("PARENT {} CHILD {name}\n", parents.join(" ")));
        }
    }
    Ok(out)
}

fn is_failed_terminal(state: &str) -> bool {
    matches!(
        state,
        "failed" | "could_not_run" | "cancelled" | "aborted" | "blocked"
    )
}

/// Compute effective node states (`waiting` / `blocked` vs own job state)
/// from a graph's node links and the latest reconciled job states keyed by
/// `job_id`. Evaluates in topological passes so transitive parent failures
/// propagate cleanly down multi-stage graphs (e.g. producer -> consumer -> eval).
pub fn resolve_dag_node_states(
    links: &[GraphNodeLink],
    job_states: &BTreeMap<String, String>,
) -> BTreeMap<String, ResolvedNodeState> {
    let mut resolved: BTreeMap<String, ResolvedNodeState> = BTreeMap::new();
    for link in links {
        let raw = job_states
            .get(&link.job_id)
            .cloned()
            .unwrap_or_else(|| "waiting".into());
        resolved.insert(
            link.node.clone(),
            ResolvedNodeState {
                node: link.node.clone(),
                state: raw.clone(),
                reason: raw,
            },
        );
    }
    // Fixed-point propagation (converges in at most `links.len()` passes).
    for _ in 0..links.len().max(1) {
        let mut changed = false;
        for link in links {
            let own_raw = job_states
                .get(&link.job_id)
                .map(String::as_str)
                .unwrap_or("waiting");
            // Once a node itself has started running or reached a real outcome,
            // its own job state wins.
            if matches!(
                own_raw,
                "running" | "succeeded" | "failed" | "could_not_run" | "cancelled" | "aborted"
            ) {
                continue;
            }
            if link.parents.is_empty() {
                continue;
            }
            let failed_parent = link.parents.iter().find_map(|p| {
                resolved
                    .get(p)
                    .filter(|st| is_failed_terminal(&st.state))
                    .map(|st| (p.as_str(), st.state.as_str()))
            });
            let (next_state, next_reason) = if let Some((p, st)) = failed_parent {
                ("blocked".to_string(), format!("blocked (parent {p} {st})"))
            } else {
                let pending: Vec<&str> = link
                    .parents
                    .iter()
                    .filter(|p| {
                        resolved
                            .get(p.as_str())
                            .is_none_or(|st| st.state != "succeeded")
                    })
                    .map(String::as_str)
                    .collect();
                if !pending.is_empty() {
                    (
                        "waiting".to_string(),
                        format!("waiting on parent(s): {}", pending.join(", ")),
                    )
                } else {
                    ("queued".to_string(), "queued".to_string())
                }
            };
            let entry = resolved.get_mut(&link.node).unwrap();
            if entry.state != next_state || entry.reason != next_reason {
                entry.state = next_state;
                entry.reason = next_reason;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Input, Resources};

    fn sample_spec(key: &str, outputs: &[&str]) -> SubmitBody {
        SubmitBody {
            idempotency_key: key.into(),
            label: key.into(),
            class: "ci".into(),
            placement: "foreground".into(),
            profile: "p".into(),
            input: Input {
                kind: "none".into(),
                blob_sha256: None,
                commit: None,
                tree: None,
            },
            resources: Resources {
                cpus: 1,
                cpu_millicores: Some(1000),
                memory_bytes: 256 * 1024 * 1024,
                disk_bytes: 256 * 1024 * 1024,
                exclusive: false,
            },
            network: "none".into(),
            classification: "internal-only".into(),
            approval_ref: None,
            requirements: vec![],
            timeout_secs: 600,
            max_attempts: 1,
            outputs: outputs.iter().map(|s| s.to_string()).collect(),
            validate: None,
            category: None,
            oci_image: None,
        }
    }

    fn three_stage_manifest() -> GraphManifest {
        GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: "pipe-01".into(),
            nodes: vec![
                GraphNode {
                    node: "eval".into(),
                    after: vec!["train".into()],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: sample_spec("pipe-01-eval", &[]),
                },
                GraphNode {
                    node: "train".into(),
                    after: vec!["prod_a".into()],
                    input_refs: vec![InputRef {
                        from_node: "prod_b".into(),
                        output: "out/b.bin".into(),
                    }],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 1,
                    spec: sample_spec("pipe-01-train", &["out/model.bin"]),
                },
                GraphNode {
                    node: "prod_a".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: sample_spec("pipe-01-prod-a", &["out/a.bin"]),
                },
                GraphNode {
                    node: "prod_b".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: sample_spec("pipe-01-prod-b", &["out/b.bin"]),
                },
            ],
        }
    }

    #[test]
    fn validates_topological_order_and_renders_dagman_for_three_stage_graph() {
        let m = three_stage_manifest();
        let order = validate_graph(&m).unwrap();
        assert_eq!(order, vec!["prod_a", "prod_b", "train", "eval"]);

        let subs = BTreeMap::from([
            (
                "prod_a".into(),
                PathBuf::from("/srv/spool/job-000001/job.sub"),
            ),
            (
                "prod_b".into(),
                PathBuf::from("/srv/spool/job-000002/job.sub"),
            ),
            (
                "train".into(),
                PathBuf::from("/srv/spool/job-000003/job.sub"),
            ),
            (
                "eval".into(),
                PathBuf::from("/srv/spool/job-000004/job.sub"),
            ),
        ]);
        let dag = render_dagman(&m, &subs).unwrap();
        assert!(
            dag.contains("JOB prod_a /srv/spool/job-000001/job.sub DIR /srv/spool/job-000001\n")
        );
        assert!(dag.contains("RETRY train 1\n"));
        assert!(dag.contains("PARENT prod_a prod_b CHILD train\n"));
        assert!(dag.contains("PARENT train CHILD eval\n"));
    }

    #[test]
    fn refuses_cycles_and_unknown_parents_at_submit() {
        let mut cyc = three_stage_manifest();
        cyc.nodes[2].after.push("eval".into());
        let err = validate_graph(&cyc).unwrap_err();
        assert!(err.starts_with("graph-cycle:"), "{err}");

        let mut bad_p = three_stage_manifest();
        bad_p.nodes[0].after.push("ghost".into());
        let err = validate_graph(&bad_p).unwrap_err();
        assert!(err.starts_with("unknown-graph-parent:"), "{err}");
    }

    #[test]
    fn failed_producer_blocks_consumer_and_evaluator_transitively() {
        let links = vec![
            GraphNodeLink {
                node: "prod_a".into(),
                job_id: "job-000001".into(),
                parents: vec![],
                input_refs: vec![],
                artifact_inputs: vec![],
            },
            GraphNodeLink {
                node: "prod_b".into(),
                job_id: "job-000002".into(),
                parents: vec![],
                input_refs: vec![],
                artifact_inputs: vec![],
            },
            GraphNodeLink {
                node: "train".into(),
                job_id: "job-000003".into(),
                parents: vec!["prod_a".into(), "prod_b".into()],
                input_refs: vec![],
                artifact_inputs: vec![],
            },
            GraphNodeLink {
                node: "eval".into(),
                job_id: "job-000004".into(),
                parents: vec!["train".into()],
                input_refs: vec![],
                artifact_inputs: vec![],
            },
        ];

        // While producers run, train and eval stay waiting.
        let states = BTreeMap::from([
            ("job-000001".into(), "running".into()),
            ("job-000002".into(), "queued".into()),
            ("job-000003".into(), "waiting".into()),
            ("job-000004".into(), "waiting".into()),
        ]);
        let r = resolve_dag_node_states(&links, &states);
        assert_eq!(r["train"].state, "waiting");
        assert_eq!(r["eval"].state, "waiting");

        // When prod_a fails, train AND eval become blocked.
        let failed = BTreeMap::from([
            ("job-000001".into(), "failed".into()),
            ("job-000002".into(), "succeeded".into()),
            ("job-000003".into(), "waiting".into()),
            ("job-000004".into(), "waiting".into()),
        ]);
        let r = resolve_dag_node_states(&links, &failed);
        assert_eq!(r["train"].state, "blocked");
        assert!(
            r["train"].reason.contains("prod_a failed"),
            "{}",
            r["train"].reason
        );
        assert_eq!(r["eval"].state, "blocked");
        assert!(
            r["eval"].reason.contains("train blocked"),
            "{}",
            r["eval"].reason
        );

        // When both producers succeed, train becomes queued while eval waits on train.
        let ready = BTreeMap::from([
            ("job-000001".into(), "succeeded".into()),
            ("job-000002".into(), "succeeded".into()),
            ("job-000003".into(), "waiting".into()),
            ("job-000004".into(), "waiting".into()),
        ]);
        let r = resolve_dag_node_states(&links, &ready);
        assert_eq!(r["train"].state, "queued");
        assert_eq!(r["eval"].state, "waiting");
    }

    #[test]
    fn validates_split_ci_artifact_edges_and_opaque_blob_keys() {
        let pinned_sha = "ab".repeat(32);
        let manifest = GraphManifest {
            schema: GRAPH_SCHEMA.into(),
            idempotency_key: "ci-split-01".into(),
            nodes: vec![
                GraphNode {
                    node: "n0".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![
                        ArtifactOutput {
                            name: "bins-web.tar.zst".into(),
                            cas_publish: true,
                            ttl_secs: 86_400,
                            media_type: Some("application/zstd".into()),
                        },
                        ArtifactOutput {
                            name: "nextest.tar.zst".into(),
                            cas_publish: true,
                            ttl_secs: 86_400,
                            media_type: Some("application/zstd".into()),
                        },
                    ],
                    artifact_inputs: vec![],
                    retries: 0,
                    spec: sample_spec("ci-split-01-n0", &["build_result.json"]),
                },
                GraphNode {
                    node: "n1".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![ArtifactInput {
                        from_node: Some("n0".into()),
                        output: Some("nextest.tar.zst".into()),
                        sha256: None,
                        mount_as: "/inputs/nextest.tar.zst".into(),
                        required: true,
                        presigned_url: None,
                    }],
                    retries: 0,
                    spec: sample_spec("ci-split-01-n1", &["shard_result.json"]),
                },
                GraphNode {
                    node: "n2".into(),
                    after: vec![],
                    input_refs: vec![],
                    artifact_outputs: vec![],
                    artifact_inputs: vec![
                        ArtifactInput {
                            from_node: Some("n0".into()),
                            output: Some("bins-web.tar.zst".into()),
                            sha256: None,
                            mount_as: "/inputs/bins-web.tar.zst".into(),
                            required: true,
                            presigned_url: None,
                        },
                        ArtifactInput {
                            from_node: None,
                            output: None,
                            sha256: Some(pinned_sha.clone()),
                            mount_as: "/inputs/weights.safetensors".into(),
                            required: true,
                            presigned_url: None,
                        },
                    ],
                    retries: 0,
                    spec: sample_spec("ci-split-01-n2", &["shard_result.json"]),
                },
            ],
        };

        let order = validate_graph(&manifest).unwrap();
        assert_eq!(order, vec!["n0", "n1", "n2"]);
        // artifact_inputs automatically imply DAG parent edges even when `after` is empty.
        assert_eq!(effective_parents(&manifest.nodes[1]), vec!["n0"]);
        assert_eq!(effective_parents(&manifest.nodes[2]), vec!["n0"]);

        let edges = plan_artifact_edges(&manifest).unwrap();
        assert_eq!(edges.len(), 3);
        assert_eq!(edges[0].consumer_node, "n1");
        assert_eq!(edges[0].output_name.as_deref(), Some("nextest.tar.zst"));
        assert_eq!(edges[0].ttl_secs, Some(86_400));

        // n2 never receives nextest.tar.zst; its pinned external blob has an opaque CAS key.
        let n2_edges: Vec<&PlannedArtifactEdge> =
            edges.iter().filter(|e| e.consumer_node == "n2").collect();
        assert_eq!(n2_edges.len(), 2);
        assert_eq!(n2_edges[0].output_name.as_deref(), Some("bins-web.tar.zst"));
        assert_eq!(
            n2_edges[1].blob_key.as_deref(),
            Some(format!("blobs/sha256/ab/{pinned_sha}").as_str())
        );

        let handle = ArtifactBlobHandle::new(pinned_sha.clone(), 12345).unwrap();
        let key = handle.blob_key().unwrap();
        assert_eq!(key, format!("blobs/sha256/ab/{pinned_sha}"));
    }

    #[test]
    fn refuses_invalid_artifact_edges_digests_paths_and_cycles() {
        let mut m = three_stage_manifest();
        m.nodes[2].artifact_outputs.push(ArtifactOutput {
            name: "bins-web.tar.zst".into(),
            cas_publish: true,
            ttl_secs: 86_400,
            media_type: None,
        });

        // 1. Unknown parent artifact refused.
        let mut bad_out = m.clone();
        bad_out.nodes[0].artifact_inputs.push(ArtifactInput {
            from_node: Some("prod_a".into()),
            output: Some("nonexistent.tar.zst".into()),
            sha256: None,
            mount_as: "/inputs/a".into(),
            required: true,
            presigned_url: None,
        });
        assert!(validate_graph(&bad_out)
            .unwrap_err()
            .starts_with("unknown-parent-artifact:"));

        // 2. Malformed SHA-256 refused (uppercase or short).
        let mut bad_sha = m.clone();
        bad_sha.nodes[0].artifact_inputs.push(ArtifactInput {
            from_node: None,
            output: None,
            sha256: Some("ABCDEF".into()),
            mount_as: "/inputs/blob".into(),
            required: true,
            presigned_url: None,
        });
        assert!(validate_graph(&bad_sha)
            .unwrap_err()
            .starts_with("bad-artifact-sha256:"));

        // 3. Path traversal in mount_as refused.
        let mut bad_mount = m.clone();
        bad_mount.nodes[0].artifact_inputs.push(ArtifactInput {
            from_node: Some("prod_a".into()),
            output: Some("bins-web.tar.zst".into()),
            sha256: None,
            mount_as: "/inputs/../etc/passwd".into(),
            required: true,
            presigned_url: None,
        });
        assert!(validate_graph(&bad_mount)
            .unwrap_err()
            .starts_with("bad-artifact-path:"));

        // 4. Duplicate mount_as on same consumer refused.
        let mut dup_mount = m.clone();
        let edge = ArtifactInput {
            from_node: Some("prod_a".into()),
            output: Some("bins-web.tar.zst".into()),
            sha256: None,
            mount_as: "/inputs/same".into(),
            required: true,
            presigned_url: None,
        };
        dup_mount.nodes[0].artifact_inputs.push(edge.clone());
        dup_mount.nodes[0].artifact_inputs.push(edge);
        assert!(validate_graph(&dup_mount)
            .unwrap_err()
            .starts_with("duplicate-artifact-mount:"));

        // 5. Invalid TTL refused.
        let mut bad_ttl = m.clone();
        bad_ttl.nodes[2].artifact_outputs[0].ttl_secs = 10;
        assert!(validate_graph(&bad_ttl)
            .unwrap_err()
            .starts_with("bad-artifact-ttl:"));

        // 6. Cycle introduced solely via artifact_inputs refused.
        let mut cyc = m.clone();
        cyc.nodes[0].artifact_outputs.push(ArtifactOutput {
            name: "eval.json".into(),
            cas_publish: true,
            ttl_secs: 3600,
            media_type: None,
        });
        cyc.nodes[2].artifact_inputs.push(ArtifactInput {
            from_node: Some("eval".into()),
            output: Some("eval.json".into()),
            sha256: None,
            mount_as: "/inputs/eval.json".into(),
            required: true,
            presigned_url: None,
        });
        assert!(validate_graph(&cyc)
            .unwrap_err()
            .starts_with("graph-cycle:"));
    }
}
