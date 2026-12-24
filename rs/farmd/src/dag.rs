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

/// Normalized parent list for one node: union of `after` and
/// `input_refs[].from_node`, deduplicated in deterministic order.
pub fn effective_parents(node: &GraphNode) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in &node.after {
        set.insert(p.clone());
    }
    for r in &node.input_refs {
        set.insert(r.from_node.clone());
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
    }

    let mut in_degree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for &name in by_name.keys() {
        in_degree.insert(name, 0);
        children.insert(name, Vec::new());
    }

    for n in &manifest.nodes {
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

/// Render an HTCondor DAGMan `.dag` file from a validated [`GraphManifest`]
/// and the map of node name -> absolute `job.sub` path.
pub fn render_dagman(
    manifest: &GraphManifest,
    submit_files: &BTreeMap<String, PathBuf>,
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
                    retries: 1,
                    spec: sample_spec("pipe-01-train", &["out/model.bin"]),
                },
                GraphNode {
                    node: "prod_a".into(),
                    after: vec![],
                    input_refs: vec![],
                    retries: 0,
                    spec: sample_spec("pipe-01-prod-a", &["out/a.bin"]),
                },
                GraphNode {
                    node: "prod_b".into(),
                    after: vec![],
                    input_refs: vec![],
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
            },
            GraphNodeLink {
                node: "prod_b".into(),
                job_id: "job-000002".into(),
                parents: vec![],
                input_refs: vec![],
            },
            GraphNodeLink {
                node: "train".into(),
                job_id: "job-000003".into(),
                parents: vec!["prod_a".into(), "prod_b".into()],
                input_refs: vec![],
            },
            GraphNodeLink {
                node: "eval".into(),
                job_id: "job-000004".into(),
                parents: vec!["train".into()],
                input_refs: vec![],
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
}
