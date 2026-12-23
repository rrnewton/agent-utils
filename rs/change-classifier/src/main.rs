//! `change-classify`: classify a change's paths against a test-footprint policy.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use change_classifier::{
    changed_paths, check_vectors, classify, classify_known, glob_match, parse_known_nodes, Policy,
    VECTORS,
};
use clap::{Parser, Subcommand};

/// Classify a change's paths against a test-footprint policy (version 2): `skip` (every path
/// inert), `selective` (the selected nodes) or `full`, with the components touched and each
/// path's class.
///
/// There's no project to find. The policy file isn't named by any marker a walk up from the
/// current directory could trust, so `--policy` always names it, and `--repo` says where Git
/// runs. The tool only reads — a policy, a node list, standard input and `git diff` — so
/// there's no dry run, and three working commands beside the guides don't need an `adv` tier
/// to hide behind. It advises on test selection; nothing here lands or runs anything.
///
/// Exit status 0 is a verdict, a glob that matched or vectors that passed, since every
/// verdict is a successful answer. Status 1 is the other half of a `glob` or `check-vectors`
/// report, 2 means the command line or an input was wrong (an unreadable or malformed file, a
/// Git failure), and 3, from `classify` alone, means a matched rule named a node the known
/// list lacks.
///
/// Examples:
///   change-classify classify --policy ci/test-footprints.json --base origin/main
///   git diff --name-only A B | change-classify --json classify --policy P --paths -
///   change-classify glob 'docs/**' docs/a/b.md
///   change-classify check-vectors
///   change-classify quickstart
#[derive(Parser)]
#[command(name = "change-classify", version = build_stamp::version_text(env!("CARGO_PKG_VERSION"), option_env!("CHANGE_CLASSIFIER_BUILD_COMMIT"), option_env!("CHANGE_CLASSIFIER_BUILD_DIRTY")), verbatim_doc_comment)]
struct Cli {
    /// Print the report as one JSON document on standard output, and nothing else there.
    /// It stands before or after the command. `classify` keeps its established shape — the
    /// classification object itself, or `{"refused": "unknown-nodes", "unknown_nodes":
    /// [{"node", "rule"}, ...]}` at exit status 3 — while `glob` prints a
    /// `change-classify-glob/v1` document and `check-vectors` a
    /// `change-classify-vectors-check/v1` one, both at the status their report earns. An
    /// exit status 2 failure prints one `change-classify-error/v1` document instead,
    /// whether the parser refused the line or an input did, with the words still on standard
    /// error. The guides are text and refuse the flag, and `--help` and `--version` stay text
    /// beside it. Default: text.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Classify a change: the paths `--head` changes since its merge base with `--base`, or an
    /// explicit list.
    ///
    /// Exit status 0 carries any verdict, `full` for an empty list included, because the
    /// verdict is the answer. Status 2 means the line or an input was wrong — `--head` or
    /// `--repo` without `--base`, `-` beside other paths, an unreadable policy or node list,
    /// a Git failure — and 3 means a matched rule named an unknown node, with nothing
    /// classified and the selection never trimmed.
    ///
    /// Examples:
    ///   change-classify classify --policy ci/test-footprints.json --base origin/main
    ///   git diff --name-only A B | change-classify classify --policy P --paths - --json
    ///   change-classify classify --policy P --base origin/main --known-nodes nodes.txt
    #[command(verbatim_doc_comment)]
    Classify {
        /// Policy file (a resolved footprint file, `version` 2). Required: nothing is
        /// discovered.
        #[arg(long, value_name = "FILE")]
        policy: PathBuf,
        /// Base of the change: paths are those `--head` changed since its merge base with it
        /// (renames count at both ends). Give this or `--paths`.
        #[arg(long, value_name = "REV", conflicts_with = "paths")]
        base: Option<String>,
        /// Head of the change, with `--base` only. Default: HEAD.
        #[arg(long, value_name = "REV")]
        head: Option<String>,
        /// Repository to diff in, with `--base` only. Default: the current directory (`.`).
        #[arg(long, value_name = "DIR")]
        repo: Option<PathBuf>,
        /// Changed paths, instead of `--base`. `-` reads them from standard input, one per
        /// line, and must stand alone (a `git diff --name-status` listing is accepted too).
        #[arg(long, value_name = "PATH", num_args = 1..)]
        paths: Vec<String>,
        /// Known node names: refuse (exit status 3) when a matched rule names a node outside
        /// this list, naming each node and the rule, instead of classifying. FILE is a JSON
        /// array of strings or one node per line (blank lines and `#` comments skipped). Every
        /// matched rule is checked, whatever the verdict. Default: no check.
        #[arg(long, value_name = "FILE")]
        known_nodes: Option<PathBuf>,
    },
    /// Whether PATH matches glob PATTERN, which matches the whole path and never a suffix.
    ///
    /// The text form prints nothing, because the exit status is the report: 0 when it
    /// matches, 1 when it doesn't. `--json` prints a `change-classify-glob/v1` document
    /// naming the pattern, the path and `match`, at the same status either way, and 2 means
    /// the line itself was wrong.
    Glob {
        /// Glob (`**`, `*`, `?`, literal characters).
        pattern: String,
        /// Path, `/`-separated.
        path: String,
    },
    /// Check golden vectors (the shared contract for glob and rule-order semantics) against
    /// this build.
    ///
    /// Exit status 0 means every case passed and 1 names each failing one, in text or in the
    /// `change-classify-vectors-check/v1` document's `failures`, since the failures are what
    /// the caller ran it for. Status 2 means the file couldn't be read or isn't vectors.
    CheckVectors {
        /// Vectors file; default: the vectors this build ships.
        #[arg(value_name = "FILE")]
        file: Option<PathBuf>,
    },
    /// Print the getting-started guide.
    Quickstart,
    /// Print the complete user guide.
    Userguide,
}

