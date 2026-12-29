//! The geometry a declaration must have, judged once in preflight (design section 3, "Roots" and
//! "Geometry"): the incarnation root, the allocation paths, and the declared outputs under the
//! `outputs` prefix. Nothing about it is discovered later.

use super::census::Category;
use super::channel::{Actor, DeclaredOutput, OutputKind};
use std::collections::BTreeSet;

/// What preflight derives from a valid declaration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Derived {
    /// The `slot` allocation's path relative to the incarnation root.
    pub(crate) slot_prefix: String,
    /// The `outputs` allocation's path relative to the incarnation root.
    pub(crate) outputs_prefix: String,
}

/// The channel's lexical rule for a path: no empty segment (a leading `/` is the absolute marker,
/// not one), no `.` or `..`, no backslash, no control character.
pub(crate) fn lexical(path: &str, absolute: bool) -> Result<Vec<&str>, String> {
    if path.is_empty() {
        return Err("empty path".to_owned());
    }
    if path.contains('\\') {
        return Err(format!("{path:?}: a backslash"));
    }
    if path.chars().any(char::is_control) {
        return Err(format!("{path:?}: a control character"));
    }
    let body = if absolute {
        path.strip_prefix('/')
            .ok_or_else(|| format!("{path:?}: not absolute"))?
    } else if path.starts_with('/') {
        return Err(format!(
            "{path:?}: absolute where a relative path is required"
        ));
    } else {
        path
    };
    let segments: Vec<&str> = body.split('/').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(format!("{path:?}: an empty, `.` or `..` segment"));
    }
    Ok(segments)
}

fn contains(outer: &[&str], inner: &[&str]) -> bool {
    inner.len() >= outer.len() && inner[..outer.len()] == *outer
}

