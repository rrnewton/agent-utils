//! Owner-declared off-limits path masking (#2163 agentctl-profile-masked-paths).
//!
//! A launched agent runs inside a nested user and mount namespace: the
//! outer namespace bind-mounts an empty read-only directory over each
//! masked path, then the harness execs through a second user-namespace
//! step that restores the real uid and gid. Masking is fail-closed: any
//! setup failure refuses the launch rather than launching unmasked.

use std::path::{Component, Path, PathBuf};

/// Validate a declared masked-path list: absolute, control-free,
/// deduplicated. A tab or newline is refused here, where a profile can
/// say so at load, rather than typed into a pane line (#3036
/// masked-paths-fail-closed).
pub(crate) fn validate_masked_paths(values: &[String], label: &str) -> Result<Vec<String>, String> {
    let mut result: Vec<String> = Vec::new();
    for value in values {
        if value.chars().any(|part| part.is_ascii_control()) {
            return Err(format!(
                "{label} masked_paths entries must not contain ASCII control characters: {value:?}"
            ));
        }
        if value.is_empty() || !Path::new(value).is_absolute() {
            return Err(format!(
                "{label} masked_paths entries must be nonempty absolute paths, not {value:?}"
            ));
        }
        // Reject `.`/`..` so a declared path names one exact location.
        if Path::new(value)
            .components()
            .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
        {
            return Err(format!(
                "{label} masked_paths entries must not contain . or .. components: {value:?}"
            ));
        }
        if !result.contains(value) {
            result.push(value.clone());
        }
    }
    Ok(result)
}

/// Parse a profile's raw `masked_paths` JSON value (an array of strings).
pub(crate) fn masked_paths_from_value(
    value: Option<&serde_json::Value>,
    label: &str,
) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(format!(
            "{label} masked_paths must be an array of absolute paths"
        ));
    };
    let mut raw = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(format!(
                "{label} masked_paths must be an array of absolute paths"
            ));
        };
        raw.push(text.to_owned());
    }
    validate_masked_paths(&raw, label)
}

/// The effective masks: a per-agent override wins over the profile's
/// declared list; with no override the declared list applies.
pub(crate) fn effective_masked_paths(
    declared: &[String],
    override_paths: Option<&[String]>,
) -> Vec<String> {
    match override_paths {
        Some(paths) => paths.to_vec(),
        None => declared.to_vec(),
    }
}

/// Prepare declared masks for one launch (#3036
/// masked-paths-fail-closed), never at profile load: profiles, records
/// and status keep the declared spellings, which may name a path that
/// does not exist on the host merely reading them. Each entry is
/// revalidated, canonicalized with a refusal naming `masked_paths`, the
/// entry and the OS error, and required to be an existing directory
/// other than `/` whose canonical form carries no ASCII control a
/// symlink could smuggle in. Canonical aliases deduplicate and a path
/// under another prepared path drops, so no survivor nests and whether
/// a profile launches never depends on list order.
pub(crate) fn prepare_masked_paths(values: &[String]) -> Result<Vec<String>, String> {
    let mut canonical: Vec<String> = Vec::new();
    for value in &validate_masked_paths(values, "launch")? {
        let resolved = std::fs::canonicalize(value)
            .map_err(|error| format!("masked_paths entry {value:?} cannot be resolved: {error}"))?;
        if resolved == Path::new("/") {
            return Err(format!(
                "masked_paths entry {value:?} is the filesystem root, which cannot be masked"
            ));
        }
        if !std::fs::metadata(&resolved)
            .map_err(|error| format!("masked_paths entry {value:?} cannot be inspected: {error}"))?
            .is_dir()
        {
            return Err(format!(
                "masked_paths entry {value:?} must be an existing directory"
            ));
        }
        let Some(text) = resolved.to_str() else {
            return Err(format!(
                "masked_paths entry {value:?} resolves to a path that is not UTF-8"
            ));
        };
        if text.chars().any(|part| part.is_ascii_control()) {
            return Err(format!(
                "masked_paths entry {value:?} resolves to a path containing ASCII control characters"
            ));
        }
        if !canonical.iter().any(|entry| entry == text) {
            canonical.push(text.to_owned());
        }
    }
    let mut prepared = Vec::new();
    for path in &canonical {
        if !canonical
            .iter()
            .any(|other| other != path && Path::new(path).starts_with(other))
        {
            prepared.push(path.clone());
        }
    }
    Ok(prepared)
}

