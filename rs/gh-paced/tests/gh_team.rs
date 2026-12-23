//! The team gh wrapper (`gh-team`, linked into a team's tool directory as `gh`): it names the
//! account and host the team configured, drops every ambient token, and paces every call through
//! gh-paced, which proves that login locally before anything reaches GitHub. The wrapper never
//! recurses through itself and refuses shared-state `gh auth` commands.

use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const PACED: &str = env!("CARGO_BIN_EXE_gh-paced");

/// The PATH a test child sees beside the team's own bin.
/// `GH_PACED_TEST_PATH` lets a hermetic run point at coreutils with
/// no `gh` in them at all.
fn test_path() -> String {
    std::env::var("GH_PACED_TEST_PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string())
}

/// A fake real gh: the pacer's local identity read for team-account prints a stored token, on
/// github.com or on a tenant, and only when no ambient token variable is present; any other call
/// logs its arguments, hosts, and token.
const FAKE_GH: &str = r#"#!/bin/bash
if [ "$1 $2 $3" = "auth token --no-refresh" ]; then
  echo "identity $*" >> "${FAKE_GH_LOG:?}"
  [ "$4" = "--hostname" ] && [ "$6 $7" = "--user team-account" ] \
    && { [ "$5" = "github.com" ] || [ "$5" = "tenant.ghe.com" ] || [ "$5" = "tenant.ghe.com:8443" ]; } \
    && [ -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}${GH_ENTERPRISE_TOKEN:-}${GITHUB_ENTERPRISE_TOKEN:-}" ] \
    && echo stored-token && exit 0
  exit 1
fi
if [ "$1 $2" = "api rate_limit" ]; then
  r=$(( $(date +%s) + 3000 ))
  printf '{"resources":{"core":{"limit":5000,"used":1,"remaining":4999,"reset":%s},"graphql":{"limit":5000,"used":0,"remaining":5000,"reset":%s},"search":{"limit":30,"used":0,"remaining":30,"reset":%s}}}\n' "$r" "$r" "$r"
  exit 0
fi
echo "call $* host=$GH_HOST team=${GH_TEAM_HOST:-<unset>} token=$GH_TOKEN gh_path=${GH_PATH:-<unset>}" >> "${FAKE_GH_LOG:?}"
echo "real gh ran"
"#;

/// Write an executable from a child process, never from this one. A
/// sibling test thread can fork while this process holds a fake open
/// for writing, and that child keeps the descriptor until it execs,
/// so the next exec fails with "Text file busy"; passing alone only
/// confirms that race. A child writer leaves no write descriptor in
/// this process for a sibling's fork to inherit.
fn write_executable(path: &Path, bytes: &[u8]) {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exec /bin/cat > \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    assert!(child.wait().unwrap().success(), "writing {path:?}");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Copy an executable the same way, for a copy this test then runs.
fn copy_executable(from: &Path, to: &Path) {
    assert!(
        Command::new("/bin/cp")
            .arg(from)
            .arg(to)
            .status()
            .unwrap()
            .success(),
        "copying {from:?}"
    );
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Team {
    dir: PathBuf,
}

impl Team {
    fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gh-team-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["bin", "state", "home"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        write_executable(&dir.join("real-gh"), FAKE_GH.as_bytes());
        let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("gh-team");
        symlink(&wrapper, dir.join("bin/gh")).unwrap();
        std::fs::write(dir.join("gh.log"), "").unwrap();
        Self { dir }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.run_program(&self.dir.join("bin/gh"), args, env, None)
    }

    fn run_program(
        &self,
        program: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        cwd: Option<&Path>,
    ) -> Output {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env(
                "PATH",
                format!("{}:{}", self.dir.join("bin").display(), test_path()),
            )
            .env("HOME", self.dir.join("home"))
            .env("GH_PACED", PACED)
            .env("GH_PACED_REAL_GH", self.dir.join("real-gh"))
            .env("GH_PACED_STATE_DIR", self.dir.join("state"))
            .env("FAKE_GH_LOG", self.dir.join("gh.log"))
            .env("GH_TOKEN", "ambient-token-that-must-not-leak")
            .args(args)
            .stdin(Stdio::null());
        for (key, value) in env {
            command.env(key, value);
        }
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        command.output().unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("gh.log")).unwrap()
    }
}

impl Drop for Team {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn runs_the_real_gh_as_the_team_account_through_gh_paced() {
    let team = Team::new("account");
    let output = team.run(
        &["pr", "view", "5"],
        &[("GH_PACED_ACCOUNT", "team-account")],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "real gh ran\n");
    let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("gh-team");
    assert_eq!(
        team.log(),
        format!(
            "identity auth token --no-refresh --hostname github.com --user team-account\n\
             call pr view 5 host=github.com team=github.com token=stored-token gh_path={}\n",
            wrapper.display()
        )
    );
    // gh-paced kept this call on the team account's budget.
    assert!(team.dir.join("state").read_dir().unwrap().next().is_some());
}

#[test]
fn refuses_without_an_account_and_never_falls_back_to_another() {
    let team = Team::new("refusals");
    let missing = team.run(&["pr", "list"], &[]);
    assert_eq!(missing.status.code(), Some(78));
    assert!(stderr(&missing).contains("GH_PACED_ACCOUNT is not set"));
    let other = team.run(&["pr", "list"], &[("GH_PACED_ACCOUNT", "someone-else")]);
    assert_eq!(other.status.code(), Some(78), "{}", stderr(&other));
    assert!(stderr(&other).contains("no usable stored login for someone-else"));
    assert!(stderr(&other).contains("won't fall back"));
    // The local identity read is the only thing that ran.
    assert_eq!(
        team.log(),
        "identity auth token --no-refresh --hostname github.com --user someone-else\n"
    );
}

#[test]
fn refuses_shared_state_auth_commands_and_recursion() {
    let team = Team::new("guards");
    for verb in ["login", "logout", "refresh", "switch", "setup-git"] {
        let output = team.run(&["auth", verb], &[("GH_PACED_ACCOUNT", "team-account")]);
        assert_eq!(output.status.code(), Some(64), "{verb}");
        assert!(stderr(&output).contains("refusing shared-state command"));
    }
    let wrapper = team.dir.join("bin/gh");
    let recursive = team.run(
        &["pr", "list"],
        &[
            ("GH_PACED_ACCOUNT", "team-account"),
            ("GH_PACED_REAL_GH", wrapper.to_str().unwrap()),
        ],
    );
    assert_eq!(recursive.status.code(), Some(78));
    assert!(stderr(&recursive).contains("refusing to recurse"));
    let unpaced = team.run(
        &["pr", "list"],
        &[
            ("GH_PACED_ACCOUNT", "team-account"),
            ("GH_PACED", "/nonexistent/gh-paced"),
        ],
    );
    assert_eq!(unpaced.status.code(), Some(127));
    assert!(stderr(&unpaced).contains("Refusing to call GitHub unpaced"));
    assert_eq!(team.log(), "");
}

#[test]
fn a_local_call_needs_no_login_and_carries_no_ambient_token() {
    let team = Team::new("local");
    let output = team.run(&["--version"], &[("GH_PACED_ACCOUNT", "someone-else")]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    // The fake logs the token it saw, which is empty: the wrapper dropped
    // the ambient one and the pacer had no identity to select.
    let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("gh-team");
    assert_eq!(
        team.log(),
        format!(
            "call --version host=github.com team=github.com token= gh_path={}\n",
            wrapper.display()
        )
    );
}

#[test]
fn gh_path_points_at_the_wrapper_whatever_the_caller_had_ambient() {
    // Gh hands an extension GH_PATH as the way to call back, beside the
    // proved token, and supplies its own absolute path when nobody sets
    // it. The wrapper pins it to itself, so that callback re-proves the
    // login and counts against the nesting depth.
    let team = Team::new("gh-path");
    let output = team.run(
        &["pr", "view", "5"],
        &[
            ("GH_PACED_ACCOUNT", "team-account"),
            ("GH_PATH", "/somewhere/else/gh"),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("gh-team");
    assert!(
        team.log()
            .contains(&format!("gh_path={}", wrapper.display())),
        "{}",
        team.log()
    );
    assert!(!team.log().contains("/somewhere/else"), "{}", team.log());
}

#[test]
fn one_host_rule_covers_direct_path_callers() {
    // Rust dagrun, the Rust planner, local-ci-hub and minibeads all reach
    // this wrapper through PATH with no resolver in between, so a GH_HOST
    // the wrapper ignored ran the same login name on github.com.
    for (name, env, host) in [
        (
            "gh-host",
            vec![("GH_HOST", "tenant.ghe.com")],
            "tenant.ghe.com",
        ),
        (
            "team-host",
            vec![("GH_TEAM_HOST", "tenant.ghe.com")],
            "tenant.ghe.com",
        ),
        (
            "agreeing",
            vec![
                ("GH_HOST", "GitHub.COM.:0443"),
                ("GH_TEAM_HOST", "github.com"),
            ],
            "github.com",
        ),
        (
            "port",
            vec![("GH_HOST", "tenant.ghe.com:8443")],
            "tenant.ghe.com:8443",
        ),
        (
            "blanks",
            vec![("GH_HOST", "  "), ("GH_TEAM_HOST", "")],
            "github.com",
        ),
        (
            "trimmed",
            vec![("GH_HOST", " tenant.ghe.com. ")],
            "tenant.ghe.com",
        ),
    ] {
        let team = Team::new(name);
        let mut env = env;
        env.push(("GH_PACED_ACCOUNT", " team-account "));
        let output = team.run(&["pr", "view", "5"], &env);
        assert_eq!(output.status.code(), Some(0), "{name}: {}", stderr(&output));
        let log = team.log();
        assert!(
            log.contains(&format!(
                "identity auth token --no-refresh --hostname {host} --user team-account"
            )),
            "{name}: {log}"
        );
        assert!(
            log.contains(&format!("call pr view 5 host={host} team={host} ")),
            "{name}: {log}"
        );
    }
}

#[test]
fn conflicting_hosts_refuse_at_78_with_nothing_run() {
    let team = Team::new("conflict");
    let output = team.run(
        &["pr", "view", "5"],
        &[
            ("GH_PACED_ACCOUNT", "team-account"),
            ("GH_HOST", "tenant.ghe.com"),
            ("GH_TEAM_HOST", "other.ghe.com:8443"),
        ],
    );
    assert_eq!(output.status.code(), Some(78), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("GH_HOST and GH_TEAM_HOST"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("tenant.ghe.com"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("other.ghe.com:8443"),
        "{}",
        stderr(&output)
    );
    assert_eq!(team.log(), "");
    // The resolvers' hostile hosts, here too: direct callers meet this
    // wrapper first, so its invalid-host error can't be the one that
    // echoes userinfo or a port spelled with thousands of digits.
    let huge = format!("tenant.ghe.com:{}", "9".repeat(5000));
    for hostile in [
        "user:PLANTED9X7@tenant.ghe.com",
        "https://user:PLANTED9X7@tenant.ghe.com/repos",
        "tenant.ghe.com/repos?token=PLANTED9X7",
        &huge,
        "tenant.ghe.com:0",
        "tenant.ghe.com:65536",
        "-tenant.ghe.com",
    ] {
        let output = team.run(
            &["pr", "view", "5"],
            &[
                ("GH_PACED_ACCOUNT", "team-account"),
                ("GH_HOST", hostile),
                ("GH_TEAM_HOST", "other.ghe.com"),
            ],
        );
        assert_eq!(output.status.code(), Some(78), "{}", stderr(&output));
        assert!(
            !stderr(&output).contains("PLANTED9X7"),
            "{}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("GH_HOST=<invalid host> isn't a hostname"),
            "{}",
            stderr(&output)
        );
        assert!(stderr(&output).len() < 500, "{}", stderr(&output).len());
    }
    assert_eq!(team.log(), "");
    // A whitespace account is no account, the resolver's reading too.
    let blank = team.run(&["pr", "list"], &[("GH_PACED_ACCOUNT", "   ")]);
    assert_eq!(blank.status.code(), Some(78));
    assert!(stderr(&blank).contains("GH_PACED_ACCOUNT is not set"));
    assert_eq!(team.log(), "");
}

#[test]
fn an_invalid_host_refuses_in_both_orders_and_under_any_locale() {
    // Identical to the resolvers' table. `GH_HOST=.` used to become an
    // empty host this script supplied github.com for, it ran on the
    // tenant in one order while refusing in the other, and
    // `github.com:443:443` normalized into a spelling gh-paced accepts.
    let team = Team::new("invalid");
    let long_label = format!("{}.com", "a".repeat(64));
    for invalid in [
        ".",
        ":",
        ".:",
        ":443",
        ".:443",
        "github.com:443:443",
        "tenant:443.",
        "github.com..",
        "github.com::",
        "github.com:443.",
        "x.example:8443:",
        "github.com:443:",
        "-tenant.ghe.com",
        "tenant-.ghe.com",
        "tenant..ghe.com",
        "tenant.ghe.com:0",
        "tenant.ghe.com:65536",
        "user:PLANTED9X7@tenant.ghe.com",
        "https://tenant.ghe.com",
        "tenant.ghe.com/repos",
        "\u{a0}tenant.ghe.com",
        "tenant.ghe.com\u{a0}",
        "\u{1c}tenant.ghe.com",
        "tenant.ghe.com\u{1c}",
        "te nant.ghe.com",
        &long_label,
    ] {
        for (variable, env) in [
            ("GH_HOST", vec![("GH_HOST", invalid)]),
            ("GH_TEAM_HOST", vec![("GH_TEAM_HOST", invalid)]),
        ] {
            let mut env = env;
            // A locale is part of the case: bash's [:space:], case folding
            // and [a-z] all follow it unless the script pins ASCII.
            env.push(("GH_PACED_ACCOUNT", "team-account"));
            env.push(("LC_ALL", "en_US.utf8"));
            let output = team.run(&["pr", "view", "5"], &env);
            assert_eq!(
                output.status.code(),
                Some(78),
                "{invalid:?}: {}",
                stderr(&output)
            );
            assert!(
                stderr(&output).contains(&format!("{variable}=<invalid host> isn't a hostname")),
                "{invalid:?}: {}",
                stderr(&output)
            );
            assert!(!stderr(&output).contains("PLANTED9X7"));
        }
    }
    for env in [
        vec![("GH_HOST", "."), ("GH_TEAM_HOST", "tenant.ghe.com")],
        vec![("GH_HOST", "tenant.ghe.com"), ("GH_TEAM_HOST", ".")],
        vec![("GH_HOST", "TÉNANT.ghe.com")],
    ] {
        let mut env = env;
        env.push(("GH_PACED_ACCOUNT", "team-account"));
        env.push(("LC_ALL", "en_US.utf8"));
        let output = team.run(&["pr", "view", "5"], &env);
        assert_eq!(output.status.code(), Some(78), "{}", stderr(&output));
    }
    assert_eq!(team.log(), "");
    // And an ordinary host still folds ASCII case under that locale.
    let output = team.run(
        &["pr", "view", "5"],
        &[
            ("GH_PACED_ACCOUNT", "team-account"),
            ("GH_HOST", "GitHub.COM.:0443"),
            ("LC_ALL", "en_US.utf8"),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(team.log().contains("host=github.com team=github.com"));
}

#[test]
fn judged_is_executed_for_programs_hardlinks_and_gh_path() {
    let team = Team::new("judged");
    let account = ("GH_PACED_ACCOUNT", "team-account");
    // GH_PACED=gh-paced passed -x on the working directory's file and then
    // exec searched PATH and ran a different one, so a relative program
    // name refuses for both programs.
    let work = team.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    for name in ["gh-paced", "gh"] {
        let fake = work.join(name);
        write_executable(&fake, b"#!/bin/sh\necho cwd-ran >> \"${FAKE_GH_LOG:?}\"\n");
    }
    for (variable, value) in [
        ("GH_PACED", "gh-paced"),
        ("GH_PACED", "./gh-paced"),
        ("GH_PACED_REAL_GH", "gh"),
        ("GH_PACED_REAL_GH", "real/gh"),
    ] {
        let output = team.run_program(
            &team.dir.join("bin/gh"),
            &["pr", "list"],
            &[account, (variable, value)],
            Some(&work),
        );
        assert_eq!(
            output.status.code(),
            Some(78),
            "{variable}={value}: {}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("must be an absolute path"),
            "{}",
            stderr(&output)
        );
    }
    // A hardlink to the wrapper is the wrapper, in either seat. The copy
    // stands in for the shipped script, since a hardlink can't cross from
    // the checkout's device into the test's.
    let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("gh-team");
    let copied = team.dir.join("gh-team-copy");
    copy_executable(&wrapper, &copied);
    let linked = team.dir.join("linked");
    std::fs::hard_link(&copied, &linked).unwrap();
    for variable in ["GH_PACED_REAL_GH", "GH_PACED"] {
        let output = team.run_program(
            &copied,
            &["pr", "list"],
            &[account, (variable, linked.to_str().unwrap())],
            None,
        );
        assert_eq!(
            output.status.code(),
            Some(78),
            "{variable}: {}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("refusing to recurse"),
            "{}",
            stderr(&output)
        );
    }
    assert_eq!(team.log(), "", "something ran in a refusing case");
    // Readlink no longer comes from PATH at all (the empty-entry test
    // below plants one), so a PATH without it isn't a refusal any more.

    // `bash gh` through PATH leaves $0 as the bare name, so GH_PATH comes
    // from BASH_SOURCE and names the wrapper, not $PWD/gh.
    let empty = team.dir.join("empty-cwd");
    std::fs::create_dir_all(&empty).unwrap();
    let output = team.run_program(
        Path::new("/bin/bash"),
        &["gh", "pr", "view", "5"],
        &[account],
        Some(&empty),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        team.log()
            .contains(&format!("gh_path={}", wrapper.display())),
        "{}",
        team.log()
    );
}

#[test]
fn an_empty_path_entry_cant_supply_readlink() {
    // Readlink comes from an absolute path, so a ./readlink behind an
    // empty entry can't pin GH_PATH wherever it likes.
    let team = Team::new("readlink");
    let work = team.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let planted = work.join("readlink");
    write_executable(
        &planted,
        format!(
            "#!/bin/bash\necho ran >> {}\necho /elsewhere/gh\n",
            work.join("readlink-ran").display()
        )
        .as_bytes(),
    );
    let output = team.run_program(
        &team.dir.join("bin/gh"),
        &["pr", "view", "5"],
        &[
            ("GH_PACED_ACCOUNT", "team-account"),
            ("PATH", &format!(":{}", test_path())),
        ],
        Some(&work),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(!work.join("readlink-ran").exists());
    let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("gh-team");
    assert!(
        team.log()
            .contains(&format!("gh_path={}", wrapper.display())),
        "{}",
        team.log()
    );
}

/// The wrapper execs gh-paced, and gh-paced judges the real gh it
/// was handed, so neither a hardlink to the pacer nor a script that
/// proves another account inside runs through the team route.
#[test]
fn a_configured_real_gh_is_judged_through_the_team_route() {
    let team = Team::new("real-gh-judged");
    // The copy stands in for the Cargo binary and the wrapper runs the
    // copy, since a hardlink can't cross from the checkout's device
    // into the test's. Same directory, same device, same inode.
    let pacer = team.dir.join("pacer-copy");
    copy_executable(Path::new(PACED), &pacer);
    let hardlink = team.dir.join("hardlinked-pacer");
    std::fs::hard_link(&pacer, &hardlink).unwrap();
    let script = team.dir.join("wrapper-gh");
    write_executable(
        &script,
        b"#!/bin/bash\nexec /elsewhere/gh-paced --account somebody-else -- \"$@\"\n",
    );
    // A spawn retries an ENOEXEC file through /bin/sh, so deleting
    // the shebang — or opening with a BOM, a blank line, a space, or
    // bare ELF magic — still leaves a script the shell would run
    // under the inner account. The direct route carries the wider
    // table; these are the spellings a review ran through here.
    let body: &[u8] = b"exec /elsewhere/gh-paced --account somebody-else -- \"$@\"\n";
    let mut candidates = vec![hardlink, script];
    for (name, opening) in [
        ("shebangless", &b""[..]),
        ("bom", &b"\xef\xbb\xbf#!/bin/bash\n"[..]),
        ("blank-line", &b"\n#!/bin/bash\n"[..]),
        ("space", &b" #!/bin/bash\n"[..]),
        ("bare-elf", &b"\x7fELF\n"[..]),
    ] {
        let candidate = team.dir.join(format!("opening-{name}"));
        write_executable(&candidate, &[opening, body].concat());
        candidates.push(candidate);
    }
    for candidate in &candidates {
        let output = team.run(
            &["pr", "view", "5"],
            &[
                ("GH_PACED_ACCOUNT", "team-account"),
                ("GH_PACED", pacer.to_str().unwrap()),
                ("GH_PACED_REAL_GH", candidate.to_str().unwrap()),
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(78),
            "{candidate:?}: {}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("might wrap it"),
            "{}",
            stderr(&output)
        );
    }
    assert_eq!(team.log(), "");
    // The loosening an earlier round earned and didn't name: the
    // wrapper needs nothing from PATH, so a PATH that holds nothing
    // still runs the fake it was configured with.
    let output = team.run(
        &["pr", "view", "5"],
        &[("GH_PACED_ACCOUNT", "team-account"), ("PATH", "/nope")],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(team.log().contains("call pr view 5"), "{}", team.log());
}
