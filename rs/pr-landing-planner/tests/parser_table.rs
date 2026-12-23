//! The parser table in the user guide, run against the built binary.
//!
//! The guide's "Parser shapes" section promises exact answers for
//! `--version` in every position, empty values by flag kind, a
//! flag-shaped next word, and this flat parser's other neighbours.
//! Those sentences were exact when a review probed about 110 spellings
//! in both editions, and nothing shipped asserted any of them, so a
//! parser change could leave the table quietly wrong. This file pins
//! the table's spellings and the neighbours that follow from the same
//! shape; `py/tests/test_planner_cli.py` pins the same list for the
//! subcommand-shaped edition, where the answers part company.
//!
//! Everything is hermetic. A live plan meets recorder fakes in a
//! directory that's the whole of `PATH`, under a clean environment and
//! a fake home, so no system program and no network is anywhere near
//! it. The version number itself isn't pinned here, because the
//! package test that owns the golden already fails on a bump.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_pr-landing-planner");

/// A recorder that answers an empty pull-request list. One script
/// stands under `gh`, `git` and `--help`, because which name received
/// the line is part of what the flag-shaped rows promise.
const RECORDER: &str = "#!/bin/sh\n\
printf '%s\\n' \"$0 $*\" >> \"$FAKE_LOG\"\n\
case \"$*\" in *\"pr list\"*) echo '[]';; *) echo '';; esac\n";

/// Write an executable from a child process, never from this one: a
/// sibling test thread can fork while this process holds a fake open
/// for writing, and that child keeps the descriptor until it execs.
fn write_executable(path: &std::path::Path, text: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exec /bin/cat > \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "writing {path:?}");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "planner-parser-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["fakebin", "home", "tmp", "work"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for program in ["gh", "git", "--help"] {
            write_executable(&dir.join("fakebin").join(program), RECORDER);
        }
        Self { dir }
    }

    /// One invocation under a clean environment whose `PATH` holds
    /// only the recorders, with the recorder log cleared first.
    fn run(&self, args: &[&str]) -> (Output, String) {
        let log = self.dir.join("fake.log");
        let _ = std::fs::remove_file(&log);
        let output = Command::new(BIN)
            .args(args)
            .current_dir(self.dir.join("work"))
            .env_clear()
            .env("PATH", self.dir.join("fakebin"))
            .env("HOME", self.dir.join("home"))
            .env("TMPDIR", self.dir.join("tmp"))
            .env("FAKE_LOG", &log)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let recorded = std::fs::read_to_string(&log).unwrap_or_default();
        (output, recorded)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// What a spelling printed, in the guide's own terms. Help and the
/// guide compare against the real text rather than a marker, because
/// "every line here that prints help prints the same general help" is
/// one of the promises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Printed {
    Version,
    Guide,
    Help,
    Quickstart,
    Refused,
}

struct Table {
    sb: Sandbox,
    help: String,
    guide: String,
}

impl Table {
    fn new(name: &str) -> Self {
        let sb = Sandbox::new(name);
        let (help, _) = sb.run(&["--help"]);
        let (guide, _) = sb.run(&["--userguide"]);
        assert_eq!(help.status.code(), Some(0));
        assert_eq!(guide.status.code(), Some(0));
        Self {
            sb,
            help: stdout(&help),
            guide: stdout(&guide),
        }
    }

    fn check(&self, args: &[&str], expected: Printed) -> (Output, String) {
        let (output, recorded) = self.sb.run(args);
        let out = stdout(&output);
        let printed = if output.status.code() == Some(2) {
            Printed::Refused
        } else if out == self.help {
            Printed::Help
        } else if out == self.guide {
            Printed::Guide
        } else if out.starts_with("pr-landing-planner ") && out.contains("\ncommit ") {
            Printed::Version
        } else if out.contains("ADVISORY") {
            Printed::Quickstart
        } else {
            panic!(
                "{args:?}: exit {:?}, stdout {out:.200?}, stderr {}",
                output.status.code(),
                stderr(&output)
            );
        };
        assert_eq!(
            printed,
            expected,
            "{args:?}: exit {:?}, stderr {}",
            output.status.code(),
            stderr(&output)
        );
        if expected == Printed::Refused {
            assert!(out.is_empty(), "{args:?} refused with stdout {out:.200?}");
        } else {
            assert_eq!(output.status.code(), Some(0), "{args:?}");
        }
        (output, recorded)
    }

    fn check_all(&self, cases: &[&[&str]], expected: Printed) {
        for args in cases {
            self.check(args, expected);
        }
    }
}