/// Judge a declaration's geometry and static shape.
pub(crate) fn check(
    incarnation_root: &str,
    allocations: &[(Category, String)],
    outputs: &[DeclaredOutput],
    handoff: &str,
    actor: &Actor,
) -> Result<Derived, String> {
    let root = lexical(incarnation_root, true).map_err(|e| format!("incarnation_root {e}"))?;
    let mut parsed: Vec<(Category, &str, Vec<&str>)> = Vec::new();
    for (category, path) in allocations {
        let segments = lexical(path, true).map_err(|e| format!("{category:?} allocation {e}"))?;
        parsed.push((*category, path, segments));
    }
    // Pairwise disjoint by whole components: no two equal, none containing another.
    for (i, (ci, pi, si)) in parsed.iter().enumerate() {
        for (cj, pj, sj) in parsed.iter().skip(i + 1) {
            if contains(si, sj) || contains(sj, si) {
                return Err(format!(
                    "allocation paths overlap: {ci:?} {pi:?} and {cj:?} {pj:?}"
                ));
            }
        }
    }
    let one = |wanted: Category| -> Result<(&str, &Vec<&str>), String> {
        let mut found = parsed.iter().filter(|(c, _, _)| *c == wanted);
        match (found.next(), found.next()) {
            (Some((_, path, segments)), None) => Ok((*path, segments)),
            (None, _) => Err(format!("no {wanted:?} allocation")),
            _ => Err(format!("more than one {wanted:?} allocation")),
        }
    };
    let (slot_path, slot) = one(Category::Slot)?;
    let (outputs_path, outputs_dir) = one(Category::Outputs)?;
    let strip = |name: &str, path: &str, segments: &[&str]| -> Result<String, String> {
        if segments.len() > root.len() && contains(&root, segments) {
            Ok(segments[root.len()..].join("/"))
        } else {
            Err(format!(
                "the {name} allocation {path:?} is not a strict descendant of {incarnation_root:?}"
            ))
        }
    };
    let slot_prefix = strip("slot", slot_path, slot)?;
    let outputs_prefix = strip("outputs", outputs_path, outputs_dir)?;

    if actor.registry.is_empty() || actor.lane.is_empty() || actor.generation_digest.is_empty() {
        return Err("the actor is missing a field".to_owned());
    }
    let mut ids = BTreeSet::new();
    let mut paths = BTreeSet::new();
    let mut bundles = 0;
    let prefix_segments: Vec<&str> = outputs_prefix.split('/').collect();
    for output in outputs {
        if !ids.insert(&output.output_id) {
            return Err(format!("duplicate output id {:?}", output.output_id));
        }
        if !paths.insert(&output.path) {
            return Err(format!("duplicate output path {:?}", output.path));
        }
        match output.kind {
            OutputKind::LargeEvidence => {}
            OutputKind::RescueBundle => bundles += 1,
            OutputKind::CoordinationText | OutputKind::SmallText => {
                return Err(format!(
                    "output {:?}: a remote declaration permits only large-evidence and one rescue-bundle",
                    output.output_id
                ));
            }
        }
        let segments = lexical(&output.path, false)
            .map_err(|e| format!("output {:?} path {e}", output.output_id))?;
        if segments.len() <= prefix_segments.len() || !contains(&prefix_segments, &segments) {
            return Err(format!(
                "output {:?} path {:?} is not strictly under the outputs prefix {outputs_prefix:?}",
                output.output_id, output.path
            ));
        }
    }
    if bundles != 1 {
        return Err(format!(
            "exactly one rescue-bundle is required, found {bundles}"
        ));
    }
    match outputs.iter().find(|output| output.output_id == handoff) {
        Some(output) if output.kind == OutputKind::LargeEvidence => {}
        Some(_) => {
            return Err(format!(
                "handoff {handoff:?} is not a large-evidence output"
            ))
        }
        None => return Err(format!("handoff {handoff:?} is not a declared output")),
    }
    Ok(Derived {
        slot_prefix,
        outputs_prefix,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor() -> Actor {
        Actor {
            registry: "r".to_owned(),
            lane: "l".to_owned(),
            generation_digest: "d".to_owned(),
        }
    }

    fn out(id: &str, path: &str, kind: OutputKind) -> DeclaredOutput {
        DeclaredOutput {
            output_id: id.to_owned(),
            path: path.to_owned(),
            kind,
        }
    }

    fn outputs() -> Vec<DeclaredOutput> {
        vec![
            out("handoff", "outputs/handoff.md", OutputKind::LargeEvidence),
            out("rescue", "outputs/rescue.bundle", OutputKind::RescueBundle),
        ]
    }

    fn allocs() -> Vec<(Category, String)> {
        vec![
            (Category::Slot, "/inc/checkout".to_owned()),
            (Category::Outputs, "/inc/outputs".to_owned()),
            (Category::State, "/state".to_owned()),
            (Category::Cache, "/cache".to_owned()),
            (Category::Contract, "/contract".to_owned()),
        ]
    }

    fn judge(allocs: &[(Category, String)], outs: &[DeclaredOutput]) -> Result<Derived, String> {
        check("/inc", allocs, outs, "handoff", &actor())
    }

    #[test]
    fn declaration_geometry_is_judged_in_one_basis_from_incarnation_root() {
        let derived = judge(&allocs(), &outputs()).unwrap();
        assert_eq!(derived.slot_prefix, "checkout");
        assert_eq!(derived.outputs_prefix, "outputs");

        // Exactly one slot and exactly one outputs allocation.
        let mut two = allocs();
        two.push((Category::Slot, "/inc/second".to_owned()));
        assert!(judge(&two, &outputs())
            .unwrap_err()
            .contains("more than one Slot"));
        let none: Vec<_> = allocs()
            .into_iter()
            .filter(|(c, _)| *c != Category::Outputs)
            .collect();
        assert!(judge(&none, &outputs()).unwrap_err().contains("no Outputs"));

        // Not absolute, and not strictly under the root.
        let mut relative = allocs();
        relative[2].1 = "state".to_owned();
        assert!(judge(&relative, &outputs())
            .unwrap_err()
            .contains("not absolute"));
        let mut elsewhere = allocs();
        elsewhere[0].1 = "/elsewhere/checkout".to_owned();
        assert!(judge(&elsewhere, &outputs())
            .unwrap_err()
            .contains("strict descendant"));
        let mut equal_to_root = allocs();
        equal_to_root[0].1 = "/inc".to_owned();
        assert!(judge(&equal_to_root, &outputs()).is_err());

        // An output path equal to the prefix, or merely sharing its leading characters.
        let bad = |path: &str| {
            let mut outs = outputs();
            outs[0].path = path.to_owned();
            judge(&allocs(), &outs).unwrap_err()
        };
        assert!(bad("outputs").contains("strictly under"));
        assert!(bad("outputs-extra/x").contains("strictly under"));
        assert!(bad("checkout/x").contains("strictly under"));
        assert!(bad("/outputs/x").contains("absolute"));
        assert!(bad("outputs/a\u{1}b").contains("control"));
        assert!(bad("outputs//x").contains("empty"));
        assert!(bad("outputs/../x").contains("`..`"));
        assert!(bad("outputs\\x").contains("backslash"));

        // A cache or contract elsewhere, disjoint from everything, passes; so do other
        // allocations under the root beside the two.
        let mut beside = allocs();
        beside[3].1 = "/inc/cache".to_owned();
        assert!(judge(&beside, &outputs()).is_ok());
    }

    #[test]
    fn the_contract_allocation_is_disjoint_from_every_lane_root_so_no_lane_write_or_delete_reaches_the_credentials(
    ) {
        let overlap = |index: usize, path: &str| {
            let mut a = allocs();
            a[index].1 = path.to_owned();
            judge(&a, &outputs()).unwrap_err()
        };
        // The contract under outputs, and outputs under the contract.
        assert!(overlap(4, "/inc/outputs/contract").contains("overlap"));
        assert!(overlap(4, "/inc").contains("overlap"));
        // A state inside a cache, a cache inside the checkout, equal paths.
        assert!(overlap(2, "/cache/state").contains("overlap"));
        assert!(overlap(3, "/inc/checkout/cache").contains("overlap"));
        assert!(overlap(2, "/cache").contains("overlap"));
        // A state equal to the root contains slot and outputs.
        assert!(overlap(2, "/inc").contains("overlap"));
        // Whole components: `/cache2` is not inside `/cache`.
        let mut siblings = allocs();
        siblings[2].1 = "/cache2".to_owned();
        assert!(judge(&siblings, &outputs()).is_ok());
    }

    #[test]
    fn declared_outputs_are_validated_by_kind_id_path_and_handoff() {
        let case = |change: &dyn Fn(&mut Vec<DeclaredOutput>)| {
            let mut outs = outputs();
            change(&mut outs);
            judge(&allocs(), &outs).unwrap_err()
        };
        assert!(
            case(&|o| o.push(out("handoff", "outputs/x", OutputKind::LargeEvidence)))
                .contains("duplicate output id")
        );
        assert!(
            case(&|o| o.push(out("x", "outputs/handoff.md", OutputKind::LargeEvidence)))
                .contains("duplicate output path")
        );
        assert!(
            case(&|o| o.push(out("r2", "outputs/r2", OutputKind::RescueBundle)))
                .contains("exactly one rescue-bundle")
        );
        assert!(case(&|o| {
            o.pop();
        })
        .contains("exactly one rescue-bundle"));
        assert!(
            case(&|o| o.push(out("t", "outputs/t", OutputKind::CoordinationText)))
                .contains("permits only")
        );
        assert!(
            case(&|o| o.push(out("s", "outputs/s", OutputKind::SmallText)))
                .contains("permits only")
        );
        let mut handoff_is_bundle = outputs();
        handoff_is_bundle.swap(0, 1);
        assert!(
            check("/inc", &allocs(), &handoff_is_bundle, "rescue", &actor())
                .unwrap_err()
                .contains("not a large-evidence")
        );
        assert!(check("/inc", &allocs(), &outputs(), "absent", &actor())
            .unwrap_err()
            .contains("not a declared output"));
        let mut partial_actor = actor();
        partial_actor.generation_digest.clear();
        assert!(
            check("/inc", &allocs(), &outputs(), "handoff", &partial_actor)
                .unwrap_err()
                .contains("actor")
        );
    }
}