impl Command {
    /// The command's name on the command line.
    fn name(&self) -> &'static str {
        match self {
            Self::Classify { .. } => "classify",
            Self::Glob { .. } => "glob",
            Self::CheckVectors { .. } => "check-vectors",
            Self::Quickstart => "quickstart",
            Self::Userguide => "userguide",
        }
    }
}

/// Whether a `classify` line says one thing, judged before any input is read.
///
/// `--head` and `--repo` used to carry defaults, which meant a line that named
/// either beside `--paths` classified happily while dropping the request, and
/// `-` beside another path quietly classified a path called `-` instead of
/// reading standard input. A verdict somebody selects tests from shouldn't
/// come from half a command line, so both refuse, and an explicit `--head HEAD`
/// refuses too: the flag's presence is the request, not its value.
fn check_classify_line(
    has_base: bool,
    has_head: bool,
    has_repo: bool,
    paths: &[String],
) -> Result<(), String> {
    if !has_base && (has_head || has_repo) {
        let named: Vec<&str> = [("--head", has_head), ("--repo", has_repo)]
            .into_iter()
            .filter_map(|(flag, present)| present.then_some(flag))
            .collect();
        return Err(format!(
            "{} go{} with --base REV",
            named.join(" and "),
            if named.len() == 1 { "es" } else { "" }
        ));
    }
    if !has_base && paths.is_empty() {
        return Err("give --base REV or --paths PATH...".to_owned());
    }
    if paths.len() > 1 && paths.iter().any(|path| path == "-") {
        return Err(
            "--paths - reads standard input and must stand alone, not beside other paths"
                .to_owned(),
        );
    }
    Ok(())
}