/// `--version` answers before anything behind it is read only where
/// this flat parser recognizes it, which is anywhere — and an unknown
/// word in front of it still refuses on sight. The guide beats help in
/// either order here, where help wins in the other edition.
#[test]
fn the_version_and_guide_table_answers_as_documented() {
    let table = Table::new("version");
    table.check_all(
        &[
            &["--version"],
            &["--version", "--bogus"],
            &["--version", "plan"],
            &["plan", "--version"],
            &["quickstart", "--version"],
            &["plan", "--help", "--version"],
            &["--version=foo"],
            &["plan", "--version=foo"],
            &["--help", "--version"],
            &["--version", "--help"],
            &["-h", "--version"],
            &["--version", "-h"],
            &["--userguide", "--version"],
            &["--version", "--userguide"],
            &["--help=bogus", "--version"],
            &["--version", "--userguide", "--bogus"],
        ],
        Printed::Version,
    );
    table.check_all(
        &[
            &["--help", "--userguide"],
            &["--userguide", "--help"],
            &["plan", "--help", "--userguide"],
            &["quickstart", "--userguide"],
            &["--userguide=foo"],
            &["--userguide", "plan"],
            &["--userguide", "--gh-cmd", ""],
        ],
        Printed::Guide,
    );
    // The refusals name their kind, because the table distinguishes an
    // unknown option from an unknown command.
    let (output, _) = table.check(&["--bogus", "--version"], Printed::Refused);
    assert!(
        stderr(&output).contains("unknown option"),
        "{}",
        stderr(&output)
    );
    let (output, _) = table.check(&["bogus", "--version"], Printed::Refused);
    assert!(
        stderr(&output).contains("unknown command"),
        "{}",
        stderr(&output)
    );
    table.check_all(
        &[
            &["--userguide", "--bogus"],
            &["--userguide=foo", "--bogus"],
            &["--bogus"],
            &["-hh"],
            &["plan", "-hh"],
            &["--help", "-hh"],
            &["-hh", "--version"],
            &["--vers"],
            &["--ver"],
            &["--user"],
            &["--hel"],
            &["plan", "--hel"],
            &["plan", "--repo=o/r", "--hel"],
            &["-v"],
            &["--"],
            &["plan", "--", "--help"],
            &["--help", "--"],
            &["--help", "--bogus"],
            &["--bogus", "--help"],
            &["plan", "graph", "--help"],
            &["graph", "plan", "--help"],
            &["plan", "plan", "--help"],
            &["--help", "plan", "graph"],
            &["plan", "extra"],
            &["extra"],
            &["plan", "--help", "extra"],
            &["Plan"],
            &["QUICKSTART"],
        ],
        Printed::Refused,
    );
    // A flag-shaped value is a value, so no command stands on this
    // line and the general help prints.
    table.check(&["--gh-cmd", "--version"], Printed::Help);
}

/// Every flag stands anywhere on the line, unrelated subcommand flags
/// included, and a boolean flag ignores its inline value. Help still
/// waits for the whole line, so a missing value, an extra word and a
/// value its type or choices refuse all exit 2 beside it.
#[test]
fn the_flat_parser_takes_every_flag_anywhere_and_help_waits() {
    let table = Table::new("flat");
    table.check_all(
        &[
            &[],
            &["--help"],
            &["-h"],
            &["--help", "plan"],
            &["plan", "--help"],
            &["plan", "-h"],
            &["graph", "--help"],
            &["clusters", "--help"],
            &["status", "--help"],
            &["quickstart", "--help"],
            &["status", "--help", "--batch"],
            &["graph", "--help", "--warn-threshold", "3"],
            &["--help=foo"],
            &["plan", "--help=foo"],
            &["--batch=foo"],
            &["plan", "--help", "--batch=foo"],
            &["-h=foo"],
            &["--batch", "plan", "--help"],
            &["--warn-threshold", "3", "plan", "--help"],
            &["--format", "json", "status", "--help"],
            &["--repo", "o/r", "--help"],
            &["--gh-cmd=gh", "--help"],
            &["quickstart", "--gh-cmd", "x", "--help"],
            &["quickstart", "--batch", "--help"],
            &["status", "--prs", "1", "--help"],
            &["plan", "--help", "--conflict-detector", "merge-tree"],
        ],
        Printed::Help,
    );
    table.check_all(
        &[
            &["plan", "--help", "--gh-cmd"],
            &["plan", "--gh-cmd"],
            &["plan", "--help", "--freshness-max-behind", "-1"],
            &["plan", "--help", "--freshness-max-behind", "1.5"],
            &["plan", "--help", "--freshness-max-behind", "3x"],
            &["graph", "--help", "--format", "JSON"],
            &["plan", "--help", "--format", "nope"],
        ],
        Printed::Refused,
    );
    table.check(&["quickstart"], Printed::Quickstart);
    table.check(&["quickstart", "--gh-cmd", ""], Printed::Quickstart);
}

