//! Exact routed links (#3472 target-output-enforcement).
//!
//! A checkout's Cargo `target` may be a link into the slot's build cache root
//! (`<slot cache root>/trees/<key>/routes/<route>`), made by the Python
//! `wrkslots.targetroute` tool. Both editions treat such a link as the kept
//! cache link it is: never traversed, never archived or salvaged, never
//! deleted through, kept through a recycle and dropped with its checkout even
//! when the store behind it is gone. Every other symlink keeps today's refusal.
//!
//! This is the Rust mirror of Python `targetroute.exact_routed_link`, byte for
//! byte in what it accepts. A link is exact when
//! - its checkout-relative path is a canonical route (no empty, `.`, `..` or
//!   `.git` component, last component `target`, no other `target` component,
//!   and its parent, resolved where the checkout physically is, stays inside
//!   that checkout);
//! - its lexical target (the link text joined to the link's directory and
//!   normalised, nothing followed) is the derived store of that route for that
//!   checkout: `<slot cache root>/trees/<leaf>-<sha256(rel)[..8]>/routes/<route>`,
//!   where the slot cache root comes from the one derivation Cfg uses
//!   (`active_state::slot_build_cache_root_for`) and `rel` is the checkout's
//!   path inside its slot; and
//! - the tree root's marker `.target-route.json`, when there is one, is a JSON
//!   object whose `checkout` is that checkout. No marker still counts (the
//!   store was reclaimed); an unreadable or corrupt marker does not.
//!
//! The checkout is the nearest enclosing directory below the slots that holds a
//! `.git` (a file or a directory) and whose derivation names the link: a nested
//! worktree and an initialized submodule each carry their own routes, and a
//! directory without a `.git` is never a checkout. Python's `routed_link_in` is
//! the same walk, and `routed_link_matrix.json` is the one table both satisfy.
//!
//! A dangling link is still exact. A foreign link, a link to a copied or moved
//! store, a link into another checkout's tree root and a corrupt marker are
//! not. Nothing here is switched off by `WRKSLOTS_TARGET_ROUTE`: the rollback
//! switch must not strand the cleanup a rollback needs.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

/// The owner marker the tool writes at a tree root.
pub(crate) const MARKER: &str = ".target-route.json";
const TREES: &str = "trees";
const ROUTES: &str = "routes";
const ROUTE_NAME: &str = "target";

/// A checkout's derived identity: where it physically is, the checkout the
/// tool made its links for, and that checkout's tree root. The two differ only
/// while `remove` has the slot fenced (renamed to `.<slot>.fenced.<generation>.<hex>`):
/// the links and the marker still name the original slot path, so everything
/// derived is judged against the logical checkout while the link is read where
/// it physically is.
struct Derived {
    checkout: PathBuf,
    logical: PathBuf,
    tree_root: PathBuf,
}

/// The slot a fenced directory name stands for: `.<slot>.fenced.<digits>.<32 hex>`
/// (Python `\.(.+)\.fenced\.\d+\.[0-9a-f]{32}`, a whole-name match).
fn fenced_slot(name: &str) -> Option<&str> {
    let rest = name.strip_prefix('.')?;
    let (head, hex) = rest.rsplit_once('.')?;
    let (head, generation) = head.rsplit_once('.')?;
    let slot = head.strip_suffix(".fenced")?;
    let hex_ok = hex.len() == 32
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    let generation_ok =
        !generation.is_empty() && generation.bytes().all(|byte| byte.is_ascii_digit());
    (hex_ok && generation_ok && !slot.is_empty()).then_some(slot)
}

