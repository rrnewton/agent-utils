//! `dirsize`: total bytes and newest and oldest modification times per subtree.

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// Total bytes and newest and oldest modification times per subtree: is this cache live
/// or abandoned, and how large is it? Symlinks are not followed, hard links count once
/// per subtree, directories contribute no bytes or times, and unreadable entries are
/// named and mark the row incomplete (exit status 1).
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
    /// Print one JSON array, one object per requested path, in request order. Times are
    /// `{"epoch_seconds", "nanoseconds", "iso8601"}` or null; errors name each
    /// unreadable entry and `incomplete` is true; `--children` nests a `children`
    /// array of objects of the same shape. Default: text rows.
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
    /// literally named `quickstart` or `userguide` needs a path such as `./quickstart`.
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

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("dirsize: {error}");
            ExitCode::from(2)
        }
    }
}