/// Whether `mountinfo` text covers every prepared mask (#3036
/// masked-paths-fail-closed): the last line naming a mount point --
/// field 5, escaped exactly as the kernel escapes it -- is the topmost
/// mount there, and it must carry `ro` among its mount options (field
/// 6). A pre-existing read-write checkout mount, or an overmount that
/// buried the mask, does not count. Emptiness and the source are not
/// proved from this text; a changed namespace beside this cover and a
/// script that exits on any failed step is the pane proof.
pub(crate) fn mountinfo_covers(text: &str, prepared: &[String]) -> bool {
    prepared.iter().all(|path| {
        let escaped = path
            .replace('\\', r"\134")
            .replace(' ', r"\040")
            .replace('\t', r"\011")
            .replace('\n', r"\012");
        let mut topmost = None;
        for line in text.lines() {
            let mut fields = line.split(' ');
            if fields.nth(4) == Some(escaped.as_str()) {
                topmost = fields.next();
            }
        }
        topmost.is_some_and(|options| options.split(',').any(|option| option == "ro"))
    })
}

/// Real uid/gid of this process, captured before any namespace entry.
pub(crate) fn real_ids() -> (u32, u32) {
    // SAFETY: geteuid/getegid cannot fail.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Mount script shared by the pane entry and the headless wrapper: cover
/// every prepared masked path with an empty read-only directory. Any
/// failure exits nonzero so the caller refuses the launch (fail closed).
///
/// The script refuses its own working directory first (#3036
/// masked-paths-fail-closed): a bind mount does not move an existing cwd
/// dentry, so a shell that starts inside a mask would go on reading it
/// relatively. Judging the actual `pwd -P` here covers a fresh pane, a
/// reused pane, a slot box and the headless spawn alike; the pattern is
/// quoted, so glob characters in a path stay literal. The empty source
/// is one explicit `/tmp` directory, never `$TMPDIR`'s choice, removed
/// once the bind mounts hold it, so nothing leaks and no host path is
/// left to make writable again.
fn mount_script(masked: &[String]) -> String {
    let mut script = String::from("agentctl_mask_cwd=$(pwd -P)");
    for path in masked {
        let refusal = format!(
            "agentctl: masked_paths refuses to launch: the working directory is inside the masked path {path}"
        );
        script.push_str(&format!(
            " && case \"$agentctl_mask_cwd/\" in {}*) printf '%s\\n' {} >&2; exit 1;; esac",
            shell_quote(&format!("{path}/")),
            shell_quote(&refusal)
        ));
    }
    script.push_str(
        " && empty_dir=$(mktemp -d /tmp/agentctl-mask.XXXXXXXX) && chmod 555 \"$empty_dir\"",
    );
    for path in masked {
        script.push_str(&format!(
            " && mount --bind \"$empty_dir\" {} && mount -o remount,ro,bind {}",
            shell_quote(path),
            shell_quote(path)
        ));
    }
    script.push_str(" && rmdir \"$empty_dir\"");
    script
}

/// Pane entry line (#2163) over prepared paths
/// ([`prepare_masked_paths`]): replaces the pane shell with a shell
/// inside the mask namespace, keeping the same PID through `exec` at
/// each step. The harness started afterwards in this pane inherits the
/// namespace.
pub(crate) fn masked_shell_line(masked: &[String], uid: u32, gid: u32) -> String {
    let inner = format!(
        "{} && exec unshare --user --map-user={uid} --map-group={gid} /bin/sh",
        mount_script(masked)
    );
    format!("exec unshare -r -m sh -c {}", shell_quote(&inner))
}

/// Wrap a harness command for a headless launch over prepared paths
/// ([`prepare_masked_paths`]): the returned argv runs the namespace
/// setup, then execs the original command with the real uid/gid. Empty
/// `masked` returns the command unchanged.
pub(crate) fn wrap_command(masked: &[String], command: Vec<String>) -> Vec<String> {
    if masked.is_empty() || command.is_empty() {
        return command;
    }
    let (uid, gid) = real_ids();
    let inner = format!(
        "{} && exec unshare --user --map-user={uid} --map-group={gid} \"$@\"",
        mount_script(masked)
    );
    let mut wrapped = vec![
        "unshare".to_owned(),
        "-r".to_owned(),
        "-m".to_owned(),
        "sh".to_owned(),
        "-c".to_owned(),
        inner,
        "sh".to_owned(),
    ];
    wrapped.extend(command);
    wrapped
}

/// Whether `cwd` is a masked path or lives under one. Both sides are
/// canonicalized when possible so a symlinked spelling still matches.
pub(crate) fn path_is_masked(cwd: &Path, masked: &[String]) -> bool {
    if masked.is_empty() {
        return false;
    }
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    masked.iter().any(|entry| {
        let base: PathBuf = std::fs::canonicalize(entry).unwrap_or_else(|_| PathBuf::from(entry));
        cwd == base || cwd.starts_with(&base)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn scratch(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "agentctl-masked-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    fn namespace_available() -> bool {
        matches!(
            std::process::Command::new("unshare")
                .args(["-r", "-m", "true"])
                .status(),
            Ok(status) if status.success()
        )
    }

    fn run_wrapped(prepared: &[String], cwd: &Path, script: &str) -> std::process::Output {
        let wrapped = wrap_command(
            prepared,
            vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()],
        );
        std::process::Command::new(&wrapped[0])
            .args(&wrapped[1..])
            .current_dir(cwd)
            .output()
            .expect("run wrapped command")
    }

    #[test]
    fn masked_paths_must_be_absolute_and_clean() {
        assert!(validate_masked_paths(&strings(&["/off/limits"]), "profile \"x\"").is_ok());
        let relative = validate_masked_paths(&strings(&["relative/path"]), "profile \"x\"")
            .expect_err("relative masked path refused");
        assert!(relative.contains("absolute"), "{relative}");
        let dotted = validate_masked_paths(&strings(&["/off/../limits"]), "profile \"x\"")
            .expect_err("dotted masked path refused");
        assert!(dotted.contains(".."), "{dotted}");
        let deduped =
            validate_masked_paths(&strings(&["/a", "/a", "/b"]), "profile \"x\"").unwrap();
        assert_eq!(deduped, strings(&["/a", "/b"]));
        for control in ["/off\tlimits", "/off\nlimits", "/off\0limits"] {
            let refused = validate_masked_paths(&strings(&[control]), "profile \"x\"")
                .expect_err("control in a masked path refused at load");
            assert!(refused.contains("masked_paths"), "{refused}");
            assert!(refused.contains("ASCII control"), "{refused}");
        }
    }

    #[test]
    fn preparation_canonicalizes_dedupes_and_refuses_by_name() {
        use std::os::unix::ffi::OsStringExt;
        let root = scratch("prepare");
        let secret = root.join("secret");
        let deep = secret.join("deep");
        let sibling = root.join("secretx");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(secret.join("data.txt"), "off-limits").unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let canonical = vec![secret.display().to_string()];
        // A symlink, a trailing slash and a doubled slash are one mask,
        // in the spelling the kernel will name back.
        assert_eq!(
            prepare_masked_paths(&[
                link.display().to_string(),
                format!("{}/", secret.display()),
                format!("{}//secret", root.display()),
            ])
            .unwrap(),
            canonical
        );
        // A child under its parent drops in either order; a sibling that
        // merely shares a prefix stays.
        for declared in [
            vec![secret.display().to_string(), deep.display().to_string()],
            vec![deep.display().to_string(), secret.display().to_string()],
        ] {
            assert_eq!(prepare_masked_paths(&declared).unwrap(), canonical);
        }
        assert_eq!(
            prepare_masked_paths(&[secret.display().to_string(), sibling.display().to_string(),])
                .unwrap(),
            vec![secret.display().to_string(), sibling.display().to_string()]
        );
        let missing = root.join("missing");
        for (declared, named) in [
            (secret.join("data.txt").display().to_string(), "directory"),
            (missing.display().to_string(), "os error"),
            ("/".to_owned(), "filesystem root"),
            ("/off\tlimits".to_owned(), "ASCII control"),
            ("relative/path".to_owned(), "absolute"),
        ] {
            let refused =
                prepare_masked_paths(std::slice::from_ref(&declared)).expect_err("mask refused");
            assert!(refused.contains("masked_paths"), "{refused}");
            assert!(refused.contains(named), "{refused}");
        }
        assert!(prepare_masked_paths(&[missing.display().to_string()])
            .unwrap_err()
            .contains(&missing.display().to_string()));
        // A symlink cannot smuggle a control or a non-UTF-8 canonical
        // form past the declared spelling.
        let tabbed = root.join("bad\tname");
        std::fs::create_dir_all(&tabbed).unwrap();
        let clean_tab = root.join("clean-tab");
        std::os::unix::fs::symlink(&tabbed, &clean_tab).unwrap();
        let refused =
            prepare_masked_paths(&[clean_tab.display().to_string()]).expect_err("tab refused");
        assert!(refused.contains("ASCII control"), "{refused}");
        let non_utf8 = root.join(std::ffi::OsString::from_vec(b"bad-\xff".to_vec()));
        std::fs::create_dir_all(&non_utf8).unwrap();
        let clean_non_utf8 = root.join("clean-non-utf8");
        std::os::unix::fs::symlink(&non_utf8, &clean_non_utf8).unwrap();
        let refused = prepare_masked_paths(&[clean_non_utf8.display().to_string()])
            .expect_err("non-UTF-8 refused");
        assert!(refused.contains("UTF-8"), "{refused}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn mountinfo_cover_is_the_topmost_read_only_mount() {
        let line = |point: &str, options: &str| {
            format!("36 35 0:32 / {point} {options} - tmpfs tmpfs rw\n")
        };
        let masks = strings(&["/off/limits"]);
        // A pre-existing read-write mount alone proves nothing, and an
        // option merely starting with the letters is not read-only.
        assert!(!mountinfo_covers(
            &line("/off/limits", "rw,relatime"),
            &masks
        ));
        assert!(!mountinfo_covers(&line("/off/limits", "rw,rofoo"), &masks));
        assert!(!mountinfo_covers(&line("/elsewhere", "ro"), &masks));
        // Read-write buried under the mask counts; the mask buried
        // under a later read-write mount does not.
        let covered = format!(
            "{}{}",
            line("/off/limits", "rw,relatime"),
            line("/off/limits", "ro,relatime")
        );
        assert!(mountinfo_covers(&covered, &masks));
        let buried = format!(
            "{}{}",
            line("/off/limits", "ro,relatime"),
            line("/off/limits", "rw,relatime")
        );
        assert!(!mountinfo_covers(&buried, &masks));
        // The kernel's whole escaping, backslash first.
        let escaped = format!(
            "{}{}{}{}",
            line(r"/off/my\040limits", "ro"),
            line(r"/off/back\134slash", "ro"),
            line(r"/off/a\011b", "ro"),
            line(r"/off/a\012b", "ro")
        );
        assert!(mountinfo_covers(
            &escaped,
            &strings(&[
                "/off/my limits",
                r"/off/back\slash",
                "/off/a\tb",
                "/off/a\nb"
            ])
        ));
    }

    #[test]
    fn per_agent_override_wins_over_profile() {
        let declared = strings(&["/declared"]);
        assert_eq!(effective_masked_paths(&declared, None), declared);
        assert_eq!(
            effective_masked_paths(&declared, Some(&strings(&["/override"]))),
            strings(&["/override"])
        );
        // An explicit empty override unmasks: the record wins, even to none.
        assert!(effective_masked_paths(&declared, Some(&[])).is_empty());
    }

    #[test]
    fn wrapped_command_names_every_masked_path() {
        let wrapped = wrap_command(&strings(&["/off/limits"]), strings(&["harness", "--flag"]));
        assert_eq!(wrapped[0], "unshare");
        let script = &wrapped[5];
        assert!(script.contains("/off/limits"), "{script}");
        assert!(script.contains("--map-user="), "{script}");
        // #3036: its own cwd is judged before anything is mounted, the
        // empty source is explicit rather than $TMPDIR's, and it is
        // removed once the bind mounts hold it.
        assert!(script.contains("agentctl_mask_cwd=$(pwd -P)"), "{script}");
        assert!(
            script.contains("mktemp -d /tmp/agentctl-mask.XXXXXXXX"),
            "{script}"
        );
        assert!(script.find("pwd -P") < script.find("mktemp"), "{script}");
        assert!(
            script.find("remount,ro,bind") < script.find("rmdir"),
            "{script}"
        );
        assert_eq!(wrapped[7], "harness");
        assert_eq!(wrapped[8], "--flag");
        // No masks: the command is untouched.
        assert_eq!(
            wrap_command(&[], strings(&["harness"])),
            strings(&["harness"])
        );
    }

    #[test]
    fn masked_shell_line_covers_and_restores_identity() {
        let line = masked_shell_line(&strings(&["/off/limits"]), 1000, 100);
        assert!(line.starts_with("exec unshare -r -m sh -c "), "{line}");
        assert!(line.contains("/off/limits"), "{line}");
        assert!(line.contains("--map-user=1000"), "{line}");
        assert!(line.contains("--map-group=100"), "{line}");
    }

    #[test]
    fn cwd_under_a_masked_path_is_detected() {
        let root =
            std::env::temp_dir().join(format!("agentctl-masked-test-{}", std::process::id()));
        let secret = root.join("secret");
        let inside = secret.join("deep");
        std::fs::create_dir_all(&inside).unwrap();
        let masked = vec![secret.display().to_string()];
        assert!(path_is_masked(&inside, &masked));
        assert!(path_is_masked(&secret, &masked));
        assert!(!path_is_masked(&root, &masked));
        assert!(!path_is_masked(&inside, &[]));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Hermetic end-to-end proof: a temporary directory is the masked
    /// path, and the wrapped command cannot see its contents while
    /// running with the caller's real uid. Skips only when this host
    /// cannot create a user namespace at all.
    #[test]
    fn wrapped_process_cannot_see_the_masked_path() {
        if !namespace_available() {
            return;
        }
        let root = scratch("e2e");
        let secret = root.join("secret");
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("data.txt"), "masked-secret-3036").unwrap();
        let prepared = prepare_masked_paths(&[secret.display().to_string()]).unwrap();
        let wrapped = wrap_command(
            &prepared,
            vec![
                "sh".to_owned(),
                "-c".to_owned(),
                format!(
                    "echo UID=$(id -u); echo LIST-BEGIN; ls {}; echo LIST-END; cat {}/data.txt 2>/dev/null || echo CAT-REFUSED; cat /proc/self/mountinfo",
                    secret.display(),
                    secret.display()
                ),
            ],
        );
        // A missing $TMPDIR decides nothing (#3036): the source is
        // explicit.
        let output = std::process::Command::new(&wrapped[0])
            .args(&wrapped[1..])
            .current_dir(&root)
            .env("TMPDIR", root.join("missing-tmpdir"))
            .output()
            .expect("run wrapped command");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        // Real uid, empty listing, and the secret never readable.
        assert!(output.status.success(), "{text}");
        assert!(text.contains(&format!("UID={}", real_ids().0)), "{text}");
        assert!(text.contains("LIST-BEGIN\nLIST-END"), "{text}");
        assert!(text.contains("CAT-REFUSED"), "{text}");
        assert!(!text.contains("masked-secret-3036"), "{text}");
        // The pane proof's parser accepts the real mount table, and the
        // one source it names is already gone from the host (#3036).
        assert!(mountinfo_covers(&text, &prepared), "{text}");
        let mask = text
            .lines()
            .rev()
            .find(|line| line.split(' ').nth(4) == Some(prepared[0].as_str()))
            .expect("mask line in mountinfo");
        let start = mask.find("agentctl-mask.").expect("mask source named");
        let source: String = mask[start..]
            .chars()
            .take_while(|part| part.is_ascii_alphanumeric() || matches!(part, '-' | '.'))
            .collect();
        assert!(!Path::new("/tmp").join(&source).exists(), "{mask}");
        // The host view is untouched.
        assert_eq!(
            std::fs::read_to_string(secret.join("data.txt")).unwrap(),
            "masked-secret-3036"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn starting_inside_a_mask_refuses_and_neighbours_run() {
        if !namespace_available() {
            return;
        }
        let root = scratch("cwd");
        let secret = root.join("secret");
        let deep = secret.join("deep");
        let sibling = root.join("secretx");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(secret.join("data.txt"), "masked-secret-3036").unwrap();
        std::fs::write(deep.join("d.txt"), "masked-deep-3036").unwrap();
        let prepared = prepare_masked_paths(&[secret.display().to_string()]).unwrap();
        // A bind mount does not move an existing cwd dentry, so the
        // script itself refuses the mask and a subdirectory of it,
        // naming masked_paths and never running the command.
        for (cwd, script) in [
            (&secret, "echo RAN; cat data.txt"),
            (&deep, "echo RAN; cat d.txt"),
        ] {
            let output = run_wrapped(&prepared, cwd, script);
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!output.status.success(), "{text}");
            assert!(text.contains("masked_paths"), "{text}");
            assert!(text.contains(&prepared[0]), "{text}");
            assert!(!text.contains("RAN"), "{text}");
            assert!(!text.contains("masked-secret-3036"), "{text}");
            assert!(!text.contains("masked-deep-3036"), "{text}");
        }
        for cwd in [&root, &sibling] {
            let output = run_wrapped(&prepared, cwd, "echo RAN");
            assert!(output.status.success(), "{output:?}");
            assert_eq!(String::from_utf8_lossy(&output.stdout), "RAN\n");
        }
        // Glob characters and a quote in a mask stay literal: the
        // directory a bare pattern would have matched still runs.
        let globbed = root.join("se'cret[1]");
        let neighbour = root.join("se'cret1");
        std::fs::create_dir_all(&globbed).unwrap();
        std::fs::create_dir_all(&neighbour).unwrap();
        std::fs::write(globbed.join("data.txt"), "masked-secret-3036").unwrap();
        let prepared = prepare_masked_paths(&[globbed.display().to_string()]).unwrap();
        let output = run_wrapped(&prepared, &globbed, "echo RAN; cat data.txt");
        assert!(!output.status.success(), "{output:?}");
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("RAN"),
            "{output:?}"
        );
        let output = run_wrapped(&prepared, &neighbour, "echo RAN");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "RAN\n");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_pane_line_itself_refuses_a_masked_cwd() {
        use std::io::Write;
        if !namespace_available() {
            return;
        }
        // The typed line, quoting layers included, with no Herdr: a
        // shell outside the mask is replaced inside it, and a shell
        // inside it exits naming masked_paths before its input runs.
        let root = scratch("pane-line");
        let secret = root.join("secret");
        std::fs::create_dir_all(&secret).unwrap();
        std::fs::write(secret.join("data.txt"), "masked-secret-3036").unwrap();
        let prepared = prepare_masked_paths(&[secret.display().to_string()]).unwrap();
        let (uid, gid) = real_ids();
        let line = masked_shell_line(&prepared, uid, gid);
        let run = |cwd: &Path| {
            let mut child = std::process::Command::new("sh")
                .args(["-c", &line])
                .current_dir(cwd)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // A refused shell may close the pipe first.
            let _ = child
                .stdin
                .take()
                .unwrap()
                .write_all(format!("echo RAN; ls {}\n", secret.display()).as_bytes());
            child.wait_with_output().unwrap()
        };
        let output = run(&root);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{text}");
        assert!(text.contains("RAN"), "{text}");
        assert!(!text.contains("data.txt"), "{text}");
        let output = run(&secret);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.status.success(), "{text}");
        assert!(text.contains("masked_paths"), "{text}");
        assert!(!text.contains("RAN"), "{text}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn prepared_nested_masks_launch_and_the_parent_reads_empty() {
        if !namespace_available() {
            return;
        }
        let root = scratch("nested");
        let secret = root.join("secret");
        let deep = secret.join("deep");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("d.txt"), "masked-deep-3036").unwrap();
        // Parent first failed by mount order before preparation.
        let prepared =
            prepare_masked_paths(&[secret.display().to_string(), deep.display().to_string()])
                .unwrap();
        let output = run_wrapped(
            &prepared,
            &root,
            &format!("echo LIST-BEGIN; ls {}; echo LIST-END", secret.display()),
        );
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{text}");
        assert!(text.contains("LIST-BEGIN\nLIST-END"), "{text}");
        assert!(!text.contains("masked-deep-3036"), "{text}");
        std::fs::remove_dir_all(&root).ok();
    }
}
