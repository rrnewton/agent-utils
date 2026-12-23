//! `dirsize`: total bytes and newest and oldest modification times per subtree.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// Total bytes and newest and oldest modification times per subtree: is this cache live
/// or abandoned, and how large is it? Symlinks are not followed, hard links count once
/// per subtree, directories contribute no bytes or times, and unreadable entries are
/// named and mark the row incomplete.
///
/// There's no configuration and no project to find, so nothing is discovered by
/// walking up from the current directory: the paths on the command line are the whole
/// request, relative to where you're standing, and the walk only reads directory
/// entries and metadata. Exit status 0 means every row is complete, 1 means the rows
/// were printed and at least one is incomplete, and 2 means the command line itself
/// was wrong.
///
/// Examples:
///   dirsize ~/.cache ~/build
///   dirsize --children 1 ~/scratch
///   dirsize --json --threads 4 /srv/a /srv/b
///   dirsize quickstart
#[derive(Parser)]
#[command(
    name = "dirsize",
    version = build_stamp::version_text(env!("CARGO_PKG_VERSION"), option_env!("DIRSIZE_BUILD_COMMIT"), option_env!("DIRSIZE_BUILD_DIRTY")),
    verbatim_doc_comment,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    scan: Scan,
}

#[derive(Args)]
struct Scan {
    /// Print one JSON array, one object per requested path, in request order, and
    /// nothing else on stdout. Times are `{"epoch_seconds", "nanoseconds", "iso8601"}`
    /// or null; errors name each unreadable entry and `incomplete` is true, so an
    /// incomplete scan stays rows at exit status 1; `--children` nests a `children`
    /// array of objects of the same shape. A usage error prints one
    /// `dirsize-error/v1` document instead, with the words still on stderr. The guides
    /// themselves stay text and can't take the flag, so `quickstart --json` is that error
    /// document, while `--help` and `--version` stay text beside it. Default: text rows.
    #[arg(long)]
    json: bool,
    /// Worker threads per subtree, 1 to 256. Default: the available parallelism. The
    /// result is identical for every thread count.
    #[arg(long, value_name = "N")]
    threads: Option<usize>,
    /// Also report each directory's immediate children (directories, files, symlinks
    /// and others, sorted by path), recursing DEPTH levels, 0 to 16. 0, the default,
    /// reports only the requested paths, exactly as without the flag. 1 is one row per
    /// entry of a scratch root. A child row is the full row for that child alone, so
    /// hard links deduplicate within each child and the parent row stays authoritative:
    /// child bytes can sum to more than the parent. Text indents child rows under
    /// their parent; JSON nests them in a `children` array (present, possibly empty,
    /// on an expanded directory; absent otherwise). Each level costs up to one more
    /// pass over the tree.
    #[arg(long, value_name = "DEPTH", default_value_t = 0)]
    children: usize,
    /// Subtrees to report, in order. A file or symlink reports itself. A directory
    /// literally named `quickstart`, `userguide` or `help` needs a path such as
    /// `./help` when it stands first, since those words are commands only there;
    /// after a flag or another path they're paths already. A path that begins with
    /// `-` goes after `--`.
    #[arg(value_name = "PATH", required = false)]
    paths: Vec<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the getting-started guide.
    Quickstart,
    /// Print the complete user guide.
    Userguide,
}

/// Print to standard output; a reader that went away (`| head`) is not an error.
macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    match cli.command {
        Some(Command::Quickstart) => {
            let _ = std::io::stdout().write_all(include_str!("embedded_quickstart.md").as_bytes());
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Userguide) => {
            let _ = std::io::stdout().write_all(include_str!("embedded_userguide.md").as_bytes());
            Ok(ExitCode::SUCCESS)
        }
        None => {
            if cli.scan.paths.is_empty() {
                return Err(
                    "give one or more PATHs, or `quickstart` / `userguide` (see --help)".to_owned(),
                );
            }
            let threads = match cli.scan.threads {
                Some(n @ 1..=256) => n,
                Some(n) => return Err(format!("--threads {n}: give 1 to 256")),
                None => std::thread::available_parallelism()
                    .map(|n| n.get().min(256))
                    .unwrap_or(4),
            };
            if cli.scan.children > dirsize::MAX_CHILDREN_DEPTH {
                return Err(format!(
                    "--children {}: give 0 to {}",
                    cli.scan.children,
                    dirsize::MAX_CHILDREN_DEPTH
                ));
            }
            let reports: Vec<_> = cli
                .scan
                .paths
                .iter()
                .map(|path| dirsize::scan_with_children(path, threads, cli.scan.children))
                .collect();
            if cli.scan.json {
                say!(
                    "{}",
                    serde_json::to_string_pretty(&reports).map_err(|e| e.to_string())?
                );
            } else {
                for r in &reports {
                    print_report(r, 0);
                }
            }
            Ok(if reports.iter().any(any_incomplete) {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            })
        }
    }
}