/// Replace every character outside `[A-Za-z0-9._-]` with `_`, drop leading
/// dots, and fall back to `tree` (Python `Plan.key`).
fn leaf_slug(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = replaced.trim_start_matches('.');
    if trimmed.is_empty() {
        "tree".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Python `derive_plan` + `Plan.tree_root`: None when the build cache is off,
/// the checkout is not inside a slot below `worktrees`, or a name is not UTF-8
/// (the Python key is a text hash; an unnameable checkout is never exact).
fn derive_from(
    root: &Path,
    worktrees: &Path,
    configured: Option<&Path>,
    checkout: &Path,
) -> Option<Derived> {
    let real = std::fs::canonicalize(checkout).ok()?;
    let slots = std::fs::canonicalize(worktrees).ok()?;
    let inside = real.strip_prefix(&slots).ok()?;
    let physical = inside.components().next()?.as_os_str().to_str()?.to_owned();
    let relative = real.strip_prefix(slots.join(&physical)).ok()?;
    // A fenced slot directory stands for its slot.
    let slot = fenced_slot(&physical).unwrap_or(&physical).to_owned();
    let slot_dir = slots.join(&slot);
    let rel = if relative.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        relative
            .components()
            .map(|part| part.as_os_str().to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?
            .join("/")
    };
    let leaf = if rel == "." {
        "root".to_owned()
    } else {
        real.file_name()?.to_str()?.to_owned()
    };
    // A flat slot's checkout is the slot directory itself: joining an empty
    // relative path would leave a trailing separator the marker never has.
    let logical = if relative.as_os_str().is_empty() {
        slot_dir
    } else {
        slot_dir.join(relative)
    };
    let digest = format!("{:x}", Sha256::digest(rel.as_bytes()));
    let key = format!("{}-{}", leaf_slug(&leaf), &digest[..8]);
    let cache_slot = crate::active_state::slot_build_cache_root_for(root, configured, &slot)?;
    Some(Derived {
        checkout: real,
        logical,
        tree_root: cache_slot.join(TREES).join(key),
    })
}

/// What the derivation reads from a configuration: the project root, the
/// worktrees directory (the slots' parent) and the configured build cache base.
/// Built from the payload (`Value`) or from a loaded `Cfg`, so create, recycle
/// and the lifecycle commands judge a link by the same settings.
#[derive(Clone)]
pub(crate) struct Settings {
    root: PathBuf,
    worktrees: PathBuf,
    configured: Option<PathBuf>,
}

impl Settings {
    pub(crate) fn from_config(config: &Value) -> Option<Self> {
        Some(Self {
            root: PathBuf::from(config.get("root")?.as_str()?),
            worktrees: PathBuf::from(config.get("worktrees")?.as_str()?),
            configured: config
                .get("build_cache_root")
                .and_then(Value::as_str)
                .map(PathBuf::from),
        })
    }

    pub(crate) fn from_cfg(cfg: &crate::active_state::Cfg) -> Self {
        Self {
            root: cfg.root.clone(),
            worktrees: cfg.worktrees.clone(),
            configured: cfg.build_cache_root.clone(),
        }
    }

    fn derive(&self, checkout: &Path) -> Option<Derived> {
        derive_from(
            &self.root,
            &self.worktrees,
            self.configured.as_deref(),
            checkout,
        )
    }
}

/// Python `check_route`, lexical half: canonical, checkout-relative, last
/// component `target`, no other `target`, nothing under `.git`.
fn canonical_route(relative: &str) -> bool {
    if relative.is_empty() || relative.starts_with('/') {
        return false;
    }
    let parts: Vec<&str> = relative.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || matches!(*part, "." | ".." | ".git"))
    {
        return false;
    }
    let (last, rest) = parts.split_last().unwrap_or((&"", &[]));
    *last == ROUTE_NAME && !rest.contains(&ROUTE_NAME)
}

/// `os.path.normpath(os.path.join(parent, target))` for an absolute `parent`.
fn lexical_join(parent: &Path, target: &Path) -> PathBuf {
    let mut out: Vec<OsString> = Vec::new();
    let mut absolute = false;
    let start = if target.is_absolute() { target } else { parent };
    let tail = if target.is_absolute() {
        None
    } else {
        Some(target)
    };
    for path in std::iter::once(start).chain(tail) {
        for part in path.components() {
            match part {
                Component::RootDir => {
                    absolute = true;
                    out.clear();
                }
                Component::Prefix(_) | Component::CurDir => {}
                Component::ParentDir => {
                    if out.last().is_some_and(|last| last != "..") {
                        out.pop();
                    } else if !absolute {
                        out.push(OsString::from(".."));
                    }
                }
                Component::Normal(name) => out.push(name.to_owned()),
            }
        }
    }
    let mut result = PathBuf::new();
    if absolute {
        result.push("/");
    }
    result.extend(out);
    result
}

/// The derived-identity half of `exact_routed_link`, for a known derivation.
fn exact_with(derived: &Derived, relative: &str) -> bool {
    if !canonical_route(relative) {
        return false;
    }
    let link = derived.checkout.join(relative);
    let Some(directory) = link.parent() else {
        return false;
    };
    match std::fs::symlink_metadata(&link) {
        Ok(meta) if meta.file_type().is_symlink() => {}
        _ => return false,
    }
    // The route's parent must resolve inside the checkout.
    match std::fs::canonicalize(directory) {
        Ok(resolved) if resolved == derived.checkout || resolved.starts_with(&derived.checkout) => {
        }
        _ => return false,
    }
    let Ok(target) = std::fs::read_link(&link) else {
        return false;
    };
    let store = derived.tree_root.join(ROUTES).join(relative);
    if lexical_join(directory, &target) != store {
        return false;
    }
    let text = match std::fs::read_to_string(derived.tree_root.join(MARKER)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    let Ok(Value::Object(recorded)) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    derived
        .logical
        .to_str()
        .is_some_and(|checkout| recorded.get("checkout").and_then(Value::as_str) == Some(checkout))
}

/// Whether `link` is an exact routed link of the checkout that holds it: Python
/// `routed_link_in`. The enclosing directories below the slots that hold a
/// `.git` are tried nearest first, each as the checkout with the route being
/// the link's path inside it (a populated submodule is judged as its own
/// repository, yet its route belongs to the checkout above it); a directory
/// without a `.git` is never a checkout.
pub(crate) fn exact_routed_link_at(settings: &Settings, link: &Path) -> bool {
    if link.file_name() != Some(std::ffi::OsStr::new(ROUTE_NAME)) {
        return false;
    }
    // A spelling with an empty, `.` or `..` piece names the same file by a path
    // that hides which directory holds it: judge only a path as it physically reads.
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = link.as_os_str().as_bytes();
        for (index, piece) in bytes.split(|byte| *byte == b'/').enumerate() {
            if (index == 0 && piece.is_empty()) && bytes.first() == Some(&b'/') {
                continue;
            }
            if piece.is_empty() || piece == b"." || piece == b".." {
                return false;
            }
        }
    }
    match std::fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_symlink() => {}
        _ => return false,
    }
    let mut boundaries = vec![settings.worktrees.clone()];
    if let Ok(real) = std::fs::canonicalize(&settings.worktrees) {
        boundaries.push(real);
    }
    for ancestor in link.ancestors().skip(1) {
        if boundaries.iter().any(|bound| ancestor == bound)
            || !boundaries.iter().any(|bound| ancestor.starts_with(bound))
        {
            break;
        }
        if !ancestor.join(".git").exists() {
            continue;
        }
        let Some(derived) = settings.derive(ancestor) else {
            // Off, no longer inside a slot, or a name that is not text: no
            // enclosing checkout can be exact either.
            return false;
        };
        let Some(route) = link
            .strip_prefix(ancestor)
            .ok()
            .and_then(|route| route.to_str())
        else {
            return false;
        };
        if exact_with(&derived, route) {
            return true;
        }
    }
    false
}