/// Print to standard output; a reader that went away (`| head`) is not an error.
macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let json = cli.json;
    let name = cli.command.name();
    match cli.command {
        Command::Classify {
            policy,
            base,
            head,
            repo,
            paths,
            known_nodes,
        } => {
            check_classify_line(base.is_some(), head.is_some(), repo.is_some(), &paths)?;
            let policy = Policy::load(&policy)?;
            let known = match &known_nodes {
                Some(file) => Some(
                    std::fs::read_to_string(file)
                        .map_err(|error| format!("cannot read {}: {error}", file.display()))
                        .and_then(|text| parse_known_nodes(&text))
                        .map_err(|error| format!("{}: {error}", file.display()))?,
                ),
                None => None,
            };
            let paths = match (base, paths.as_slice()) {
                (Some(base), _) => changed_paths(
                    &repo.unwrap_or_else(|| PathBuf::from(".")),
                    &base,
                    head.as_deref().unwrap_or("HEAD"),
                )?,
                (None, [dash]) if dash == "-" => {
                    let mut text = String::new();
                    std::io::stdin()
                        .read_to_string(&mut text)
                        .map_err(|error| format!("cannot read standard input: {error}"))?;
                    change_classifier::parse_name_status(&text)
                }
                // check_classify_line has already refused an empty list and a `-`
                // beside other paths, so what remains is the list itself.
                (None, list) => list.to_vec(),
            };
            let result = match &known {
                None => classify(&policy, &paths),
                Some(known) => match classify_known(&policy, &paths, known) {
                    Ok(result) => result,
                    Err(refusal) => {
                        if json {
                            let doc = serde_json::json!({
                                "refused": "unknown-nodes",
                                "unknown_nodes": refusal.unknown_nodes,
                            });
                            say!(
                                "{}",
                                serde_json::to_string_pretty(&doc)
                                    .map_err(|error| error.to_string())?
                            );
                        }
                        eprintln!("change-classify: {refusal}");
                        return Ok(ExitCode::from(3));
                    }
                },
            };
            if json {
                say!(
                    "{}",
                    serde_json::to_string_pretty(&result).map_err(|error| error.to_string())?
                );
            } else {
                say!("{}", result.verdict.as_str());
                if !result.components.is_empty() {
                    let components: Vec<&str> =
                        result.components.iter().map(String::as_str).collect();
                    say!("components: {}", components.join(", "));
                }
                if !result.nodes.is_empty() {
                    let nodes: Vec<&str> = result.nodes.iter().map(String::as_str).collect();
                    say!("nodes: {}", nodes.join(" "));
                }
                for reason in &result.reasons {
                    say!("  {reason}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Glob { pattern, path } => {
            let matched = glob_match(&pattern, &path);
            if json {
                // A glob that didn't match is a report at 1, not an error envelope:
                // the caller asked a yes-or-no question and this is the no.
                let doc = serde_json::json!({
                    "schema": "change-classify-glob/v1",
                    "pattern": pattern,
                    "path": path,
                    "match": matched,
                });
                say!(
                    "{}",
                    serde_json::to_string_pretty(&doc).map_err(|error| error.to_string())?
                );
            }
            Ok(if matched {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        Command::CheckVectors { file } => {
            let text = match &file {
                Some(path) => std::fs::read_to_string(path)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?,
                None => VECTORS.to_owned(),
            };
            let (checked, failures) = check_vectors(&text)?;
            if json {
                let doc = serde_json::json!({
                    "schema": "change-classify-vectors-check/v1",
                    "checked": checked,
                    "failed": failures.len(),
                    "failures": failures
                        .iter()
                        .map(|failure| serde_json::json!({
                            "case": failure.case,
                            "detail": failure.detail,
                        }))
                        .collect::<Vec<_>>(),
                });
                say!(
                    "{}",
                    serde_json::to_string_pretty(&doc).map_err(|error| error.to_string())?
                );
            } else {
                for failure in &failures {
                    say!("FAIL {}: {}", failure.case, failure.detail);
                }
                say!("{checked} case(s), {} failed", failures.len());
            }
            Ok(if failures.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        Command::Quickstart | Command::Userguide if json => Err(format!(
            "{name} prints a text guide and doesn't take --json"
        )),
        Command::Quickstart => {
            let _ = std::io::stdout().write_all(include_str!("embedded_quickstart.md").as_bytes());
            Ok(ExitCode::SUCCESS)
        }
        Command::Userguide => {
            let _ = std::io::stdout().write_all(include_str!("embedded_userguide.md").as_bytes());
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// One exit-status-2 failure as the document a `--json` caller asked for.
///
/// Only this document and the two new reports carry a schema. The classification
/// and the unknown-node refusal keep the exact shapes consumers already read,
/// and a report that earns 1 or 3 isn't wrapped in an envelope, because the
/// findings are the point of running it.
fn print_error_document(command: Option<&str>, error: &str) {
    let document = serde_json::json!({
        "schema": "change-classify-error/v1",
        "command": command,
        "error": error,
        "exit_code": 2,
    });
    say!(
        "{}",
        serde_json::to_string_pretty(&document).expect("a document of strings serializes")
    );
}

/// Whether argv asks for JSON, for an error the parser raises itself.
///
/// Only the exact `--json` counts, and the scan stops at `--`, after which the
/// same word is a glob pattern, a path or a file name. `--json=true` is a usage
/// error like any other and doesn't turn that line into JSON. The arguments stay
/// `OsString`s throughout, because `std::env::args` panics on a policy or
/// repository path that isn't UTF-8, and such a path is ordinary.
fn json_requested(argv: &[OsString]) -> bool {
    argv.iter()
        .take_while(|arg| arg.to_str() != Some("--"))
        .any(|arg| arg.to_str() == Some("--json"))
}

/// The command a broken line names, or none when it doesn't name one.
///
/// `--json` is the only word that can stand before the command and still leave
/// a line to judge, since help and version answer for themselves, so leading
/// copies of it are skipped and the next word decides. Anything else first — an
/// unknown flag, a misspelled command, nothing at all — blames no command
/// rather than guessing at one further down the line.
fn command_in_argv(argv: &[OsString]) -> Option<&'static str> {
    let first = argv
        .iter()
        .find(|arg| arg.to_str() != Some("--json"))
        .and_then(|arg| arg.to_str());
    match first {
        Some("classify") => Some("classify"),
        Some("glob") => Some("glob"),
        Some("check-vectors") => Some("check-vectors"),
        Some("quickstart") => Some("quickstart"),
        Some("userguide") => Some("userguide"),
        Some("help") => Some("help"),
        _ => None,
    }
}

fn main() -> ExitCode {
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // Clap's help and version go to stdout at exit status 0 and stay text even
        // beside --json, because neither is a report. Everything clap sends to
        // stderr is a usage error at 2, and a --json caller gets the document on
        // stdout beside clap's own words, suggestions included, on stderr.
        Err(error) if error.use_stderr() && json_requested(&argv) => {
            print_error_document(command_in_argv(&argv), error.to_string().trim());
            let _ = error.print();
            return ExitCode::from(2);
        }
        Err(error) => error.exit(),
    };
    let (json, name) = (cli.json, cli.command.name());
    match run(cli) {
        Ok(code) => code,
        Err(error) => {
            if json {
                print_error_document(Some(name), &error);
            }
            eprintln!("change-classify: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn argv(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn only_an_exact_json_before_the_separator_counts() {
        assert!(json_requested(&argv(&["--json", "glob", "a", "b"])));
        assert!(json_requested(&argv(&["glob", "a", "b", "--json"])));
        assert!(json_requested(&argv(&[
            "classify", "--paths", "-", "--json"
        ])));
        assert!(!json_requested(&argv(&["glob", "a", "b"])));
        // After the separator the word is a pattern, a path or a file name.
        assert!(!json_requested(&argv(&["glob", "--", "--json", "x"])));
        assert!(!json_requested(&argv(&["check-vectors", "--", "--json"])));
        assert!(!json_requested(&argv(&["--json=true", "glob", "a", "b"])));
        assert!(!json_requested(&argv(&["--jso", "glob"])));
        // A path that isn't UTF-8 is ordinary here rather than a panic.
        let mut words = argv(&["--json", "classify", "--policy"]);
        words.push(OsString::from_vec(vec![0xff, 0xfe]));
        assert!(json_requested(&words));
        assert_eq!(command_in_argv(&words), Some("classify"));
    }

    #[test]
    fn json_may_stand_before_the_command_and_nothing_else_may() {
        for (words, want) in [
            (vec!["classify", "--bogus"], Some("classify")),
            (vec!["--json", "classify", "--bogus"], Some("classify")),
            (vec!["--json", "--json", "glob"], Some("glob")),
            (vec!["check-vectors", "--json"], Some("check-vectors")),
            (vec!["--json", "quickstart"], Some("quickstart")),
            (vec!["userguide"], Some("userguide")),
            (vec!["help", "classify"], Some("help")),
            // A line clap refuses before any command blames none of them.
            (vec!["--bogus", "classify"], None),
            (vec!["--json", "--bogus", "classify"], None),
            (vec!["clasify", "--json"], None),
            (vec!["--", "glob"], None),
            (vec!["--json"], None),
            (vec![], None),
        ] {
            assert_eq!(command_in_argv(&argv(&words)), want, "{words:?}");
        }
    }

    #[test]
    fn a_classify_line_that_says_two_things_refuses() {
        let paths = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert!(check_classify_line(true, true, true, &[]).is_ok());
        assert!(check_classify_line(true, false, false, &[]).is_ok());
        assert!(check_classify_line(false, false, false, &paths(&["a", "b"])).is_ok());
        assert!(check_classify_line(false, false, false, &paths(&["-"])).is_ok());
        for (line, needle) in [
            (
                check_classify_line(false, true, false, &paths(&["a"])),
                "--head goes with --base",
            ),
            (
                check_classify_line(false, false, true, &paths(&["a"])),
                "--repo goes with --base",
            ),
            (
                check_classify_line(false, true, true, &paths(&["a"])),
                "--head and --repo go with --base",
            ),
            (
                check_classify_line(false, true, false, &[]),
                "--head goes with --base",
            ),
            (
                check_classify_line(false, false, false, &[]),
                "give --base REV or --paths",
            ),
            (
                check_classify_line(false, false, false, &paths(&["-", "a"])),
                "must stand alone",
            ),
            (
                check_classify_line(false, false, false, &paths(&["a", "-"])),
                "must stand alone",
            ),
            (
                check_classify_line(false, false, false, &paths(&["-", "-"])),
                "must stand alone",
            ),
        ] {
            let error = line.expect_err("a contradictory line must refuse");
            assert!(error.contains(needle), "{error} lacks {needle}");
        }
    }
}