/// One text row, its named errors, then its child rows indented two spaces per level.
fn print_report(r: &dirsize::Report, depth: usize) {
    let indent = "  ".repeat(depth);
    let time = |t: &Option<dirsize::Mtime>| match t {
        Some(t) => format!("{} (epoch {})", t.iso8601, t.epoch_seconds),
        None => "none".to_owned(),
    };
    say!(
        "{indent}{}: {} bytes, newest {}, oldest {}, files {}, symlinks {}, dirs {}, others {}, duplicate hardlinks {}{}",
        r.path,
        r.bytes,
        time(&r.newest_mtime),
        time(&r.oldest_mtime),
        r.files,
        r.symlinks,
        r.dirs,
        r.others,
        r.duplicate_hardlinks,
        if r.incomplete { ", INCOMPLETE" } else { "" }
    );
    for e in &r.errors {
        say!("{indent}  error: {}: {}", e.path, e.error);
    }
    for child in r.children.iter().flatten() {
        print_report(child, depth + 1);
    }
}

/// Incomplete anywhere in the row or its children makes the exit status 1, even if a
/// child changed between the parent walk and its own scan.
fn any_incomplete(r: &dirsize::Report) -> bool {
    r.incomplete || r.children.iter().flatten().any(any_incomplete)
}

/// One usage error as the document a `--json` caller asked for.
///
/// The scan isn't a named command, so `command` is null for it and names a guide only
/// when a broken line did. The rows themselves gain no wrapper and no schema field:
/// callers already read the bare array, and this document is the new surface, so it's
/// the one that carries a version.
fn print_error_document(command: Option<&str>, error: &str, exit_code: u8) {
    let document = serde_json::json!({
        "schema": "dirsize-error/v1",
        "command": command,
        "error": error,
        "exit_code": exit_code,
    });
    say!(
        "{}",
        serde_json::to_string_pretty(&document).expect("a document of strings serializes")
    );
}

/// Whether argv asks for JSON, for an error the parser raises itself.
///
/// Only the exact `--json` counts, and the scan stops at `--`, after which the same
/// word is a path. `--json=true` is a usage error like any other and doesn't turn
/// that line into JSON. The arguments stay `OsString`s throughout, because
/// `std::env::args` panics on a path that isn't UTF-8, and such a path scans fine.
fn json_requested(argv: &[OsString]) -> bool {
    argv.iter()
        .take_while(|arg| arg.to_str() != Some("--"))
        .any(|arg| arg.to_str() == Some("--json"))
}

/// The command a broken line names, or none when it names the scan.
///
/// A guide name is a command only as the very first word, because
/// `args_conflicts_with_subcommands` stops clap looking for a subcommand once any
/// argument has parsed. `--json quickstart` therefore scans a path called
/// `quickstart`, while `quickstart --json` asks the guide for a flag it doesn't
/// have, and only the second line blames the guide.
fn command_in_argv(argv: &[OsString]) -> Option<&'static str> {
    match argv.first().and_then(|arg| arg.to_str()) {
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
            print_error_document(command_in_argv(&argv), error.to_string().trim(), 2);
            let _ = error.print();
            return ExitCode::from(2);
        }
        Err(error) => error.exit(),
    };
    // A parsed --json is always the scan: after a guide it doesn't parse at all.
    let json = cli.scan.json;
    match run(cli) {
        Ok(code) => code,
        Err(error) => {
            if json {
                print_error_document(None, &error, 2);
            }
            eprintln!("dirsize: {error}");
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
        assert!(json_requested(&argv(&["--json", "/srv"])));
        assert!(json_requested(&argv(&["/srv", "--json"])));
        assert!(json_requested(&argv(&["--threads", "4", "--json"])));
        assert!(!json_requested(&argv(&["/srv"])));
        assert!(!json_requested(&argv(&["--", "--json"])));
        assert!(!json_requested(&argv(&["--json=true", "/srv"])));
        assert!(!json_requested(&argv(&["--jso", "/srv"])));
        // A path that isn't UTF-8 is ordinary here rather than a panic.
        let mut words = argv(&["--json"]);
        words.push(OsString::from_vec(vec![0xff, 0xfe]));
        assert!(json_requested(&words));
        assert_eq!(command_in_argv(&words), None);
    }

    #[test]
    fn a_guide_is_a_command_only_as_the_first_word() {
        assert_eq!(
            command_in_argv(&argv(&["quickstart", "--json"])),
            Some("quickstart")
        );
        assert_eq!(
            command_in_argv(&argv(&["userguide", "--json"])),
            Some("userguide")
        );
        assert_eq!(
            command_in_argv(&argv(&["help", "quickstart"])),
            Some("help")
        );
        // After any argument the same words are paths, which is how clap read them.
        assert_eq!(command_in_argv(&argv(&["--json", "quickstart"])), None);
        assert_eq!(command_in_argv(&argv(&["--threads", "4", "help"])), None);
        assert_eq!(command_in_argv(&argv(&["/srv", "quickstart"])), None);
        assert_eq!(command_in_argv(&argv(&["--", "quickstart"])), None);
        assert_eq!(command_in_argv(&argv(&[])), None);
    }
}