/// Whether `dir/relative` is an exact routed link (see [`exact_routed_link_at`]).
pub(crate) fn exact_routed_link_with(settings: &Settings, dir: &Path, relative: &str) -> bool {
    if relative.rsplit('/').next() != Some(ROUTE_NAME) {
        return false;
    }
    exact_routed_link_at(settings, &dir.join(relative))
}

/// [`exact_routed_link_with`] for a configuration payload.
pub(crate) fn exact_routed_link(config: &Value, dir: &Path, relative: &str) -> bool {
    Settings::from_config(config)
        .is_some_and(|settings| exact_routed_link_with(&settings, dir, relative))
}

/// Drop the ignored (`! `) and untracked (`? `) status lines that name an exact
/// routed link of `checkout`: finish reads the link as the kept cache link it
/// is, not as ignored or untracked content, so it doesn't depend on an ignore
/// file surviving. Every other line stays as it was.
pub(crate) fn status_outside_routed_links(config: &Value, checkout: &Path, status: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for line in status.lines() {
        let routed = line
            .strip_prefix("! ")
            .or_else(|| line.strip_prefix("? "))
            .is_some_and(|found| exact_routed_link(config, checkout, found.trim_end_matches('/')));
        if !routed {
            kept.push(line);
        }
    }
    if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    fn derive(config: &Value, checkout: &Path) -> Option<Derived> {
        Settings::from_config(config)?.derive(checkout)
    }

    /// A project root, a worktrees directory with one slot checkout and a
    /// build cache base, all inside one disposable directory.
    struct Fixture {
        base: PathBuf,
        config: Value,
        checkout: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let base =
                std::env::temp_dir().join(format!("wrkslots-routed-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&base);
            let project = base.join("project");
            let worktrees = project.join("worktrees");
            let checkout = worktrees.join("slot01").join("product");
            std::fs::create_dir_all(checkout.join("rs")).unwrap();
            std::fs::create_dir_all(checkout.join("ext/minibeads")).unwrap();
            // A checkout is a directory that holds a `.git`; a populated
            // submodule's is a file.
            std::fs::create_dir_all(checkout.join(".git")).unwrap();
            std::fs::write(checkout.join("ext/minibeads/.git"), b"gitdir: x\n").unwrap();
            let config = json!({
                "root": project.to_str().unwrap(),
                "worktrees": worktrees.to_str().unwrap(),
                "build_cache_root": base.join("targets").to_str().unwrap(),
            });
            Self {
                base,
                config,
                checkout: std::fs::canonicalize(checkout).unwrap(),
            }
        }

        fn derived(&self) -> Derived {
            derive(&self.config, &self.checkout).expect("derivable")
        }

        fn store(&self, route: &str) -> PathBuf {
            self.derived().tree_root.join(ROUTES).join(route)
        }

        fn marker(&self, text: &str) {
            let root = self.derived().tree_root;
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(MARKER), text).unwrap();
        }

        fn good_marker(&self) {
            self.marker(&json!({"checkout": self.checkout.to_str().unwrap()}).to_string());
        }

        fn link(&self, route: &str, target: &Path) {
            let at = self.checkout.join(route);
            let _ = std::fs::remove_file(&at);
            symlink(target, at).unwrap();
        }

        fn exact(&self, route: &str) -> bool {
            exact_routed_link(&self.config, &self.checkout, route)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn derivation_matches_the_python_tool_byte_for_byte() {
        // `Plan.key` for a checkout at `product` inside slot01 is
        // `product-<sha256("product")[:8]>`.
        let fixture = Fixture::new("derive");
        let digest = format!("{:x}", Sha256::digest(b"product"));
        let derived = fixture.derived();
        assert_eq!(
            derived.tree_root.file_name().unwrap().to_str().unwrap(),
            format!("product-{}", &digest[..8])
        );
        let slot_root = crate::active_state::slot_build_cache_root_for(
            Path::new(fixture.config["root"].as_str().unwrap()),
            Some(Path::new(
                fixture.config["build_cache_root"].as_str().unwrap(),
            )),
            "slot01",
        )
        .unwrap();
        assert_eq!(derived.tree_root.parent().unwrap(), slot_root.join(TREES));
        assert_eq!(leaf_slug("a b/é"), "a_b__");
        assert_eq!(leaf_slug("..hidden"), "hidden");
        assert_eq!(leaf_slug("..."), "tree");
    }

    #[test]
    fn a_link_to_the_derived_store_is_exact_with_and_without_a_marker_or_store() {
        let fixture = Fixture::new("exact");
        let store = fixture.store("rs/target");
        // No store and no marker: dangling, still exact.
        fixture.link("rs/target", &store);
        assert!(fixture.exact("rs/target"));
        std::fs::create_dir_all(&store).unwrap();
        assert!(fixture.exact("rs/target"));
        fixture.good_marker();
        assert!(fixture.exact("rs/target"));
        // A relative spelling of the same store is the same lexical target.
        let relative = pathdiff(&store, &fixture.checkout.join("rs"));
        fixture.link("rs/target", &relative);
        assert!(fixture.exact("rs/target"), "{}", relative.display());
        // A route in a directory that is its own checkout subtree.
        fixture.link(
            "ext/minibeads/target",
            &fixture.store("ext/minibeads/target"),
        );
        assert!(fixture.exact("ext/minibeads/target"));
    }

    fn pathdiff(target: &Path, from: &Path) -> PathBuf {
        let target: Vec<_> = target.components().collect();
        let from: Vec<_> = from.components().collect();
        let common = target
            .iter()
            .zip(&from)
            .take_while(|(left, right)| left == right)
            .count();
        let mut out = PathBuf::new();
        for _ in common..from.len() {
            out.push("..");
        }
        for part in &target[common..] {
            out.push(part.as_os_str());
        }
        out
    }

    #[test]
    fn foreign_copied_and_moved_links_are_not_exact() {
        let fixture = Fixture::new("foreign");
        fixture.good_marker();
        let elsewhere = fixture.base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        fixture.link("rs/target", &elsewhere);
        assert!(!fixture.exact("rs/target"), "a foreign link");
        // A copy of the store under another tree root is not the derived one.
        let copy = fixture
            .derived()
            .tree_root
            .with_file_name("product-00000000")
            .join(ROUTES)
            .join("rs/target");
        std::fs::create_dir_all(&copy).unwrap();
        fixture.link("rs/target", &copy);
        assert!(!fixture.exact("rs/target"), "a link to a copied store");
        // The derived store of ANOTHER route is not this route's store.
        fixture.link("rs/target", &fixture.store("vibe-talk/target"));
        assert!(
            !fixture.exact("rs/target"),
            "a link to another route's store"
        );
        // Neither is the tree root itself, nor a path through the store.
        fixture.link("rs/target", &fixture.derived().tree_root);
        assert!(!fixture.exact("rs/target"));
        fixture.link("rs/target", &fixture.store("rs/target").join("debug"));
        assert!(!fixture.exact("rs/target"));
    }

    #[test]
    fn a_marker_that_is_corrupt_or_names_another_checkout_is_not_exact() {
        let fixture = Fixture::new("marker");
        fixture.link("rs/target", &fixture.store("rs/target"));
        assert!(fixture.exact("rs/target"));
        fixture.marker("{not json");
        assert!(!fixture.exact("rs/target"), "corrupt marker");
        fixture.marker("[]");
        assert!(!fixture.exact("rs/target"), "marker that is not an object");
        fixture.marker("{}");
        assert!(!fixture.exact("rs/target"), "marker without a checkout");
        fixture.marker(&json!({"checkout": 7}).to_string());
        assert!(
            !fixture.exact("rs/target"),
            "marker with a non-text checkout"
        );
        fixture.marker(&json!({"checkout": "/somewhere/else"}).to_string());
        assert!(
            !fixture.exact("rs/target"),
            "marker naming another checkout"
        );
        // An unreadable marker (a directory in its place) is not exact either.
        let marker = fixture.derived().tree_root.join(MARKER);
        std::fs::remove_file(&marker).unwrap();
        std::fs::create_dir(&marker).unwrap();
        assert!(!fixture.exact("rs/target"), "unreadable marker");
        std::fs::remove_dir(&marker).unwrap();
        fixture.good_marker();
        assert!(fixture.exact("rs/target"));
    }

    #[test]
    fn only_canonical_routes_are_exact() {
        let fixture = Fixture::new("routes");
        fixture.good_marker();
        for route in ["rs/target", "ext/minibeads/target"] {
            fixture.link(route, &fixture.store(route));
        }
        assert!(fixture.exact("rs/target"));
        for bad in [
            "",
            "/rs/target",
            "rs/../rs/target",
            "rs//target",
            "./rs/target",
            "rs/target/",
            "rs/target/target",
            "target/rs/target",
            ".git/target",
            "rs/.git/target",
            "rs/not-target",
            "rs",
        ] {
            assert!(!canonical_route(bad), "{bad:?}");
            assert!(!fixture.exact(bad), "{bad:?}");
        }
        // A real directory or file named target is not a link.
        std::fs::create_dir_all(fixture.checkout.join("vibe-talk/target")).unwrap();
        assert!(!fixture.exact("vibe-talk/target"));
        std::fs::write(fixture.checkout.join("plain-target"), b"x").unwrap();
        assert!(!fixture.exact("plain-target"));
    }

    #[test]
    fn a_route_below_a_link_that_leaves_the_checkout_is_not_exact() {
        let fixture = Fixture::new("escape");
        fixture.good_marker();
        let outside = fixture.base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        // `out` leaves the checkout, so `out/target` resolves outside it.
        symlink(&outside, fixture.checkout.join("out")).unwrap();
        symlink(fixture.store("out/target"), outside.join("target")).unwrap();
        assert!(!fixture.exact("out/target"));
    }

    #[test]
    fn a_submodule_repository_resolves_its_route_to_the_checkout_above_it() {
        let fixture = Fixture::new("submodule");
        fixture.good_marker();
        let route = "ext/minibeads/target";
        fixture.link(route, &fixture.store(route));
        let submodule = fixture.checkout.join("ext/minibeads");
        // Judged as its own repository, with the route relative to it.
        assert!(exact_routed_link(&fixture.config, &submodule, "target"));
        assert!(exact_routed_link(&fixture.config, &fixture.checkout, route));
        // The link is what is judged: how a caller splits it into a directory
        // and a route changes nothing, even from a directory above the slots.
        assert!(exact_routed_link(
            &fixture.config,
            &fixture.base,
            "project/worktrees/slot01/product/ext/minibeads/target"
        ));
        // A directory without a `.git` is never a checkout: the store derived by
        // treating `ext` as one is not this link's store.
        let ancestor = derive(&fixture.config, &fixture.checkout.join("ext")).unwrap();
        fixture.link(
            route,
            &ancestor.tree_root.join(ROUTES).join("minibeads/target"),
        );
        assert!(!exact_routed_link(
            &fixture.config,
            &fixture.checkout,
            route
        ));
        fixture.link(route, &fixture.store(route));
        // Off: the build cache is not configured, so nothing is a routed link.
        let mut off = fixture.config.clone();
        off["build_cache_root"] = json!("none");
        assert!(!exact_routed_link(&off, &fixture.checkout, route));
    }

    #[test]
    fn a_fenced_slot_is_judged_as_the_slot_it_stands_for() {
        let fixture = Fixture::new("fence");
        fixture.good_marker();
        for route in ["rs/target", "ext/minibeads/target"] {
            fixture.link(route, &fixture.store(route));
        }
        let slots = fixture
            .checkout
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_path_buf();
        let hex = "0123456789abcdef0123456789abcdef";
        let tree_root = fixture.derived().tree_root;
        let fenced = slots.join(format!(".slot01.fenced.7.{hex}"));
        std::fs::rename(slots.join("slot01"), &fenced).unwrap();
        let physical = fenced.join("product");
        // The link is read where it physically is; the store and the marker are
        // judged against the slot the fence stands for.
        assert!(exact_routed_link(&fixture.config, &physical, "rs/target"));
        assert!(exact_routed_link(
            &fixture.config,
            &physical.join("ext/minibeads"),
            "target"
        ));
        assert_eq!(
            fenced_slot(&format!(".slot01.fenced.7.{hex}")),
            Some("slot01")
        );
        assert_eq!(fenced_slot(&format!(".a.b.fenced.12.{hex}")), Some("a.b"));
        // Anything that is not exactly a fence name is its own slot name, whose
        // derived store the link does not name.
        for bad in [
            format!(".slot01.fenced.7.{}", &hex[1..]),
            format!(".slot01.fenced.7.{}", hex.to_uppercase()),
            format!(".slot01.fenced.x.{hex}"),
            format!(".slot01.fenced..{hex}"),
            format!("..fenced.7.{hex}"),
            format!("slot01.fenced.7.{hex}"),
            format!(".slot01.fenced.7.{hex}.old"),
        ] {
            assert_eq!(fenced_slot(&bad), None, "{bad}");
            let moved = slots.join(&bad);
            std::fs::rename(&fenced, &moved).unwrap();
            assert!(
                !exact_routed_link(&fixture.config, &moved.join("product"), "rs/target"),
                "{bad}"
            );
            std::fs::rename(&moved, &fenced).unwrap();
        }
        assert!(exact_routed_link(&fixture.config, &physical, "rs/target"));
        // A marker that names a different checkout is still not exact when fenced.
        std::fs::write(
            tree_root.join(MARKER),
            json!({"checkout": physical.to_str().unwrap()}).to_string(),
        )
        .unwrap();
        assert!(!exact_routed_link(&fixture.config, &physical, "rs/target"));
    }

    #[test]
    fn status_lines_naming_exact_links_are_dropped_and_others_stay() {
        let fixture = Fixture::new("status");
        fixture.good_marker();
        fixture.link("rs/target", &fixture.store("rs/target"));
        let elsewhere = fixture.base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        fixture.link("ext/minibeads/target", &elsewhere);
        let status = "! rs/target\n! ext/minibeads/target\n? notes.txt\n1 .M N... f\n";
        assert_eq!(
            status_outside_routed_links(&fixture.config, &fixture.checkout, status),
            "! ext/minibeads/target\n? notes.txt\n1 .M N... f\n"
        );
        assert_eq!(
            status_outside_routed_links(&fixture.config, &fixture.checkout, "! rs/target\n"),
            ""
        );
    }

    // ---- the table both editions satisfy (`routed_link_matrix.json`) -------------------------

    const MATRIX: &str = include_str!("routed_link_matrix.json");

    fn matrix_cases() -> Vec<Value> {
        serde_json::from_str::<Value>(MATRIX).expect("the matrix is strict JSON")["cases"]
            .as_array()
            .expect("cases")
            .clone()
    }

    fn flag(case: &Value, key: &str) -> bool {
        case.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    fn word<'a>(case: &'a Value, key: &str, default: &'a str) -> &'a str {
        case.get(key).and_then(Value::as_str).unwrap_or(default)
    }

    fn hex_bytes(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
            .collect()
    }

    /// Build one case on disk as the matrix's `doc` field specifies; returns the
    /// settings, the link where it physically is (after any fencing) and the
    /// directory to remove afterwards.
    fn build_case(case: &Value) -> (Settings, PathBuf, PathBuf) {
        use std::os::unix::ffi::OsStrExt;
        let name = case["name"].as_str().expect("name");
        let scratch =
            std::env::temp_dir().join(format!("wrkslots-matrix-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();
        let base = std::fs::canonicalize(&scratch).unwrap();
        let project = base.join("project");
        let slots = project.join("worktrees");
        std::fs::create_dir_all(&slots).unwrap();
        let settings = Settings {
            root: project.clone(),
            worktrees: slots.clone(),
            configured: Some(base.join("targets")),
        };
        let slot_dir = slots.join("slot01");
        let checkout = if word(case, "layout", "nested") == "flat" {
            slot_dir.clone()
        } else if let Some(hex) = case.get("checkout_name_hex").and_then(Value::as_str) {
            slot_dir.join(std::ffi::OsStr::from_bytes(&hex_bytes(hex)))
        } else {
            slot_dir.join("product")
        };
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        if flag(case, "submodule") {
            std::fs::create_dir_all(checkout.join("ext/minibeads")).unwrap();
            std::fs::write(checkout.join("ext/minibeads/.git"), b"gitdir: x\n").unwrap();
        }
        let route = word(case, "route", "rs/target");
        let link = checkout.join(route);
        if flag(case, "parent_escape") {
            let outside = base.join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            symlink(&outside, checkout.join("rs")).unwrap();
        } else {
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        }
        // The store and the marker are derived for the LOGICAL checkout, before any fence.
        let derived = settings.derive(&checkout);
        let tree_root = derived.as_ref().map_or_else(
            || base.join("targets/underivable"),
            |derived| derived.tree_root.clone(),
        );
        // The marker names the checkout as the case built it, not as the module
        // derives it, so a derivation bug can't hide behind its own output.
        let logical = checkout.to_string_lossy().into_owned();
        let store = tree_root.join(ROUTES).join(route);
        let target: PathBuf = match case["link"].as_str().expect("link") {
            "store" => store.clone(),
            "other-route" => tree_root.join(ROUTES).join("vibe-talk/target"),
            "foreign" => {
                let elsewhere = base.join("targets/elsewhere");
                std::fs::create_dir_all(&elsewhere).unwrap();
                elsewhere
            }
            "copied-store" => {
                let mut copy = store.clone().into_os_string();
                copy.push(".copy");
                PathBuf::from(copy)
            }
            "relative-store" => pathdiff(&store, link.parent().unwrap()),
            "store-slash" => PathBuf::from(format!("{}/", store.display())),
            "ancestor-store" => settings
                .derive(&checkout.join("ext"))
                .expect("ext derives")
                .tree_root
                .join(ROUTES)
                .join("minibeads/target"),
            other => panic!("unknown link kind {other}"),
        };
        symlink(&target, &link).unwrap();
        if flag(case, "store_exists") {
            std::fs::create_dir_all(&store).unwrap();
        }
        let marker = match word(case, "marker", "absent") {
            "absent" => None,
            "ok" => Some(
                json!({"schema": 2, "checkout": logical})
                    .to_string()
                    .into_bytes(),
            ),
            "wrong-checkout" => Some(
                json!({"checkout": "/somewhere/else"})
                    .to_string()
                    .into_bytes(),
            ),
            "text" => Some(word(case, "marker_text", "").as_bytes().to_vec()),
            "non-utf8" => Some(hex_bytes(word(case, "marker_hex", ""))),
            "nan" => Some(
                format!(
                    "{{\"checkout\": {}, \"x\": NaN}}",
                    serde_json::to_string(&logical).unwrap()
                )
                .into_bytes(),
            ),
            "overflow" => Some(
                format!(
                    "{{\"checkout\": {}, \"x\": 1e999}}",
                    serde_json::to_string(&logical).unwrap()
                )
                .into_bytes(),
            ),
            "surrogate" => Some(
                format!(
                    "{{\"checkout\": {}, \"x\": \"\\ud800\"}}",
                    serde_json::to_string(&logical).unwrap()
                )
                .into_bytes(),
            ),
            "array" => Some(b"[\"checkout\"]".to_vec()),
            "no-checkout" => Some(json!({"routes": []}).to_string().into_bytes()),
            "checkout-number" => Some(json!({"checkout": 7}).to_string().into_bytes()),
            other => panic!("unknown marker kind {other}"),
        };
        if let Some(bytes) = marker {
            std::fs::create_dir_all(&tree_root).unwrap();
            std::fs::write(tree_root.join(MARKER), bytes).unwrap();
        }
        let physical = if flag(case, "fenced") {
            let fenced = slots.join(format!(".slot01.fenced.1.{}", "a".repeat(32)));
            std::fs::rename(&slot_dir, &fenced).unwrap();
            fenced.join(link.strip_prefix(&slot_dir).unwrap())
        } else {
            link
        };
        (settings, physical, base)
    }

    #[test]
    fn matrix_case_names_are_unique_and_every_case_is_buildable() {
        let cases = matrix_cases();
        assert!(cases.len() >= 20, "{} cases", cases.len());
        let mut names: Vec<&str> = cases
            .iter()
            .filter_map(|case| case["name"].as_str())
            .collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total, "case names are unique");
        assert!(cases.iter().all(|case| case["expect"].is_boolean()));
    }

    #[test]
    fn every_matrix_case_gets_the_answer_both_editions_must_give() {
        let mut wrong: Vec<String> = Vec::new();
        for case in matrix_cases() {
            let (settings, link, base) = build_case(&case);
            let got = exact_routed_link_at(&settings, &link);
            let _ = std::fs::remove_dir_all(&base);
            let expect = case["expect"].as_bool().unwrap();
            if got != expect {
                wrong.push(format!("{}: expected {expect}, got {got}", case["name"]));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn lexical_join_collapses_like_normpath() {
        let parent = Path::new("/a/b/rs");
        assert_eq!(
            lexical_join(parent, Path::new("/x/y/../z")),
            PathBuf::from("/x/z")
        );
        assert_eq!(
            lexical_join(parent, Path::new("../c/./d")),
            PathBuf::from("/a/b/c/d")
        );
        assert_eq!(
            lexical_join(parent, Path::new("../../../../..")),
            PathBuf::from("/")
        );
    }
}