/// An explicitly empty value exits 2 beside help for every flag but
/// `--gh-cmd`, typed, choices and string flags alike, in both
/// spellings. The other edition splits string flags from typed ones;
/// `--gh-cmd` alone keeping an empty value is this parser's rule, and
/// the string flags the table doesn't list follow it too.
#[test]
fn empty_values_refuse_beside_help_except_for_gh_cmd_alone() {
    let table = Table::new("empty");
    table.check_all(
        &[
            &["plan", "--help", "--gh-cmd", ""],
            &["plan", "--help", "--gh-cmd="],
            &["--help", "--gh-cmd", ""],
            &["--help", "--gh-cmd="],
            &["--gh-cmd", "", "--help"],
            &["quickstart", "--help", "--gh-cmd", ""],
        ],
        Printed::Help,
    );
    // The flags the guide names, in the positions it names them.
    let named: &[(&[&str], &str)] = &[
        (&["plan"], "--freshness-max-behind"),
        (&["plan"], "--outage-min-prs"),
        (&["status"], "--warn-threshold"),
        (&["graph"], "--format"),
        (&["plan"], "--format"),
        (&["clusters"], "--format"),
        (&["status"], "--format"),
        (&["plan"], "--conflict-detector"),
        (&["plan"], "--priority-source"),
        (&["plan"], "--repo"),
        (&["plan"], "--net-wrapper"),
        (&["plan"], "--gate-check"),
        // String flags the table leaves to the rule.
        (&["plan"], "--prs"),
        (&["plan"], "--base"),
        (&["plan"], "--git-dir"),
        (&["plan"], "--remote"),
        (&["plan"], "--fixture"),
        (&["plan"], "--landing-context"),
        (&["plan"], "--flaky-signatures"),
        (&["plan"], "--priority-cmd"),
        (&["plan"], "--priority-label-pattern"),
        (&["plan"], "--archive-dir"),
    ];
    for (command, flag) in named {
        let inline = format!("{flag}=");
        for tail in [vec![*flag, ""], vec![inline.as_str()]] {
            let mut args = command.to_vec();
            args.push("--help");
            args.extend(tail);
            let (output, _) = table.check(&args, Printed::Refused);
            assert!(
                stderr(&output).contains(&format!("{flag} requires a value")),
                "{args:?}: {}",
                stderr(&output)
            );
        }
    }
}

/// A flag-shaped next word isn't a missing value, values no type or
/// choices govern validate only on a real run, and a live plan shows
/// what the fake actually received.
#[test]
fn a_flag_shaped_word_is_a_value_and_a_live_plan_shows_it() {
    let table = Table::new("flag-shaped");
    table.check_all(
        &[
            &["--help", "--gh-cmd", "--bogus"],
            &["plan", "--help", "--gh-cmd", "--bogus"],
            &["plan", "--help", "--gh-cmd", "--help"],
            &["plan", "--help", "--gh-cmd", "--version"],
            &["plan", "--gh-cmd=--help", "--help"],
            &["plan", "--gh-cmd=--version", "--help"],
            &["plan", "--help", "--prs", "x"],
            &["plan", "--help", "--prs=0"],
            &["plan", "--help", "--prs", "-1"],
        ],
        Printed::Help,
    );
    let (output, _) = table.check(&["plan", "--format", "--help"], Printed::Refused);
    assert!(
        stderr(&output).contains("unsupported --format"),
        "{}",
        stderr(&output)
    );
    table.check_all(
        &[
            &["plan", "--help", "--format", "--bogus"],
            &["graph", "--format", "--help"],
            &["plan", "--help", "--gate-check", " "],
        ],
        Printed::Refused,
    );

    // The repo really is `--help`, and the recorder says so.
    let (output, recorded) = table.sb.run(&["plan", "--repo", "--help"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("Repository: --help"),
        "{}",
        stdout(&output)
    );
    assert!(
        recorded.contains("fakebin/gh pr list --repo --help --state open"),
        "{recorded}"
    );
    // An executable literally named `--help` received the `pr list`.
    let (output, recorded) = table
        .sb
        .run(&["plan", "--gh-cmd", "--help", "--repo", "o/r"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        recorded.contains("fakebin/--help pr list --repo o/r --state open"),
        "{recorded}"
    );
    // No nonempty entry held `--version`, so that one refuses by name
    // before anything spawns.
    let (output, recorded) = table
        .sb
        .run(&["plan", "--gh-cmd", "--version", "--repo", "o/r"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("--version isn't in a nonempty PATH entry"),
        "{}",
        stderr(&output)
    );
    assert!(recorded.is_empty(), "{recorded}");

    // `--prs` and a whitespace gate check validate on a real run, and
    // an empty `--gh-cmd` refuses at the first call rather than while
    // parsing. A fixture plan with the same empty flag runs, because
    // nothing calls gh.
    for args in [
        &["plan", "--prs", "x", "--repo", "o/r"][..],
        &["plan", "--prs", "0", "--repo", "o/r"],
        &["plan", "--gate-check", " ", "--repo", "o/r"],
        &["plan", "--repo", "o/r", "--gh-cmd", ""],
    ] {
        let (output, recorded) = table.sb.run(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&output)
        );
        assert!(recorded.is_empty(), "{args:?}: {recorded}");
    }
    let (demo, _) = table.sb.run(&["quickstart", "--emit-demo"]);
    let fixture = table.sb.dir.join("demo.yaml");
    std::fs::write(&fixture, stdout(&demo)).unwrap();
    let fixture = fixture.display().to_string();
    let (output, recorded) = table
        .sb
        .run(&["plan", "--fixture", &fixture, "--gh-cmd", ""]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(recorded.is_empty(), "{recorded}");
}
