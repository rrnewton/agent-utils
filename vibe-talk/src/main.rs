//! `vibe-talk` server entry point.

use std::future::IntoFuture;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use vibe_talk::agent_backend::NoAgentBackend;
use vibe_talk::chat::ChatClient;
use vibe_talk::config::{Config, ReadAloudBackend};
use vibe_talk::discord::fake::FakeDiscord;
use vibe_talk::elevenlabs::http::HttpElevenLabsClient;
use vibe_talk::elevenlabs::SignedUrlProvider;
use vibe_talk::probe::{self, ENV_SKIP_STARTUP_PROBE};
use vibe_talk::providers::ChatRouter;
use vibe_talk::retrieval::LexicalRanker;
use vibe_talk::speech::SpeechProvider;
use vibe_talk::state::AppState;
use vibe_talk::store::disabled::DisabledStore;
use vibe_talk::store::sqlite::SqliteStore;
use vibe_talk::store::StateStore;

/// Long enough for ordinary requests to finish, but shorter than an operator's stop timeout.
/// Streaming responses can remain open forever, so graceful shutdown itself must have a bound.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the live poller and the relist wait, at start, for every provider's account to be
/// checked against the message cache's file before their first read (`#502
/// cache-serve-coverage`). A provider answers in a second or two; one that does not answer is
/// asked again with a growing backoff, and its live feed should not wait for that.
const FIRST_CHECKS_WAIT: Duration = Duration::from_secs(15);

const USAGE: &str = "\
vibe-talk — a chat bridge for a voice agent

USAGE:
    vibe-talk [--config PATH] [--config-overlay PATH]... [--fake-discord] [--skip-startup-probe]
              [--startup-probe-wait SECONDS]
    vibe-talk doctor [--config PATH] [--config-overlay PATH]...
    vibe-talk pair-link [--config PATH] [--config-overlay PATH]... [--base-url URL] [--ttl SECONDS]
    vibe-talk recap [--config PATH] [--hours N | --since WHEN] [--channel NAME]
                     [--include-system] [--json]
    vibe-talk prompts [--hours N | --since WHEN] [--channel NAME] [--json]
    vibe-talk search [TERM...] [--any] [--mine] [--include-system] [--brief]
                     [--channel NAME]
                     [--hours N | --since WHEN | --until WHEN | --range FROM..TO]
                     [--limit N] [--json] [--cache PATH]
    vibe-talk threads [--include-system] [--channel NAME]
                     [--hours N | --since WHEN | --until WHEN
                     | --range FROM..TO] [--limit N] [--json] [--cache PATH]
    vibe-talk thread <long-id|slug|:thread:N> [TERM...] [--any] [--mine]
                     [--include-system] [--brief] [--channel NAME] [--json]
                     [--cache PATH]
    vibe-talk <tool> [--json] [--yes]     one subcommand per MCP tool, generated from the
                                          tool manifest (recent-activity, list-channels,
                                          read-page, post-reply, ...); `vibe-talk <tool>
                                          --help` shows its arguments
    vibe-talk cache-stats PATH
    vibe-talk unknown-terms-report [--days N] [--json] PATH
    vibe-talk understanding-report [--days N] [--day YYYY-MM-DD] [--terms] [--json] STATE_DIR
    vibe-talk wtf-replay run|compare|detect ...
    vibe-talk glossary-history proposals|decide|show|migrate STATE_DIR ...

COMMANDS:
    (none)                run the server
    doctor                check the configuration before the first start: durable storage, a
                          public address for pairing, plain-HTTP exposure, writable channels,
                          live updates and voice. Prints one line per check with its fix and
                          exits 1 while any FAIL remains. Makes no network call. See
                          `vibe-talk doctor --help`
    pair-link             print a one-time link, good for five minutes, that signs a phone in to
                          the server running on this host. Never prints the token. See
                          `vibe-talk pair-link --help`
    recap                 print a window of chat history from the running server, oldest first,
                          grouped by thread, each message tagged DONE or UNREAD (what the owner
                          has marked read), for an agent catching the owner up. This
                          server's own system messages are left out unless you pass
                          --include-system, which shows them tagged SYSTEM. Uses the READ
                          token. See `vibe-talk recap --help`
    prompts               print ONLY the owner's messages over a window, oldest first,
                          from the local message cache (no server, no provider calls).
                          Never filtered, and it takes no --include-system flag, so an
                          owner reply in a system thread always prints.
                          See `vibe-talk prompts --help`
    search [TERM...]      search the local message cache only (no server, no token):
                          whole-message hits holding every term (AND; --any for OR,
                          quoted phrases contiguous), newest first, with channel,
                          thread long id + slug + :thread: short id and ET time;
                          --mine is `prompts` with no terms, --brief one line a hit.
                          Infrastructure threads hide unless you pass
                          --include-system, transcripts stay either way, and --mine
                          is never filtered in any form.
                          See `vibe-talk search --help`
    threads               list threads active in a window from the local cache only
                          (long id, slug, short id, count, last activity in ET),
                          infrastructure only with --include-system.
                          See `vibe-talk threads --help`
    thread <ref>          list or search one thread's messages from the local cache
                          only, by long id, slug, or :thread: short id. A system
                          thread answers a notice until you pass --include-system;
                          a transcript opens either way.
                          See `vibe-talk thread --help`
    search-server \"<q>\"   search through the running server (READ token), as before;
                          kept beside the cache-only `search`. This server's own
                          system messages hide unless you pass --include-system,
                          and agent transcript matches aren't printed either way.
                          See `vibe-talk search-server --help`
    file                  download one file shared in an allowlisted channel through
                          the running server's cached endpoint (READ token), saving
                          it under --output-path and printing the path. See
                          `vibe-talk file --help`
    unknown-terms-report  list the most frequent Discuss unknown terms over the last N days
                          (default 7) from the debug log at PATH (the .jsonl file, its
                          directory, or the state directory). See
                          `vibe-talk unknown-terms-report --help`
    understanding-report  what Daily Discuss understood over N ET days ending on --day
                          (default 7, today), per channel, from the records and lookup log
                          under STATE_DIR: unknown terms with their messages and words,
                          grounded, dangling by reason, recurring, citations, WTF? presses
                          and unanswered definition requests, with series that aren't
                          comparable kept apart and a missing day as no data. --terms names
                          the terms in text; --json is the aggregate export a daily page
                          formats, with no channel, term or message text. Local files only
    wtf-replay            re-run logged WTF lookups, misses first, against a LOCAL test
                          server (loopback only, [summaries] wtf_probe = true), compare
                          two runs' hit rate and lookup time, and measure stale-gloss
                          detection over one report, which is the detector's only caller.
                          See `vibe-talk wtf-replay --help`
    glossary-history      dated glossary meanings in a state directory: what a term
                          meant when, first and latest seen, the redefinitions
                          proposed and not yet decided, the decision that
                          accepts or rejects one with its citations kept, and
                          the migration that puts legacy history where a
                          rollback can't compact it away. Local files only.
                          See `vibe-talk glossary-history --help`
    cache-stats PATH      print, as JSON, what the message cache file at PATH holds and what its
                          storage costs: bytes on disk, per table and index, and per message; and
                          for each channel its messages, replies, text bytes, the span of days
                          held and where its full-history walk stands. Opens the file read-only
                          with the SQLite this binary bundles, so it works beside a running server
                          and where the host's own sqlite3 is too old for the file. Prints channel
                          ids and numbers, never message text

OPTIONS:
    --config PATH         configuration file (default: $VIBE_TALK_CONFIG, else ./vibe-talk.toml)
    --config-overlay PATH a TOML file laid over the configuration file, for settings one host
                          needs and a shared file must not carry (for example its own
                          [summaries.llm]). Repeatable; applied in order. Its tables MERGE into the
                          configuration key by key; a key or an array it sets replaces the base's,
                          so an overlay that writes [[channels]] replaces the whole channel list.
                          [summaries.llm] is replaced WHOLE: an overlay naming it inherits none of
                          the base's keys, a key file included. Also settable as
                          VIBE_TALK_CONFIG_OVERLAY=PATH[:PATH...], applied after the flags. A named
                          overlay must exist.
    --fake-discord        run against an in-memory Discord with seeded messages, for local
                          development
    --skip-startup-probe  do not check at startup that each configured channel is readable.
                          Also settable as VIBE_TALK_SKIP_STARTUP_PROBE=1. The skip is logged
                          loudly, because an unchecked channel surfaces later as an empty result
                          that looks like a bug in this server.
    --startup-probe-wait SECONDS
                          how long, in all, the startup channel probe may wait out the chat
                          provider's rate limits before it gives up and the server exits
                          (default 300; also VIBE_TALK_STARTUP_PROBE_WAIT_SECONDS; 0 gives up at
                          the first rate limit). The server binds and serves first and probes
                          in the background; meanwhile /healthz says `probe pending (rate
                          limited, retry in Ns)` and /readyz answers 503. A rejected token, a
                          missing channel or a missing permission still stops it at once
    --version             print the version and exit
    --help                print this message and exit

Every secret is read from the configuration file or from the environment. See the project README
for the full list and for the threat model.
";

/// The backlog `--fake-discord` seeds into every configured channel.
///
/// Deliberately long-winded and repetitive, because that is the problem this project exists for:
/// a driver returns to a dozen verbose agent messages and cannot skim them. Two cheerful one-liners
/// would make the API's `/digest` and `/messages` routes look like they work when neither had
/// anything to do.
/// Several entries also share vocabulary ("runner", "cache", "token") so that
/// `POST /resolve` is exercised against real competition rather than a single obvious hit.
const SEEDED_BACKLOG: &[(&str, &str)] = &[
    (
        "codex-eng",
        "seeded: starting on the retry-budget work. Branch is codex/retry-budget off integration \
         at 4f21ab0. I'll push as soon as the first commit is coherent.",
    ),
    (
        "codex-eng",
        "seeded: first cut pushed. The budget is per-host rather than per-request, which is the \
         only shape that survives a fan-out; a per-request budget lets N parallel calls each spend \
         the whole allowance. Focused tests pass locally (14 of 14 in the retry module).",
    ),
    (
        "claude-integ",
        "seeded: heads up, the mac runner went offline mid-deploy so the arm64 job never reported. \
         The run shows green at the run level but the job list has one queued job that never \
         started, so that green is not evidence of anything. Re-firing.",
    ),
    (
        "claude-integ",
        "seeded: re-fired. Same runner, same stall. I think the runner pool is down to one mac and \
         it is wedged rather than busy - queue wait is 41 minutes and climbing with nothing \
         executing.",
    ),
    (
        "codex-review",
        "seeded: review of the retry-budget branch. One real finding: the budget is consulted \
         before the jitter is applied, so under contention every caller wakes at the same instant \
         and the budget is spent in one burst. Suggest consulting it after the sleep.",
    ),
    (
        "codex-eng",
        "seeded: good catch, fixed and pushed. Also removed the cache-key rewrite I snuck in - it \
         was unrelated to this branch and it belongs in its own change.",
    ),
    (
        "build-bot",
        "seeded: nightly cache rebuild finished in 22m14s, 3.1 GB written, 0 evictions. Previous \
         night was 24m02s so this is noise, not an improvement.",
    ),
    (
        "build-bot",
        "seeded: WARNING - the token used by the release job expires in 6 days. Rotating it \
         requires the maintainer account; nothing automated can do it.",
    ),
    (
        "claude-integ",
        "seeded: the arm64 job finally reported after the runner was recycled by hand. Green, and \
         this one has a real job list: 11 completed, 0 skipped. Landing the retry-budget branch on \
         that evidence.",
    ),
    (
        "claude-integ",
        "seeded: landed. integration is at 9c07d3e and the tip is green. Branch deleted; the PR is \
         closed as merged rather than closed unmerged, which matters for the changelog script.",
    ),
    (
        "codex-eng",
        "seeded: next up is the cache-key rewrite I pulled out earlier. It is small but it changes \
         a durable format, so it is a sequential change - nobody else should touch the cache \
         version namespace while it is in flight.",
    ),
    (
        "claude-qa",
        "seeded: filed two issues from the overnight sweep. The first is a genuine flake - a test \
         that depends on wall-clock ordering between two spawned processes. The second is not a \
         flake, it is a real ordering bug that only shows up when the machine is loaded, and I \
         would rather we not label it flaky because that is how it gets ignored.",
    ),
    // `#217 markdown-blocks`: the shape of message the page used to draw as literal dashes with
    // the closing lines run together — a paragraph, a list whose items run on to an indented line,
    // a blank line, and two closing paragraphs. The server renders it, so the screenshot walk
    // photographs the server's rendering (`41-message-blocks`). Under the summary threshold below,
    // so the long entry after it is still the only one a summary is written for, and over the
    // page's fold, as such an answer is. The second item is long enough to wrap even at desktop
    // width once its two lines are joined (single newlines are soft, `markdown-tables-render`), so
    // the picture still shows a wrapped line hanging under the item's text.
    (
        "claude-integ",
        "seeded: where the release stands this morning:\n\n\
         - the build is green on both runners\n\
         - the flaky ordering test is quarantined until the loaded-host repro is understood\n  \
         and has an issue filed against it, with both logs\n\
         - docs are updated\n\
         - release notes drafted\n\
         - the tag is not pushed yet\n  because it waits on your review\n\
         - nothing else is open\n\n\n\
         I will push the tag when you say so.\n\nThanks!",
    ),
    // `#237 nested-lists`: numbered steps with their sub-steps indented two spaces, as chat writes
    // them, three levels deep in one place and with two-digit numbers. CommonMark nests only at an
    // item's text — three columns in under `9. `, four under `10. ` — so this was drawn with every
    // sub-step level with the steps, and the second step's own `1.` and `2.` numbered eleven and
    // twelve. Photographed in `46-nested-lists`. Under the summary threshold, and older than the
    // long entry below, which must stay the newest.
    (
        "claude-integ",
        "seeded: steps 9 to 11 of the release checklist, and where each stands:\n\n\
         9. finish the key rewrite\n  - fold in the feature set\n  - version the key\n    \
         - old entries age out within the week\n\
         10. land it behind the flag\n  1. one machine first\n  2. then all four\n\
         11. write the release notes\n  - needs the maintainer's sign-off",
    ),
    // OVER `summaries.threshold_chars`, which is 400 by default, and it is the only entry here
    // that is. Everything above is between 140 and 350 characters, so against this backlog every
    // summary the page asked for came back `below_threshold` and `#49 cached-summaries` could not
    // be exercised locally AT ALL — the seam existed, the endpoint answered, and nothing a
    // developer could see ever produced a summary. It is also the honest case: the message this
    // whole project exists for is the one you cannot skim at the roadside.
    //
    // NOTE that `--fake-discord` fakes DISCORD and not ElevenLabs, so on a machine with no
    // credentials this row now comes back FAILED and red rather than truncated — the extractive
    // summariser that used to answer it offline is gone. To see the summarised state locally,
    // run the `vibe-talk-mock-elevenlabs` binary and point `elevenlabs.api_base` at it; that is
    // what `scripts/run.sh` does for the screenshot scenes.
    (
        "codex-eng",
        "seeded: long one, sorry. The cache-key rewrite is done and I want to write down what \
         changed before I forget it. The key used to be the source path plus the compiler \
         version, which looked complete and was not: two builds of the same file with different \
         feature flags hashed identically, so the second one silently reused the first one's \
         object and the flags did nothing. That is the bug behind the three 'it works on my \
         machine' reports from last month, and it explains why clearing the cache always fixed \
         them. The new key folds in the feature set, the target triple and the optimisation \
         level, and it is versioned, so the moment any of that changes every old entry becomes \
         unreachable at once rather than being served under rules that no longer exist. I did \
         NOT make it a cryptographic hash - it is a change detector, not a defence, and calling \
         it a defence would invite somebody to rely on it as one. The migration is a no-op: old \
         entries are simply never hit again and the retention sweep collects them within the \
         week. One thing I want a second opinion on before this lands: the optimisation level is \
         in the key, which means a debug build and a release build no longer share anything, and \
         on this repository that roughly doubles the cache on disk.",
    ),
];

struct Args {
    config: Option<PathBuf>,
    overlays: Vec<PathBuf>,
    fake_discord: bool,
    skip_startup_probe: bool,
    startup_probe_wait: Option<String>,
}

/// The line `--version` prints (`#2856 visible-vibe-talk-versions`).
fn version_line() -> String {
    format!("vibe-talk {}", env!("CARGO_PKG_VERSION"))
}

fn parse_args() -> anyhow::Result<Option<Args>> {
    let mut args = Args {
        config: None,
        overlays: Vec::new(),
        fake_discord: false,
        skip_startup_probe: false,
        startup_probe_wait: None,
    };
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--version" => {
                println!("{}", version_line());
                return Ok(None);
            }
            "--config" => {
                let value = argv.next().context("--config needs a path")?;
                args.config = Some(PathBuf::from(value));
            }
            "--config-overlay" => {
                let value = argv.next().context("--config-overlay needs a path")?;
                args.overlays.push(PathBuf::from(value));
            }
            "--fake-discord" => args.fake_discord = true,
            "--skip-startup-probe" => args.skip_startup_probe = true,
            "--startup-probe-wait" => {
                let value = argv
                    .next()
                    .context("--startup-probe-wait needs a number of seconds")?;
                args.startup_probe_wait = Some(value);
            }
            other => anyhow::bail!("unrecognized argument {other:?}\n\n{USAGE}"),
        }
    }
    Ok(Some(args))
}

/// Re-key the summaries the previous policy version filed, then sweep every other old version.
/// `#208 persistent-cache`, milestone `summary-keep`.
///
/// Before it, the version hashed the threshold, the reply deadline and the cap as well as the
/// wording, so the rows under `policy_version_v1` of THIS configuration were produced under
/// exactly the wording `policy_version_v2` names: they are moved, not deleted, and the ones that
/// end "…" are marked as cut at that version's cap. Every other old version is then swept as
/// before. On every later start the re-key finds nothing and the sweep finds nothing, so a restart
/// never makes a summary be asked for again. A deploy that also changes the wording names a v1 no
/// row is under, and its rows are swept, which is right.
///
/// `current` is the version this server files under, computed once by the caller.
///
/// One line at INFO with the two counts and nothing else: no key, no id, no text.
async fn keep_summaries_across_the_policy_change(
    store: &dyn StateStore,
    config: &vibe_talk::config::Config,
    summarizer: &dyn vibe_talk::summarize::Summarizer,
    current: &str,
) {
    let previous = vibe_talk::summarize::policy_version_v1_for(&config.summaries, summarizer);
    let cap_then = u32::try_from(vibe_talk::summarize::hard_cap_chars(
        config.summaries.target_chars,
    ))
    .unwrap_or(u32::MAX);
    let rekeyed = match store.rekey_summaries(&previous, current, cap_then).await {
        Ok(moved) => moved,
        // Not configured is not a failure: there is no cache, so there is nothing to keep or
        // sweep.
        Err(vibe_talk::store::StoreError::Unavailable(_)) => return,
        Err(error) => {
            // The sweep below would then delete what could not be moved; skipping it leaves the
            // old rows unreachable until the next start retries, which costs nothing.
            tracing::warn!(
                %error,
                "the cached summaries of the previous policy version could NOT be re-keyed; they \
                 are left in place and the re-key is retried at the next start"
            );
            return;
        }
    };
    // The sweep. Without it a changed policy leaves the old entries on disk forever: unreachable,
    // invisible, and still a copy of other people's text at rest.
    match store.forget_summaries_except(current).await {
        // Every start, zeros included: "re-keyed=0 swept=0" is the evidence that a restart kept
        // every summary it had.
        Ok(swept) => tracing::info!(
            "re-keyed" = rekeyed,
            swept,
            "kept the cached summaries whose wording is unchanged and deleted those produced \
             under an older wording"
        ),
        // A store that IS configured and could not be swept is a real fault and has to be
        // visible at the default RUST_LOG=info, because what it leaves behind is other people's
        // text at rest under a policy that no longer applies.
        Err(vibe_talk::store::StoreError::Unavailable(_)) => {}
        Err(error) => tracing::warn!(
            %error,
            "re-keyed" = rekeyed,
            "the summary cache could NOT be swept; entries produced under an older policy are \
             still on disk"
        ),
    }
}

/// Whether the log is coloured: only for a person at a terminal, and never under `NO_COLOR`.
/// Appended to a file or a journal, the escape codes were two fifths of its bytes and made it
/// harder to search. `#490 storage-io-audit`.
fn log_in_colour(stream: &impl std::io::IsTerminal) -> bool {
    stream.is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    vibe_talk::build_info::note_start();
    let mut argv = std::env::args().skip(1);
    match argv.next().as_deref() {
        Some("doctor") => return doctor(argv),
        Some("status") => {
            let code = vibe_talk::status_cli::run_cli(argv).await?;
            if code != 0 {
                std::process::exit(code);
            }
            return Ok(());
        }
        Some("pair-link") => return pair_link(argv).await,
        Some("recap") => return recap(argv).await,
        Some("prompts") => return prompts(argv),
        Some("search") => return search_cache(argv).await,
        Some("threads") => return threads(argv).await,
        Some("thread") => return thread(argv).await,
        Some("search-server") => return search(argv).await,
        Some("file") => {
            print!(
                "{}",
                vibe_talk::search_cli::run_file(argv.collect::<Vec<_>>()).await?
            );
            return Ok(());
        }
        // `#1338 vibe-talk-search-cli` slice 2: one generated subcommand per MCP tool,
        // built from the same manifest as `tools/list`; any other first word is the
        // server's own arguments, exactly as before.
        Some(name)
            if vibe_talk::tool_cli::subcommand_names()
                .iter()
                .any(|n| n == name) =>
        {
            let tool = vibe_talk::tool_cli::generated_tools()
                .into_iter()
                .find(|tool| vibe_talk::tool_cli::subcommand_name(tool) == name)
                .expect("named by subcommand_names");
            let printed = vibe_talk::tool_cli::run(&tool, argv.collect()).await?;
            if !printed.is_empty() {
                println!("{printed}");
            }
            return Ok(());
        }
        Some("unknown-terms-report") => return unknown_terms_report(argv),
        Some("understanding-report") => return understanding_report(argv),
        Some("wtf-replay") => {
            let printed = vibe_talk::wtf_replay::run_cli(argv.collect()).await?;
            print!("{printed}");
            if !printed.ends_with('\n') {
                println!();
            }
            return Ok(());
        }
        Some("glossary-history") => {
            let printed = vibe_talk::glossary_history::run_history_cli(argv.collect())?;
            print!("{printed}");
            if !printed.ends_with('\n') {
                println!();
            }
            return Ok(());
        }
        Some("glossary-report") => return glossary_report(argv),
        Some("cache-stats") => return cache_stats(argv),
        _ => {}
    }
    tracing_subscriber::fmt()
        .with_ansi(log_in_colour(&std::io::stdout()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let Some(args) = parse_args()? else {
        return Ok(());
    };

    // An explicitly named file must exist. A defaulted one need not: a container is often given
    // everything through the environment, and that is a supported deployment rather than an error.
    // It is announced loudly either way; see `Config::discover`.
    let config = Config::discover(args.config, args.overlays)?;
    vibe_talk::render::set_single_newline(config.render.single_newline);
    // `#730 reference-links`. The rules were checked when the configuration loaded.
    vibe_talk::render::references::set_reference_links(
        vibe_talk::render::references::ReferenceLinks::compile(&config.render.reference_links)
            .expect("reference links are checked when the configuration loads"),
    );
    // `#1565 vibe-talk-short-ref-links`. The files are read lazily and re-read
    // when one changes; a missing file resolves nothing.
    // `#2820 vibe-talk-paste-links-not-in-app`: a paste link in a message is
    // marked for the in-app reader only under the configured prefixes.
    vibe_talk::render::set_document_prefixes(vibe_talk::render::DocumentPrefixes {
        paste_url_prefixes: config.documents.paste_url_prefixes.clone(),
    });
    // `#3196`, `#3510`: the reader scans the received directory on each
    // read, so a snapshot for a channel added in the app joins it too. The
    // route always accepted that snapshot; a startup list of configured
    // channels simply never read the file it wrote.
    vibe_talk::short_refs::set_short_refs(
        config.render.short_refs_files.clone(),
        config.render.short_refs_received_dir.clone(),
        config.render.issue_url_template.clone(),
    );

    let providers: Arc<ChatRouter> = if args.fake_discord {
        tracing::warn!(
            "--fake-discord: serving an IN-MEMORY Discord. Nothing is read from or posted to a \
             real channel."
        );
        let fake = Arc::new(FakeDiscord::new());
        for channel in &config.channels {
            let mut seeded = Vec::new();
            for (author, content) in SEEDED_BACKLOG {
                seeded.push(fake.seed(&channel.id, author, content));
            }
            // A couple of the seeded messages ANSWER earlier ones, because a channel in which
            // nothing has been replied to cannot exercise the inbox view at all: every row would
            // be open, and "replied dims the row" would look identical to "the feature is not
            // wired up". Indices are into SEEDED_BACKLOG and chosen where the text really does
            // read as a reply to the earlier message.
            for (answer, question) in [(5_usize, 4_usize), (9, 3)] {
                if let (Some(a), Some(q)) = (seeded.get(answer), seeded.get(question)) {
                    fake.set_reply_to(a, q);
                }
            }
        }
        // Keyed as the legacy `[discord]` provider it stands in for: under any
        // other key the message cache's route table (keyed by the config's
        // providers) never fills this router's channels, and cache-only
        // readers such as Discuss see an empty window on a fake server.
        Arc::new(
            ChatRouter::single(fake.clone(), "discord", config.live_poll_seconds()).with_fake(fake),
        )
    } else {
        Arc::new(ChatRouter::from_config(&config).context("building the chat providers")?)
    };
    let chat: Arc<dyn ChatClient> = providers.clone();
    // Learn each provider's own account in the background, so the page can draw this server's
    // posts as the owner's from the first render. A provider that cannot answer yet is reported
    // by diagnostics and by the startup probe; it does not hold up the server.
    for entry in providers.entries() {
        let client = Arc::clone(&entry.client);
        let key = entry.key.clone();
        tokio::spawn(async move {
            match tokio::time::timeout(std::time::Duration::from_secs(30), client.identity()).await
            {
                Ok(Ok(identity)) => tracing::info!(
                    provider = key,
                    account = identity.id,
                    "chat provider identified its account"
                ),
                Ok(Err(error)) => {
                    tracing::warn!(provider = key, %error, "chat provider could not identify its account");
                }
                Err(_) => tracing::warn!(provider = key, "chat provider identity check timed out"),
            }
        });
    }

    // Open the store before the listener: a storage path that cannot be created is a
    // configuration error, and a server that came up and only discovered it on the first attempt
    // to record a turn would lose that turn and say nothing useful about why.
    let store: Arc<dyn StateStore> = match &config.storage.path {
        Some(path) => {
            let opened = SqliteStore::open(path, config.storage.retention).with_context(|| {
                format!(
                    "opening the durable state store at {}. It must be an absolute path this \
                     process can write to — in a container, a mounted VOLUME rather than a \
                     directory in the image.",
                    path.display()
                )
            })?;
            let retention = config.storage.retention;
            tracing::info!(
                path = %path.display(),
                provider = chat.provider_name(),
                max_conversations = retention.max_conversations,
                max_turns_per_conversation = retention.max_turns_per_conversation,
                max_summaries = retention.max_summaries,
                retain_days = retention.retain_days,
                summary_retain_days = retention.summary_retain_days,
                "durable state is ON. Conversation transcripts and read marks are written to \
                 this file at 0600 and survive a restart. Read marks are THIS SERVER'S OWN: \
                 nothing is read from or written back to the chat provider."
            );
            Arc::new(opened)
        }
        None => {
            tracing::warn!(
                setting = vibe_talk::store::disabled::SETTING,
                "durable state is OFF. This server keeps NOTHING between restarts, and the \
                 routes that need it refuse with 503 storage_not_configured rather than \
                 pretending. Set an absolute path on a mounted volume to turn it on."
            );
            Arc::new(DisabledStore)
        }
    };

    // `#3456 dated-glossary-definitions`. Normalize the glossary store before the listener
    // binds, because startup is the deploy boundary: definitions arrive a few a day, so a deploy
    // rolled back before anyone filed one would otherwise hand the old build legacy history that
    // existed nowhere else, plus any event an intermediate build interleaved into its row file.
    // A failure warns and serves rather than stopping the server, since the glossary shouldn't
    // take chat down and every later event append retries the pass whole. This one
    // caller stays synchronous where the request paths now use blocking tasks: the
    // listener isn't bound yet, so there are no requests for a worker to starve, but
    // the pass does wait for the store lock, and a hung CLI holding it delays the
    // bind until it lets go. Serving first and migrating behind the listener would
    // reopen exactly the deploy window this pass exists to close.
    if let Some(dir) = vibe_talk::glossary_dynamic::state_dir_of(config.storage.path.as_deref()) {
        match vibe_talk::glossary_history::ensure_migrated(&dir) {
            Ok(done) if done.copied > 0 || done.rewritten > 0 => tracing::info!(
                copied = done.copied,
                rewritten = done.rewritten,
                "glossary history migrated: legacy rows copied into the events file, \
                 and any interleaved events moved out of the files an older build opens"
            ),
            Ok(_) => {}
            Err(error) => tracing::warn!(
                %error,
                path = %dir.display(),
                "GLOSSARY HISTORY WAS NOT MIGRATED. Legacy rows may still stand only in the \
                 row files, where a rollback's compaction can delete them, and an event an \
                 intermediate build interleaved there could be served as a row. The server is \
                 serving anyway; fix the state directory, then run \
                 `vibe-talk glossary-history migrate` on it or restart"
            ),
        }
    }

    // `#718 vt-startup-probe-restart`. The startup probe runs in the background once the
    // listener is bound (below), so a provider that is rate-limiting it after a deploy keeps the
    // front door down for none of the wait. Its budget is read here, so a bad value stops the
    // server before it binds.
    let startup_probe_patience = probe::RateLimitPatience::within(
        probe::wait_budget(
            args.startup_probe_wait.as_deref(),
            std::env::var(probe::ENV_STARTUP_PROBE_WAIT).ok().as_deref(),
        )
        .map_err(anyhow::Error::msg)?,
    );
    let startup_probe = Arc::new(probe::StartupStatus::new(probe::StartupPhase::Probing));
    let probe_channels = config.channels.clone();

    for channel in &config.channels {
        tracing::info!(
            channel = %channel.id,
            label = %channel.label,
            writable = channel.writable,
            "configured channel"
        );
    }
    // Say the zone out loud. Leaving `server.timezone` unset is not an error and must not be, but
    // it means every time the agent speaks is UTC — and a wrong-but-plausible clock is precisely
    // the failure this setting exists to prevent, so it should not have to be inferred from a
    // digest read out in the car.
    tracing::info!(
        timezone = config.timezone.name(),
        "message times will be spoken in this zone"
    );
    // `#343 pwa-app-name`. What an installed copy of the page is called, so the log says which
    // name a deployment is serving when two installed apps still look alike.
    tracing::info!(
        app_name = %config.app_name,
        short_name = %config.app_short_name,
        "the web app is installed under this name"
    );
    // ElevenLabs credentials are relevant to live voice or read-aloud only when one of those
    // selected providers uses them. The summary backend reports its own configuration below.
    if config.conversation.backend == vibe_talk::config::ConversationBackend::ElevenLabs
        || config.read_aloud.backend == ReadAloudBackend::ElevenLabs
    {
        match vibe_talk::elevenlabs::credentials(&config.elevenlabs) {
            Ok((agent_id, _key)) => tracing::info!(
                agent_id,
                "ElevenLabs is configured for a selected voice capability"
            ),
            Err(error) => tracing::warn!(
                %error,
                "a selected ElevenLabs voice capability is not configured"
            ),
        }
    }
    // Say the MCP endpoint out loud at startup: an agent platform has to be told a URL, and the
    // most common deployment mistake is pointing it at the wrong path and getting a bare 404.
    tracing::info!(
        path = vibe_talk::mcp::transport::MCP_PATH,
        protocol = vibe_talk::mcp::protocol::PROTOCOL_VERSION,
        public_base_url = config
            .public_base_url
            .as_deref()
            .unwrap_or("(not configured)"),
        "MCP Streamable HTTP endpoint mounted; it requires the same bearer tokens as the API"
    );

    // Say the access log exists, at startup, in the log itself. It is what makes an EMPTY log a
    // finding rather than an ambiguity: a reader who sees no request lines below this banner
    // knows that no client called, rather than wondering whether this server logs requests at all.
    tracing::info!(
        target: "vibe_talk::access",
        "per-request access logging is ON at INFO. Every HTTP request, every MCP JSON-RPC \
         message, and every tool call leaves a line below. If you see NO lines below this one, \
         nothing called this server -- that is a finding, not a gap in the log. Tokens are never \
         logged; message content is DEBUG only."
    );

    // ONE client, three capabilities. Building a second would mean two connection pools and two
    // user agents against the same vendor for no reason. Built here, before the summariser,
    // because the agent-backed summariser mints its conversations through this same client.
    let elevenlabs_client =
        Arc::new(HttpElevenLabsClient::new().context("building the ElevenLabs client")?);

    // ONE summariser, built in ONE place — `summarize::summarizer_for`, which the tests call too,
    // so nothing here can drift from what a test believes the binary built: the direct Messages
    // API call when `[summaries.llm]` is configured, else the ElevenLabs agent. Say which it is
    // and under which policy version: the version is what a person with a shell greps the cache
    // by when they suspect a stale entry.
    let summarizer = vibe_talk::summarize::summarizer_for(
        &config.elevenlabs,
        &config.summaries,
        Arc::new(
            vibe_talk::elevenlabs::socket::WebSocketTextChatProvider::new(Arc::clone(
                &elevenlabs_client,
            )
                as Arc<dyn SignedUrlProvider>),
        ),
    );
    // Unconfigured is a warning here and a per-request refusal there, never a refusal to start:
    // the chat half of this server is useful on its own, and a deployment that mistyped a key
    // should still come up far enough to say so. There is no summariser that needs no vendor —
    // this IS the path that produces the failed rows.
    let summaries_unavailable = summarizer.unavailable_reason();
    if let Some(error) = &summaries_unavailable {
        if config.summaries.llm.is_some() {
            tracing::warn!(
                target: "summarizer_health",
                %error,
                "Summaries are off: the [summaries.llm] summariser cannot work as configured, so \
                 EVERY summary will fail and the app will draw those rows as failed, and no thread \
                 will be named. Fix the setting named here; nothing else needs to change."
            );
        } else {
            tracing::warn!(
                target: "summarizer_health",
                %error,
                "Summaries are off: no model configured — no [summaries.llm] section and no \
                 ElevenLabs credentials. EVERY summary will fail and the app will draw those rows \
                 as failed, and thread summaries and Discuss are disabled. Configure \
                 [summaries.llm] (see the README's Summaries section), or set elevenlabs.api_key \
                 and elevenlabs.agent_id."
            );
        }
    } else if config.summaries.llm.is_none() {
        tracing::warn!(
            target: "summarizer_health",
            backend = summarizer.describe(),
            thread_summaries_enabled = false,
            discuss_enabled = false,
            "Summaries are off for threads and Discuss: no [summaries.llm] model configured \
             (only message summaries via the ElevenLabs agent are active). Configure \
             [summaries.llm] to enable automatic thread summaries and Discuss."
        );
    }
    let summaries_possible = summaries_unavailable.is_none();
    // `#233 llm-summarizer`. Which provider, which dialect and which model — never a credential,
    // and never a credential's path, which says more about a host than this line needs to.
    // `#1027 vibe-talk-spark-summarizer` adds the gateway backend beside it, with its own line:
    // the Messages line must never describe a gateway deployment, or vice versa.
    if let Some(llm) = &config.summaries.llm {
        if !llm.backends.is_empty() {
            let chain: Vec<String> = llm
                .backends
                .iter()
                .map(|entry| format!("{}:{}", entry.backend.as_str(), entry.model))
                .collect();
            tracing::info!(
                backends = %chain.join(" -> "),
                fallback_cooldown_seconds = llm.fallback_cooldown_seconds,
                "summaries, thread names, and Discuss run through an ordered multi-harness \
                 failover chain; on quota/rate-limit exhaustion the server switches to the next \
                 backend automatically"
            );
        } else {
            match llm.backend {
                vibe_talk::config::LlmBackend::MessagesApi => tracing::info!(
                    dialect = llm.dialect.as_str(),
                    model = %llm.model,
                    base_url = %llm.base_url,
                    max_tokens = llm.max_tokens,
                    requests_per_minute = llm.requests_per_minute,
                    burst = llm.burst,
                    client_identity = llm.client_identity_file.is_some(),
                    bearer_token = llm.bearer_token_file.is_some() || llm.bearer_token_command.is_some(),
                    "summaries and thread names come from one Messages API call apiece, with NO tools; the \
                     text of the messages being summarised is sent to this model provider"
                ),
                vibe_talk::config::LlmBackend::ClaudeSession => tracing::info!(
                    backend = llm.backend.as_str(),
                    model = %llm.model,
                    program = %llm.claude_program,
                    pool_size = llm.pool_size,
                    tools_posture = "disabled (--tools \"\", --permission-prompts none, empty sandbox cwd)",
                    "summaries and thread names come from a warm persistent Claude session"
                ),
                vibe_talk::config::LlmBackend::CodexSession => tracing::info!(
                    backend = llm.backend.as_str(),
                    model = %llm.model,
                    program = %llm.codex_program,
                    pool_size = llm.pool_size,
                    tools_posture = "shell/exec/multi-agent/view_image/apps/plugins/MCP/web-search disabled, read-only sandbox, approvals never, empty sandbox cwd",
                    "summaries and thread names come from a warm persistent Codex session"
                ),
                vibe_talk::config::LlmBackend::MuseExec => tracing::info!(
                    backend = llm.backend.as_str(),
                    model = %llm.model,
                    program = %llm.muse_program,
                    pool_size = llm.pool_size,
                    reasoning_effort = llm.reasoning_effort.as_str(),
                    timeout_secs = llm.timeout_secs,
                    "summaries and thread names come from one isolated Muse harness process \
                     apiece, started through its launcher as a child of this service, with NO \
                     tools; the launcher owns the gateway identity"
                ),
                vibe_talk::config::LlmBackend::MetaGateway => tracing::info!(
                    backend = llm.backend.as_str(),
                    model = %llm.model,
                    base_url = %llm.base_url,
                    max_tokens = llm.max_tokens,
                    reasoning_effort = llm.reasoning_effort.as_str(),
                    requests_per_minute = llm.requests_per_minute,
                    burst = llm.burst,
                    client_identity = llm.client_identity_file.is_some(),
                    "summaries and thread names come from one AI gateway call apiece, with NO tools; the \
                     text of the messages being summarised is sent to this gateway"
                ),
                vibe_talk::config::LlmBackend::GeminiApi => tracing::info!(
                    backend = llm.backend.as_str(),
                    model = %llm.model,
                    base_url = %llm.base_url,
                    max_tokens = llm.max_tokens,
                    requests_per_minute = llm.requests_per_minute,
                    burst = llm.burst,
                    "summaries and thread names come from one Google Gemini API call apiece, with NO tools; the \
                     text of the messages being summarised is sent to this model provider"
                ),
            }
        }
    }
    let summary_version =
        vibe_talk::summarize::policy_version_for(&config.summaries, summarizer.as_ref());
    tracing::info!(
        backend = summarizer.describe(),
        version = summary_version,
        threshold_chars = config.summaries.threshold_chars,
        target_chars = config.summaries.target_chars,
        // Said here as well as three lines above, because a reader who greps for the backend line
        // should not also have to find the warning above it to learn that it cannot work.
        summaries_available = summaries_possible,
        thread_summaries_enabled = summaries_possible && summarizer.names_threads(),
        discuss_enabled = config.summaries.llm.is_some(),
        // The prose deliberately does NOT repeat the field's rendered form. It used to say
        // `summaries_available=false` in words, which meant a test asserting on that string
        // passed while the field itself had been deleted — the assertion was reading the
        // sentence, not the value.
        "summaries are produced by this backend under this policy version; every cached summary \
         is filed under the version, so changing a setting that changes what a summary says makes \
         the old ones unreachable at once. When the field above is false, NOTHING is summarised \
         and every long row shows as failed."
    );
    keep_summaries_across_the_policy_change(
        store.as_ref(),
        &config,
        summarizer.as_ref(),
        &summary_version,
    )
    .await;
    // `#44 live-push`. Say the ingestion posture out loud in both directions, for the same reason
    // the MCP path and the access log are announced: a page waiting on a stream that nobody
    // publishes to is indistinguishable from a quiet channel, and the setting that causes it is
    // one line in a file the operator is not looking at.
    let live = Arc::new(vibe_talk::live::LiveHub::new());
    // `#208 persistent-cache`. The message cache's handle exists before anything can publish, and
    // the hub offers it every change it publishes; with no cache behind it, that costs nothing.
    let message_cache = Arc::new(vibe_talk::cache::Sink::off());
    live.attach_cache(Arc::clone(&message_cache));
    if let Some(state_file) = &config.ingest.tail_state_file {
        live.attach_evidence(state_file.with_file_name("push-evidence.json"));
    }
    // `#427 server-thread-hues`: the poller colours a thread in the tick it first meets it.
    live.attach_store(Arc::clone(&store));
    if config.ingest.enabled() {
        tracing::info!(
            events_route = "/api/v1/live/events",
            hints_route = "/api/v1/live/hints",
            tail_route = "/api/v1/live/tail",
            "live adapter input is ON: an authenticated provider adapter may publish normalized \
             events for unpolled channels, post its provider's own stream records with their \
             text, or wake a polled channel's authoritative cursor with a content-free change hint"
        );
    }
    for entry in providers.entries() {
        let provider = entry.client.provider_name();
        if entry.live_poll_seconds > 0 {
            tracing::info!(
                provider,
                key = entry.key,
                interval_seconds = entry.live_poll_seconds,
                "live ingestion is ON for this provider: each of its channels is polled on this \
                 interval and what is new is pushed to GET /api/v1/channels/{{id}}/stream. Polling \
                 spends one request to the chat provider per channel per tick."
            );
        } else if !config.ingest.enabled() && !providers.uses_discord_gateway(&entry.key) {
            tracing::info!(
                provider,
                key = entry.key,
                "live ingestion is OFF for this provider. GET /api/v1/channels/{{id}}/stream \
                 accepts subscribers and nothing publishes to them, so the page falls back to its \
                 own timed re-read. Set a live poll interval to turn it on; every tick is one \
                 chat-provider request per channel."
            );
        }
    }

    let bind = config.bind;
    // `#2056`: one set of read-aloud counters for the speech adapter, the
    // speech routes, and `healthz` to show.
    let read_aloud_counters = Arc::new(vibe_talk::speech_tickets::ReadAloudCounters::new());
    let voice_bridge = Arc::new(vibe_talk::voice_bridge::BridgeHello::for_config(&config));
    // One provider per backend the chain names, in trying order
    // (`#563 read-aloud-fallback-chain`). A single-backend deployment
    // builds exactly the provider it built before this field existed.
    let mut chain: Vec<Arc<dyn SpeechProvider>> = Vec::new();
    for backend in
        std::iter::once(config.read_aloud.backend).chain(config.read_aloud.fallback.iter().copied())
    {
        let provider: Arc<dyn SpeechProvider> = match backend {
            ReadAloudBackend::Browser => Arc::new(vibe_talk::speech::BrowserSpeech),
            ReadAloudBackend::Conversation => Arc::new(
                vibe_talk::speech::ConversationSpeech::new(
                    &config.conversation,
                    config.read_aloud.websocket_url.as_deref(),
                )
                .with_credentials(vibe_talk::bridge_dial::Credentials::for_read_aloud(
                    &config.read_aloud,
                ))
                .with_own_sessions(Arc::clone(voice_bridge.own_sessions()))
                .with_read_aloud_counters(Arc::clone(&read_aloud_counters)),
            ),
            ReadAloudBackend::ElevenLabs => {
                Arc::new(vibe_talk::elevenlabs::speech::ElevenLabsSpeech::new(
                    elevenlabs_client.clone(),
                    config.elevenlabs.clone(),
                ))
            }
            ReadAloudBackend::Wit => {
                let client = vibe_talk::wit::http::HttpWitClient::new(&config.wit.api_base)
                    .map_err(|error| anyhow::anyhow!("wit client: {error}"))?;
                Arc::new(vibe_talk::wit::speech::WitSpeech::new(
                    Arc::new(client),
                    config.wit.clone(),
                ))
            }
            ReadAloudBackend::Local => {
                let endpoint = config.local_tts.endpoint.as_deref().unwrap_or_default();
                let client = vibe_talk::local_tts::http::HttpLocalTtsClient::new(endpoint)
                    .map_err(|error| anyhow::anyhow!("local tts client: {error}"))?;
                Arc::new(vibe_talk::local_tts::speech::LocalSpeech::new(
                    Arc::new(client),
                    config.local_tts.clone(),
                ))
            }
        };
        chain.push(provider);
    }
    let speech: Arc<dyn SpeechProvider> = if chain.len() == 1 {
        chain.pop().expect("one provider")
    } else {
        Arc::new(vibe_talk::chain::ChainSpeech::new(chain))
    };
    let read_aloud = speech.describe();
    tracing::info!(
        backend = read_aloud.backend,
        label = read_aloud.label,
        playback = ?read_aloud.playback,
        "message read-aloud configured independently of conversational voice mode"
    );
    let elevenlabs: Arc<dyn SignedUrlProvider> = elevenlabs_client;
    // `#209 voice-socket-open`. A browser socket on another host's front door was what kept every
    // call on this host from connecting for two days; it is said here, once, where it is cheap.
    if let Some(warning) = vibe_talk::conversation::foreign_socket_host(
        &config.conversation,
        config.public_base_url.as_deref(),
    ) {
        tracing::warn!("{warning}");
    }
    // `#331 resume-on-websocket`. With replay on and a `vibe-talk-v1` bridge, a recap goes only to a
    // bridge that says it takes one; the hello is asked below, once the server is assembled, and
    // its answer is logged when it comes.
    if vibe_talk::voice_bridge::needed(&config) && config.replay.bridge_fetches_profile {
        // `#512 voice-recap-private-stack`.
        tracing::info!(
            asking = voice_bridge.url().is_some(),
            "replay.enabled is true with a vibe-talk-v1 bridge backend (websocket/s2s) and \
             replay.bridge_fetches_profile: a new call's recap rides in the voice-agent profile the \
             bridge fetches, unless the bridge lists replay in its session_started, which this server \
             asks it (one session, ended with quit, nothing said)"
        );
    } else if vibe_talk::voice_bridge::needed(&config) {
        tracing::info!(
            asking = voice_bridge.url().is_some(),
            "replay.enabled is true with a vibe-talk-v1 bridge backend (websocket/s2s): Resuming is offered \
             only once the voice bridge lists replay in its session_started, so this server asks it \
             (one session, ended with quit, nothing said) and reports Resuming off until it answers"
        );
    }
    let conversation = vibe_talk::conversation::provider(
        &config.conversation,
        Arc::clone(&elevenlabs),
        config.elevenlabs.clone(),
    );
    let documents = vibe_talk::documents::service_for(&config);
    // `#1058 pr-name-enrichment`: thread names for the labels `REPO#N` carries, installed
    // where the renderer's other configuration is, and learned in the background through the
    // documents fetcher's token under its own request budget. Off (`[render] pr_names =
    // false`) installs nothing and fetches nothing.
    if let Some(names) = vibe_talk::pr_names::service_for(&config) {
        vibe_talk::pr_names::install(Arc::clone(&names));
        let fetcher = vibe_talk::pr_names::fetcher_for(&config);
        tokio::spawn(names.run(fetcher));
    }
    let live_limit = config.chat.default_fetch_limit;
    // `#3235`: a fake server has no quota to protect, and hourly
    // reconciliation left browser walks waiting for a copy that would
    // never fill. Test servers refresh at once; real ones keep the
    // configured cadence.
    let refresh_seconds = if args.fake_discord {
        1
    } else {
        config.ingest.refresh_seconds
    };
    // remote-ops-audit W5: at most one thread-naming read per channel per this many seconds.
    let thread_names = Arc::new(vibe_talk::summarize::threads::ThreadNames::with_interval(
        std::time::Duration::from_secs(config.summaries.thread_naming_interval_seconds),
    ));
    // `#3510 discord-short-links`: the filed thread names come back
    // before the first body draws, so a thread named last week places
    // a Discord link after a restart. A store that can't answer loads
    // nothing and says so in the log; the server still starts.
    thread_names.load_filed_names(store.as_ref()).await;
    // `#1796 vibe-talk-bare-short-refs-render`: the short-ref renderer joins
    // a resolved `:thread:NNN` to the name filed here for its slug.
    vibe_talk::short_refs::set_thread_slugs(
        Arc::clone(&thread_names) as Arc<dyn vibe_talk::short_refs::ThreadSlugs>
    );
    // `catchup-side-agent`: the Discuss side agent, beside the summariser and built from the
    // same [summaries.llm] section retuned. Absent without one; the endpoint says so.
    let catchup_summarizer = vibe_talk::summarize::catchup_summarizer_for(&config.summaries);
    let catchup_model: Option<Arc<str>> =
        vibe_talk::summarize::catchup_model(&config.summaries).map(Arc::from);
    let state = AppState {
        config: Arc::new(config),
        chat: Arc::clone(&chat),
        providers: Arc::clone(&providers),
        ranker: Arc::new(LexicalRanker),
        agent: Arc::new(NoAgentBackend),
        elevenlabs,
        conversation,
        speech,
        store,
        own_read: Arc::new(vibe_talk::own_read::OwnRead::default()),
        spoken_names: Arc::new(vibe_talk::speakable::SharedNames::new()),
        added_channels: Arc::new(std::sync::RwLock::new(Vec::new())),
        hidden_channels: Arc::new(std::sync::RwLock::new(std::collections::BTreeSet::new())),
        channel_registration_lock: Arc::new(tokio::sync::Mutex::new(())),
        discuss_record_locks: Arc::default(),
        voice_health_budget: Arc::new(vibe_talk::voice_health::LogBudget::new()),
        voice_end_budget: Arc::new(vibe_talk::voice_health::LogBudget::new()),
        scroll_trace_budget: Arc::new(vibe_talk::voice_health::LogBudget::new()),
        page_freeze_budget: Arc::new(vibe_talk::voice_health::LogBudget::new()),
        page_freeze_days: Arc::new(vibe_talk::page_freeze::DayCounts::new()),
        pairing: Arc::new(vibe_talk::pairing::Pairing::new()),
        documents,
        shared_files: Arc::default(),
        glossary_time_budget_ms: vibe_talk::glossary_query::RETRIEVAL_TIME_BUDGET_MS,
        headings: Arc::new(vibe_talk::heading::HeadingTags::new()),
        speech_tickets: Arc::new(vibe_talk::speech_tickets::SpeechTickets::new()),
        voice_tickets: Arc::new(vibe_talk::voice_tickets::VoiceTickets::new()),

        tool_journal: Arc::new(vibe_talk::tool_journal::ToolJournalGrants::new()),
        read_ahead: Arc::new(vibe_talk::read_ahead::ReadAhead::new()),
        landed: Arc::new(vibe_talk::cache_first::Landed::new()),
        refresh_schedule: Arc::new(vibe_talk::cache_first::RefreshSchedule::every(
            std::time::Duration::from_secs(refresh_seconds),
        )),
        older_walks: Arc::new(vibe_talk::cache_first::OlderWalks::new()),
        recent_view_shadow: Arc::new(vibe_talk::recent_view::Shadow::new()),
        agent_override: Arc::new(vibe_talk::voice_prompt::OverrideAnswers::new()),
        voice_bridge,
        voice_recap: Arc::new(vibe_talk::voice_recap::VoiceRecaps::new()),
        message_cache,
        post_gate: Arc::new(vibe_talk::post_gate::PostGate::new()),
        post_lanes: Arc::new(vibe_talk::post_lanes::PostLanes::new()),
        post_keys: Arc::new(vibe_talk::post_keys::PostKeys::new()),
        reply_pointers: Arc::new(vibe_talk::reply_pointers::ReplyPointers::new()),
        label_groups: Arc::new(std::sync::RwLock::new(
            vibe_talk::labels::GroupIndex::default(),
        )),
        manual_labels: Arc::new(std::sync::RwLock::new(
            vibe_talk::labels::ManualIndex::default(),
        )),
        send_intent: Arc::new(vibe_talk::send_intent::SendIntent::new()),
        reply_reads: Arc::new(vibe_talk::reply_read::ReplyReads::new()),
        live: Arc::clone(&live),
        catchup_summarizer,
        catchup_model,
        summarizer,
        summary_version: summary_version.into(),
        summary_counters: Arc::new(vibe_talk::summarize::counters::SummaryCounters::new()),
        thread_names,
        startup_probe: Arc::clone(&startup_probe),
        route_health: Arc::new(vibe_talk::route_health::RouteHealth::new()),
        read_aloud_counters: Arc::clone(&read_aloud_counters),
    };
    // `#2722 vibe-talk-summaries-health-live-push`: the summariser's health changes
    // go to every open page on the live streams as they happen, so the summaries
    // banner appears and clears without a re-read or a sign-in. The one producer
    // is the merged report diagnostics computes (thread naming and the observed
    // block folded in), so a backend outcome can neither clear a banner another
    // cause still holds nor push a standing diagnostics would not report.
    {
        let health_state = state.clone();
        state
            .summarizer
            .attach_health_listener(Arc::new(move |_report| {
                let _ = vibe_talk::diagnostics::summarizer_health(&health_state);
            }));
        // A naming recovery changes the merged standing with no backend
        // outcome behind it, so naming turns get the same recompute.
        let naming_state = state.clone();
        state.thread_names.set_listener(Arc::new(move || {
            let _ = vibe_talk::diagnostics::summarizer_health(&naming_state);
        }));
    }
    // Periodic bounded, paced sweep so unsummarized threads across configured channels are
    // summarized automatically even when no write-scope reader opens them.
    if state.summarizer.names_threads() && state.summarizer.unavailable_reason().is_none() {
        let sweep_state = state.clone();
        let sweep_interval = std::time::Duration::from_secs(
            sweep_state
                .config
                .summaries
                .thread_naming_interval_seconds
                .saturating_mul(4)
                .max(60),
        );
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(sweep_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip the immediate startup tick so the startup channel probe settles first.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let mut channels: Vec<vibe_talk::model::ChannelId> = sweep_state
                    .config
                    .channels
                    .iter()
                    .map(|c| c.id.clone())
                    .collect();
                if let Ok(added) = sweep_state.added_channels.read() {
                    for c in added.iter() {
                        if !channels.contains(&c.channel) {
                            channels.push(c.channel.clone());
                        }
                    }
                }
                let deps = vibe_talk::summarize::threads::ThreadDeps::from_state(&sweep_state);
                let swept = sweep_state
                    .thread_names
                    .sweep_channels(&deps, &channels)
                    .await;
                tracing::debug!(
                    swept,
                    total = channels.len(),
                    "background thread-summary sweep completed"
                );
            }
        });
    }
    // `#208 persistent-cache`. A cache installed behind the sink keeps the store's summaries in
    // step with what it learns: a summary of an edited or deleted message, or of an erased
    // channel's, is deleted.
    state
        .message_cache
        .attach_summaries(vibe_talk::cache::orphans::Summaries::of(&state));
    // `#628 documents-index-server`: every queued cache fill folds into the index.
    state
        .message_cache
        .set_documents(Arc::clone(&state.documents.index));
    // `#208 persistent-cache`. The `[message_cache]` table and the owner's switch beside the store
    // decide whether a cache file is opened, left, or erased. After the summaries are attached, so
    // a cache opened here is followed from its first erase, and before the sink is armed below.
    let _ = vibe_talk::cache::lifecycle::Lifecycle::start(&state.config, &state.message_cache);
    // CHANNELS THE OWNER ADDED FROM INSIDE THE APP, brought back into the allowlist before the
    // server answers anything. They were probed when they were added; they are not probed again
    // here, because a channel the bot has since been removed from should fail the request that
    // touches it rather than stop the whole bridge from starting over somebody else's change.
    //
    // `#199 removable-config-channels`. Configured channels the owner took off his list stay off
    // it. A store that cannot be read degrades to showing them, which is the state the file
    // describes and the one that loses nothing.
    //
    // `#208 persistent-cache`. The message cache is armed only when both lists came back: a list
    // the store could not give would make its sweep erase what the owner added.
    let (added, hidden) = state.restore_channel_lists().await;
    match added {
        Ok(restored) => {
            if restored > 0 {
                tracing::info!(added = restored, "restored channels added in the app");
            }
        }
        // A store that is absent is the ordinary state of a deployment that never set
        // `storage.path`, and it means there is nothing to restore rather than that something is
        // wrong. A real backend failure degrades the same way and says so, for the same reason an
        // unreadable alias does not stop the channel being read.
        Err(error) => tracing::warn!(%error, "could not restore channels added in the app"),
    }
    match hidden {
        Ok(restored) => {
            if restored > 0 {
                tracing::info!(
                    hidden = restored,
                    "configured channels the owner removed in the app stay off the list"
                );
            }
        }
        Err(error) => tracing::warn!(%error, "could not restore the hidden configured channels"),
    }
    // `#471 replication-c5-post-keys`. The send log's settled posts, so a repeat of one that
    // landed before this restart is answered rather than posted again.
    match state.restore_post_keys().await {
        Ok(restored) => {
            if restored > 0 {
                tracing::info!(posts = restored, "restored the send log's settled posts");
            }
        }
        // No store is a deployment that never set `storage.path`: nothing to restore.
        Err(vibe_talk::store::StoreError::Unavailable(_)) => {}
        Err(error) => tracing::warn!(%error, "could not restore the send log's settled posts"),
    }
    // `#934 voice-page-reply-parent-arrow`. Which message each reply posted before this restart
    // answers, so it is drawn with its arrow still.
    match state.restore_reply_pointers().await {
        Ok(restored) => {
            if restored > 0 {
                tracing::info!(replies = restored, "restored the reply pointers");
            }
        }
        Err(vibe_talk::store::StoreError::Unavailable(_)) => {}
        Err(error) => tracing::warn!(%error, "could not restore the reply pointers"),
    }
    // `#1825 vibe-talk-hashtag-labels`. The groups derivation maps spellings through.
    match state.refresh_label_groups().await {
        Ok(groups) => {
            if groups > 0 {
                tracing::info!(groups, "restored the label groups");
            }
        }
        Err(vibe_talk::store::StoreError::Unavailable(_)) => {}
        Err(error) => tracing::warn!(%error, "could not restore the label groups"),
    }
    // `#2279 vibe-talk-post-facto-labels`. The labels added from message menus.
    match state.refresh_manual_labels().await {
        Ok(labels) => {
            if labels > 0 {
                tracing::info!(labels, "restored the message labels");
            }
        }
        Err(vibe_talk::store::StoreError::Unavailable(_)) => {}
        Err(error) => tracing::warn!(%error, "could not restore the message labels"),
    }
    state.refresh_routes();
    // `#628 documents-index-server`. Rebuild the fold from the cache when it
    // starts empty (a first run, or a fold file that could not be read):
    // startup work on the blocking pool, never the read path.
    if state.documents.index.is_empty() {
        if let Some(cache) = state.message_cache.cache() {
            let chans: Vec<vibe_talk::cache::ChanKey> = state
                .all_channels()
                .iter()
                .filter_map(|c| state.message_cache.chan_key(&c.id))
                .collect();
            if !chans.is_empty() {
                let index = Arc::clone(&state.documents.index);
                tokio::task::spawn_blocking(move || {
                    let folded = vibe_talk::documents::rebuild_from_cache(&index, &cache, &chans);
                    if folded > 0 {
                        tracing::info!(folded, "documents index rebuilt from the message cache");
                    }
                });
            }
        }
    }
    // `#331 resume-on-websocket`. The first hello, in the background so a slow bridge never holds
    // the server's start; client-config asks again when this answer is old.
    if vibe_talk::voice_bridge::needed(&state.config) {
        state.voice_bridge.refresh_if_stale();
    }
    // `#502 cache-serve-coverage`. The background readers begin once every provider's account
    // has been checked against the message cache's file, or after FIRST_CHECKS_WAIT: a read begun
    // before then writes nothing to the cache and leaves its channel in doubt.
    vibe_talk::discord::gateway::start(&state, FIRST_CHECKS_WAIT);
    for entry in providers.entries() {
        if entry.live_poll_seconds > 0 {
            let state = state.clone();
            let key = providers.is_multi().then(|| entry.key.clone());
            let client = Arc::clone(&entry.client);
            let interval = std::time::Duration::from_secs(entry.live_poll_seconds);
            tokio::spawn(async move {
                // `#718 vt-startup-probe-restart`: not while the probe is waiting out a rate
                // limit, and not at all when it failed and the server is stopping.
                if !state.startup_probe.ready().await {
                    return;
                }
                state.message_cache.first_checks(FIRST_CHECKS_WAIT).await;
                vibe_talk::live::poll_forever(state, key, client, live_limit, interval).await;
            });
        }
    }
    // `#452 slack-live-ingest`. The relist reads each channel a provider's event stream feeds
    // again on its interval, for the edits and deletions the stream never carries.
    if state.config.ingest.relist_seconds > 0 {
        tracing::info!(
            interval_seconds = state.config.ingest.relist_seconds,
            threads = state.config.ingest.relist_threads,
            "the relist is ON: each channel of a provider that takes pushed messages has its newest              page and its recently active threads read again on this interval"
        );
        let state = state.clone();
        tokio::spawn(async move {
            if !state.startup_probe.ready().await {
                return;
            }
            state.message_cache.first_checks(FIRST_CHECKS_WAIT).await;
            let interval = std::time::Duration::from_secs(state.config.ingest.relist_seconds);
            let threads = state.config.ingest.relist_threads;
            vibe_talk::relist::relist_forever(state, interval, live_limit, threads).await;
        });
    }
    // `#453 cache-backfill`, `#595 cache-full-history`. Walks each cached channel's history into
    // the message cache while its provider is otherwise idle; returns at once with
    // `backfill = "off"`.
    if state
        .message_cache
        .lifecycle()
        .is_some_and(|lifecycle| lifecycle.has_files())
    {
        let state = state.clone();
        tokio::spawn(async move {
            if state.startup_probe.ready().await {
                vibe_talk::backfill::backfill_forever(state, live_limit).await;
            }
        });
    }
    // `#549 own-read-stored`. The owner's own messages the live hub publishes are first seen
    // there, and their read state is decided in the background.
    tokio::spawn(vibe_talk::own_read::run(state.clone()));
    // `#3470`. A publish the funnel held because the state store couldn't
    // answer goes back through it once the store answers again; the task
    // sleeps on the queue's wake, so a server whose store never refuses
    // never runs it.
    tokio::spawn(vibe_talk::ops::run_held_publishes(state.clone()));
    // `#232 upstream-mark-read`. Only a provider that can clear its own unread state gets the
    // loop; it is off for every channel until the owner sets one in Settings.
    if state.chat.supports_upstream_clear() {
        tokio::spawn(vibe_talk::upstream_clear::Clearer::for_state(&state).run());
    }
    // `#208 persistent-cache`. One line per provider per hour: how long its operations and Web API
    // calls took that hour, and how big the messages read were. Names and numbers only.
    tokio::spawn(vibe_talk::upstream_profile::log_every_hour(Arc::clone(
        providers.profile(),
    )));
    // `#208 persistent-cache`. One line an hour of the message cache's figures, and of what its
    // shadow counted it would have served; numbers only. Without a `[message_cache]` table there
    // is nothing to write, and no task is started: such a server runs as it did before the cache.
    if state
        .message_cache
        .lifecycle()
        .is_some_and(|lifecycle| lifecycle.has_files())
    {
        tokio::spawn(vibe_talk::cache::sink::log_every_hour(Arc::clone(
            &state.message_cache,
        )));
    }
    // `#369 pairing-link`. An unused pairing code's expiry is logged within half a minute of it.
    {
        let pairing = Arc::clone(&state.pairing);
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(30));
            loop {
                every.tick().await;
                pairing.sweep();
            }
        });
    }
    tokio::spawn(vibe_talk::service_health::run(state.clone()));
    // `#3233 vibe-talk-glossary-calibration`. Daily Discuss summaries exist
    // only where `[summaries] daily_channels` names a channel; the wording is
    // [`vibe_talk::http::daily`]'s own, and it's where the warning lives when a
    // named channel's attempt fails.
    if !state.config.summaries.daily_channels.is_empty() {
        let state = state.clone();
        tokio::spawn(async move {
            if state.startup_probe.ready().await {
                state.message_cache.first_checks(FIRST_CHECKS_WAIT).await;
                vibe_talk::http::daily::run_forever(state).await;
            }
        });
    }
    // `#1998 vibe-talk-github-helper-health-fallback`: check the documents
    // GitHub login helper at startup, then on a heartbeat. A check drops
    // the token it obtains; only the standing is kept, for `/healthz`, and
    // logged here by status and cause (never a token).
    {
        let documents = Arc::clone(&state.documents);
        tokio::spawn(async move {
            let mut every = tokio::time::interval(vibe_talk::documents::GITHUB_HELPER_HEARTBEAT);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                every.tick().await;
                let report = documents.check_github_helper().await;
                match report.status {
                    vibe_talk::documents::HelperStatus::Ok => {
                        tracing::info!(
                            status = report.status.as_str(),
                            detail = %report.detail,
                            "github helper check passed"
                        );
                    }
                    vibe_talk::documents::HelperStatus::Missing
                    | vibe_talk::documents::HelperStatus::Failing => {
                        tracing::warn!(
                            status = report.status.as_str(),
                            detail = %report.detail,
                            "github helper check FAILED"
                        );
                    }
                    vibe_talk::documents::HelperStatus::NotConfigured => {
                        tracing::debug!("github helper check not configured");
                    }
                }
            }
        });
    }
    // `#1848`: close the refusal watch's window when it runs out and raise
    // each all-refused route as an ERROR line, beside its standing in the
    // health answer, for the coordinator's tick to pick up.
    {
        let health = Arc::clone(&state.route_health);
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(60));
            loop {
                every.tick().await;
                for alert in health.evaluate(vibe_talk::store::now_ms()) {
                    tracing::error!(
                        route = %alert.route,
                        total = alert.total,
                        client_errors = alert.client_errors,
                        server_errors = alert.server_errors,
                        dominant_status = alert.dominant_status,
                        "route health: every request to this route was refused for a whole window"
                    );
                }
            }
        });
    }
    let tail_state = state.clone();
    let app = vibe_talk::http::router(state);

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    // The address really bound, which says the port when the configuration asked for any.
    let bound = listener.local_addr().unwrap_or(bind);
    tracing::info!(bind = %bound, "vibe-talk listening");
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let shutdown_tx = Arc::new(shutdown_tx);
    {
        let shutdown_tx = Arc::clone(&shutdown_tx);
        tokio::spawn(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        });
    }
    // `#718 vt-startup-probe-restart`. The startup probe, now that the server answers: a failure
    // records why and stops the server the way a signal does, and `main` returns it below.
    let probe_failure: Arc<std::sync::Mutex<Option<anyhow::Error>>> = Arc::default();
    let probe_task = {
        let chat = Arc::clone(&chat);
        let status = Arc::clone(&startup_probe);
        let skip_flag = args.skip_startup_probe;
        tokio::spawn(async move {
            run_startup_probe(
                chat.as_ref(),
                &probe_channels,
                skip_flag,
                startup_probe_patience,
                &status,
            )
            .await
            .map(|passed| passed.then_some(probe_channels))
        })
    };
    // A signal stops the probe at once: it would only spend the provider's budget during the
    // shutdown, and a failure it recorded then would make a clean stop exit non-zero.
    {
        let probe = probe_task.abort_handle();
        let mut shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            wait_for_shutdown(&mut shutdown).await;
            probe.abort();
        });
    }
    // Awaited apart from the probe, so that a probe that panics still stops the server rather
    // than leaving it up and never ready, its background readers waiting forever.
    {
        let providers = Arc::clone(&providers);
        let status = Arc::clone(&startup_probe);
        let failure = Arc::clone(&probe_failure);
        let shutdown_tx = Arc::clone(&shutdown_tx);
        tokio::spawn(async move {
            let error = match probe_task.await {
                Ok(Ok(Some(channels))) => {
                    check_heads_in_background(providers, channels);
                    return;
                }
                Ok(Ok(None)) => return,
                Ok(Err(error)) => error,
                // Stopped by a signal, which is already stopping the server.
                Err(stopped) if stopped.is_cancelled() => return,
                Err(panicked) => {
                    status.set(probe::StartupPhase::Failed);
                    anyhow::anyhow!("the startup channel probe stopped unexpectedly: {panicked}")
                }
            };
            *failure
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
            let _ = shutdown_tx.send(true);
        });
    }
    // `#709 vt-live-tail-rust`. The in-server tail, when configured: it waits for a conversation
    // to tail inside its own loop, so spawning it never delays the listener.
    let tail_handle = if tail_state.config.ingest.tail_enabled() {
        tracing::info!(
            state_file = ?tail_state.config.ingest.tail_state_file,
            "the in-server event-stream tail is ON: this server runs the tail command itself \
             and applies its records as /api/v1/live/tail does, with no separate adapter process"
        );
        Some(tokio::spawn(vibe_talk::live_tail_supervisor::run(
            tail_state,
            shutdown_rx.clone(),
        )))
    } else {
        None
    };
    let mut server_shutdown = shutdown_rx.clone();
    // With the peer address, which the pairing redemption counts failures by (`#369 pairing-link`).
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        wait_for_shutdown(&mut server_shutdown).await;
    })
    .into_future();
    let served = run_with_shutdown_deadline(server, shutdown_rx, GRACEFUL_SHUTDOWN_TIMEOUT).await;
    // The tail child group is terminated by its supervisor, awaited here within the same
    // deadline the HTTP server got: returning first would drop the runtime under it and
    // orphan the group (`#709 vt-live-tail-rust`).
    if let Some(handle) = tail_handle {
        if tokio::time::timeout(GRACEFUL_SHUTDOWN_TIMEOUT, handle)
            .await
            .is_err()
        {
            tracing::warn!("the in-server tail did not stop within the graceful shutdown deadline");
        }
    }
    match served {
        Some(result) => result.context("serving")?,
        None => tracing::warn!(
            timeout_seconds = GRACEFUL_SHUTDOWN_TIMEOUT.as_secs(),
            "graceful shutdown deadline reached; closing remaining streaming connections"
        ),
    }
    let failed = probe_failure
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    match failed {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// remote-ops-audit W12 `#287 bulk-reads`. Beside the probe, never instead of it, and in the
/// background, since a head read that does not work costs calls, not correctness: one call per
/// provider that reads channel heads natively, none for any other.
fn check_heads_in_background(
    providers: Arc<ChatRouter>,
    channels: Vec<vibe_talk::model::ChannelInfo>,
) {
    tokio::spawn(async move {
        for check in probe::check_heads(&providers, &channels, Some(Duration::from_secs(30))).await
        {
            if check.diagnosis.is_failure() {
                tracing::warn!(
                    provider = check.key,
                    problem = check.diagnosis.headline_for(&check.provider),
                    detail = check.diagnosis.detail().unwrap_or_default(),
                    "channel heads do not work for this provider; its channels are read one \
                     by one as before, at the cost of a wasted head read each time"
                );
            } else {
                tracing::info!(
                    provider = check.key,
                    detail = check.diagnosis.detail().unwrap_or_default(),
                    "channel heads answer for this provider"
                );
            }
        }
    });
}

/// `vibe-talk glossary-report`. `discuss-glossary-preamble`.
fn glossary_report(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let Some(options) = vibe_talk::glossary::parse_glossary_report_args(args)? else {
        return Ok(());
    };
    print!("{}", vibe_talk::glossary::run_glossary_report(&options));
    Ok(())
}

/// `vibe-talk unknown-terms-report`. `discuss-unknown-terms-log`.
fn unknown_terms_report(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let Some(options) = vibe_talk::unknown_terms_log::parse_report_args(args)? else {
        return Ok(());
    };
    let now = jiff::Timestamp::now().to_string();
    println!(
        "{}",
        vibe_talk::unknown_terms_log::run_report(&options, &now)
    );
    Ok(())
}

/// `vibe-talk understanding-report`. `#3447 daily-understanding-metric`.
fn understanding_report(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let Some(options) =
        vibe_talk::understanding::parse_report_args(args).map_err(anyhow::Error::msg)?
    else {
        return Ok(());
    };
    let (records, torn) = vibe_talk::understanding::read_records_counted(&options.state_dir);
    let (lookups, lookup_torn) =
        vibe_talk::glossary_lookup_log::read_records_counted(&options.state_dir);
    print!(
        "{}",
        vibe_talk::understanding::run_report_full(
            &records,
            &lookups,
            torn,
            lookup_torn,
            options.days,
            options.day.as_deref(),
            options.json,
            options.terms,
            jiff::Timestamp::now().as_millisecond(),
        )
        .map_err(anyhow::Error::msg)?
    );
    if options.json {
        println!();
    }
    Ok(())
}

/// `vibe-talk cache-stats PATH`. `#595 cache-full-history`.
fn cache_stats(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let path = match (args.next(), args.next()) {
        (Some(flag), None) if flag == "--help" || flag == "-h" => {
            print!("{USAGE}");
            return Ok(());
        }
        (Some(path), None) => PathBuf::from(path),
        _ => anyhow::bail!("usage: vibe-talk cache-stats PATH"),
    };
    let stats = vibe_talk::cache::stats::measure(&path, jiff::Timestamp::now().as_millisecond())
        .map_err(anyhow::Error::msg)?;
    println!("{}", serde_json::to_string_pretty(&stats)?);
    Ok(())
}

/// `vibe-talk doctor`. `#1780 vibe-talk-setup-routes-and-pairing-ux`.
fn doctor(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let mut config_path: Option<PathBuf> = None;
    let mut overlays: Vec<PathBuf> = Vec::new();
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "vibe-talk doctor — check the configuration before the first start\n\n\
                     USAGE:\n    vibe-talk doctor [--config PATH] [--config-overlay PATH]...\n\n\
                     Loads the configuration exactly as the server does and prints one line per\n\
                     check (OK, WARN or FAIL) with the fix for each finding. Exits 1 while any\n\
                     FAIL remains, 0 otherwise. Makes no network call and never prints a token."
                );
                return Ok(());
            }
            "--config" => {
                config_path = Some(args.next().context("--config needs a path")?.into());
            }
            "--config-overlay" => {
                overlays.push(args.next().context("--config-overlay needs a path")?.into());
            }
            other => anyhow::bail!("unrecognized argument {other:?}; try vibe-talk doctor --help"),
        }
    }
    let config = Config::discover(config_path, overlays)?;
    let findings = vibe_talk::doctor::check(&config);
    print!("{}", vibe_talk::doctor::render(&findings));
    if vibe_talk::doctor::failed(&findings) {
        anyhow::bail!(
            "setup is not ready: fix the FAIL lines above, then run vibe-talk doctor again"
        );
    }
    Ok(())
}

/// `vibe-talk pair-link`. `#369 pairing-link`.
///
/// Standard output carries the link and its expiry and NOTHING else, so an agent can paste it
/// whole; the log goes to standard error, and only warnings unless `RUST_LOG` asks for more.
async fn pair_link(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(log_in_colour(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    let Some(options) = vibe_talk::pair_link::parse(args)? else {
        return Ok(());
    };
    let link = vibe_talk::pair_link::run(options).await?;
    println!("{}", link.link);
    println!("expires {}", link.expires_at);
    eprintln!("{}", vibe_talk::pair_link::SEND_WARNING);
    Ok(())
}

/// `vibe-talk recap`. `#717 vt-unread-recap`.
///
/// Standard output carries the recap and nothing else; diagnostics go to standard error.
async fn recap(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(log_in_colour(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    let Some(options) = vibe_talk::recap::parse(args)? else {
        return Ok(());
    };
    println!("{}", vibe_talk::recap::run(options).await?);
    Ok(())
}

/// `vibe-talk prompts`. `#1529 vibe-talk-prompts-command`. Cache-only; no server.
fn prompts(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let Some(options) = vibe_talk::prompts::parse(args)? else {
        return Ok(());
    };
    println!("{}", vibe_talk::prompts::run(options)?);
    Ok(())
}

/// `vibe-talk search`: cache-only. `#2106 vibe-talk-unified-cache-read-cli`.
///
/// Async since `#3468`, because the classification's observe calls are and
/// this is already a tokio runtime, where blocking on them would panic.
async fn search_cache(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let Some(options) = vibe_talk::read_cli::parse_search(args)? else {
        return Ok(());
    };
    println!("{}", vibe_talk::read_cli::search(options).await?);
    Ok(())
}

/// `vibe-talk threads`: cache-only. `#2106`.
async fn threads(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let Some(options) = vibe_talk::read_cli::parse_threads(args)? else {
        return Ok(());
    };
    println!("{}", vibe_talk::read_cli::threads(options).await?);
    Ok(())
}

/// `vibe-talk thread`: cache-only. `#2106`.
async fn thread(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let Some(options) = vibe_talk::read_cli::parse_thread(args)? else {
        return Ok(());
    };
    println!("{}", vibe_talk::read_cli::thread(options).await?);
    Ok(())
}

/// `vibe-talk search-server` (formerly `search`). `#1338 vibe-talk-search-cli`.
///
/// Standard output carries the hits and nothing else; diagnostics go to standard error.
async fn search(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(log_in_colour(&std::io::stderr()))
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    let Some(options) = vibe_talk::search_cli::parse(args)? else {
        return Ok(());
    };
    println!("{}", vibe_talk::search_cli::run(options).await?);
    Ok(())
}

async fn wait_for_shutdown(shutdown: &mut tokio::sync::watch::Receiver<bool>) {
    while !*shutdown.borrow() && shutdown.changed().await.is_ok() {}
}

async fn run_with_shutdown_deadline<F>(
    server: F,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    timeout: Duration,
) -> Option<F::Output>
where
    F: std::future::Future,
{
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => Some(result),
        () = async {
            wait_for_shutdown(&mut shutdown).await;
            tokio::time::sleep(timeout).await;
        } => None,
    }
}

/// Check at startup that every configured channel can actually be read, and stop the server if
/// one cannot. Returns whether the probe ran and passed.
///
/// This is the same posture the configuration already takes toward equal or short tokens: a
/// single-user tool that comes up in a state the operator did not mean is worse than one that
/// refuses and says why. The failure it exists for — a bot that was created, tokened, and
/// configured, but never added to the channel — is invisible at startup today and surfaces later
/// as an empty digest, which reads like a bug in this code.
///
/// `#718 vt-startup-probe-restart`. It runs once the server is listening, and a rate limit is
/// waited out within `patience` rather than treated as a failure: refusing on one made the
/// supervisor restart the server, whose probe spent the provider's budget again.
async fn run_startup_probe(
    chat: &dyn ChatClient,
    channels: &[vibe_talk::model::ChannelInfo],
    skip_flag: bool,
    patience: probe::RateLimitPatience,
    status: &probe::StartupStatus,
) -> anyhow::Result<bool> {
    let skip_env = std::env::var(ENV_SKIP_STARTUP_PROBE).ok();
    let checked = probe::startup_check_patiently(
        chat,
        channels,
        skip_flag,
        skip_env.as_deref(),
        patience,
        status,
    )
    .await;
    match checked {
        // Loudly, and naming which switch did it: a skipped check that says nothing is the same
        // silent start this probe was added to remove.
        probe::StartupCheck::Skipped { source } => {
            tracing::warn!(
                source,
                "SKIPPING the startup channel probe. This server has NOT checked that its bot can \
                 read the configured channels; if it cannot, reads will come back empty rather \
                 than failing."
            );
            eprintln!(
                "WARNING: startup channel probe SKIPPED via {source}; channel reachability is \
                 unverified."
            );
            Ok(false)
        }
        probe::StartupCheck::Passed(report) => {
            if report.warnings().is_empty() {
                tracing::info!("{}", report.render());
            } else {
                tracing::warn!("{}", report.render());
            }
            Ok(true)
        }
        probe::StartupCheck::Failed(report) => {
            let failed = report.failures().len().max(usize::from(report.aborted));
            // The detail goes to stderr rather than through `tracing`, because RUST_LOG is an
            // operator-settable filter and a startup refusal must not be suppressible by it. One
            // structured line still goes to the log, so `podman logs` shows why the container
            // exited without repeating the whole report twice.
            tracing::error!(
                failed,
                configured = channels.len(),
                "startup channel probe FAILED; the per-channel diagnosis is on stderr"
            );
            eprintln!("{}", report.render());
            anyhow::bail!(
                "{failed} of {} configured channel(s) could not be read; refusing to start. Fix \
                 the configuration above, or re-run with {} if you know the check is wrong.",
                channels.len(),
                probe::SKIP_FLAG
            );
        }
        probe::StartupCheck::RateLimited { report, waited } => {
            let limited = report.failures().len();
            tracing::error!(
                limited,
                configured = channels.len(),
                waited_seconds = waited.as_secs(),
                budget_seconds = patience.budget.as_secs(),
                "startup channel probe GAVE UP: the chat provider was still rate-limiting it when \
                 its wait budget ran out; the per-channel diagnosis is on stderr"
            );
            eprintln!("{}", report.render());
            anyhow::bail!(
                "{limited} of {} configured channel(s) were still rate-limited after the startup \
                 probe waited {}s of its {}s budget; stopping. Readability was never established. \
                 Raise {} (or {}) if the provider needs longer, or look for something else \
                 spending this credential's rate limit.",
                channels.len(),
                waited.as_secs(),
                patience.budget.as_secs(),
                probe::ENV_STARTUP_PROBE_WAIT,
                probe::WAIT_FLAG
            );
        }
    }
}

async fn shutdown_signal() {
    // A container stops with SIGTERM, not SIGINT. Handling only ctrl-c means every `podman stop`
    // waits out its ten-second grace period and then SIGKILLs the process, which is both slow and
    // a lie about whether shutdown was clean.
    let interrupt = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "could not install the interrupt handler");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "could not install the SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = interrupt => tracing::info!("interrupted; shutting down"),
        () = terminate => tracing::info!("terminated; shutting down"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usage_names_include_system_wherever_a_hand_written_command_takes_it() {
        // `#3468` review. The synopsis isn't exhaustive in any row — it
        // leaves the config, server and cache plumbing to each command's
        // own `--help` — but the flag that decides which messages a read
        // holds was named for the cache commands and missed for `recap`,
        // while `search-server`, which has no synopsis row at all, didn't
        // mention it in its description either. `prompts` is the one
        // command that must keep saying it takes no such flag.
        // One row of the usage: the line that opens it, plus the lines
        // indented far enough to only continue it.
        let row = |opening: &str, continuation: usize| {
            let mut lines = USAGE.lines();
            let first = lines
                .by_ref()
                .find(|line| line.starts_with(opening))
                .unwrap_or_else(|| panic!("no usage row opening {opening:?}"));
            let mut row = first.to_owned();
            for line in lines {
                if !line.starts_with(&" ".repeat(continuation)) {
                    break;
                }
                row.push_str(line);
                row.push(' ');
            }
            row
        };
        let synopsis = |name: &str| row(&format!("    vibe-talk {name}"), 21);
        for name in ["recap", "search ", "threads", "thread "] {
            assert!(
                synopsis(name).contains("[--include-system]"),
                "{name}: {}",
                synopsis(name)
            );
        }
        assert!(
            !synopsis("prompts").contains("--include-system"),
            "{}",
            synopsis("prompts")
        );

        let description = |name: &str| row(&format!("    {name}"), 26);
        assert!(
            description("recap ").contains("--include-system, which shows them tagged SYSTEM"),
            "{}",
            description("recap ")
        );
        assert!(
            description("search-server").contains("--include-system"),
            "{}",
            description("search-server")
        );
        assert!(
            description("prompts ").contains("takes no --include-system flag"),
            "{}",
            description("prompts ")
        );
    }

    #[test]
    fn the_version_line_names_the_crate_version() {
        // `#2856 visible-vibe-talk-versions`
        assert_eq!(
            version_line(),
            format!("vibe-talk {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_stream_cannot_hold_shutdown_past_the_deadline() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let serving = std::future::pending::<()>();
        let stopped = run_with_shutdown_deadline(serving, shutdown_rx, Duration::from_secs(5));
        tokio::pin!(stopped);
        assert!(shutdown_tx.send(true).is_ok());
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(stopped.await.is_none());
    }

    #[tokio::test]
    async fn a_re_key_that_fails_skips_the_sweep_and_the_next_start_retries_it() {
        // `#208 persistent-cache`, milestone `summary-keep`. The sweep after a failed re-key would
        // delete exactly the rows that could not be moved, which is the full sweep this milestone
        // exists to prevent. Skipped, they wait for the next start, which moves them.
        use vibe_talk::model::{ChannelId, MessageId};
        use vibe_talk::store::SummaryKey;
        let config = vibe_talk::testing::config();
        let summarizer = vibe_talk::summarize::fake::FakeSummarizer::new();
        let current = vibe_talk::summarize::policy_version_for(&config.summaries, &summarizer);
        let previous = vibe_talk::summarize::policy_version_v1_for(&config.summaries, &summarizer);
        let unrelated = "v1-messages-api-w3-c160-0000000000000001";
        assert_ne!(previous, unrelated);
        let key = |version: &str| SummaryKey {
            channel: ChannelId("1111111111".to_owned()),
            message: MessageId("1000000000000000100".to_owned()),
            content_hash: 7,
            version: version.to_owned(),
        };
        let store = vibe_talk::store::fake::FakeStore::new();
        for version in [previous.as_str(), unrelated] {
            store
                .cache_summary(&key(version), "somebody else's words, shortened", None)
                .await
                .expect("file");
        }
        let held = |version: String| {
            let store = &store;
            let key = key(&version);
            async move { store.cached_summary(&key).await.expect("read").is_some() }
        };

        store.fail_next("the disk is busy");
        keep_summaries_across_the_policy_change(&store, &config, &summarizer, &current).await;
        assert!(
            held(previous.clone()).await,
            "a row that was not moved went"
        );
        assert!(
            held(unrelated.to_owned()).await,
            "the sweep ran after the re-key failed"
        );
        assert!(!held(current.clone()).await);

        keep_summaries_across_the_policy_change(&store, &config, &summarizer, &current).await;
        assert!(held(current.clone()).await, "the next start did not re-key");
        assert!(!held(previous).await);
        assert!(
            !held(unrelated.to_owned()).await,
            "the next start did not sweep"
        );
    }

    #[tokio::test]
    async fn an_ordinary_server_exit_is_returned_without_waiting_for_shutdown() {
        let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let stopped = run_with_shutdown_deadline(
            std::future::ready("served"),
            shutdown_rx,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(stopped, Some("served"));
    }

    /// A stub server whose client-config a test writes, recording every
    /// path it was asked for.
    #[derive(Clone)]
    struct StubServer {
        config: serde_json::Value,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    async fn stub_answer(
        axum::extract::State(stub): axum::extract::State<StubServer>,
        uri: axum::http::Uri,
    ) -> axum::Json<serde_json::Value> {
        stub.requests
            .lock()
            .expect("requests")
            .push(uri.to_string());
        axum::Json(match uri.path() {
            "/api/v1/client-config" => stub.config.clone(),
            "/api/v1/channels" => serde_json::json!({
                "channels": [{"id": "C1", "label": "lead", "writable": false}]
            }),
            "/api/v1/channels/C1/recap" => serde_json::json!({
                "channel": {"id": "C1", "label": "lead", "writable": false},
                "window": {"since_ms": 1_700_000_000_000i64, "until_ms": 1_700_086_400_000i64},
                "counts": {"done": 0, "unread": 0, "noise": 0, "system": 0},
                "groups": [],
                "untrusted_content_notice": "third-party text"
            }),
            _ => serde_json::json!({}),
        })
    }

    #[tokio::test]
    async fn recap_refuses_an_older_server_before_asking_for_a_window() {
        // `#3468` review: the capability exists to name exactly this
        // version gap, and recap never asked. A server from before the
        // field ignores `include_system`, so the hidden default counts
        // infrastructure as unread news and the shown run prints it as
        // read state; both refuse, and the stub's request list is what
        // shows the check running before the answer rather than beside a
        // printed one.
        let dir = vibe_talk::testing::TempDir::new("recap-capability");
        let config_path = dir.path().join("app.toml");
        std::fs::write(&config_path, vibe_talk::testing::config_toml()).expect("config");
        let start = |config: serde_json::Value| async move {
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("a loopback port");
            let base = format!("http://{}", listener.local_addr().expect("an address"));
            let app = axum::Router::new()
                .fallback(stub_answer)
                .with_state(StubServer {
                    config,
                    requests: std::sync::Arc::clone(&requests),
                });
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.expect("the stub serves");
            });
            (base, requests, task)
        };
        let options = |base: &str, include_system: bool| {
            let mut args = vec![
                "--config".to_owned(),
                config_path.display().to_string(),
                "--server".to_owned(),
                base.to_owned(),
                "--hours".to_owned(),
                "24".to_owned(),
            ];
            if include_system {
                args.push("--include-system".to_owned());
            }
            vibe_talk::recap::parse(args)
                .expect("recap parses")
                .expect("no --help")
        };

        for config in [
            serde_json::json!({"version": "0.32.0"}),
            serde_json::json!({"version": "0.32.0", "system_messages_supported": false}),
        ] {
            for include_system in [false, true] {
                let (base, requests, task) = start(config.clone()).await;
                let error = vibe_talk::recap::run(options(&base, include_system))
                    .await
                    .expect_err("an older server answered")
                    .to_string();
                assert!(error.contains("system_messages_supported"), "{error}");
                assert!(error.contains("version 0.32.0"), "{error}");
                assert!(error.contains("recap won't print"), "{error}");
                assert!(
                    error.contains(if include_system {
                        "tagged SYSTEM"
                    } else {
                        "unread news"
                    }),
                    "{error}"
                );
                assert_eq!(
                    requests.lock().expect("requests").as_slice(),
                    ["/api/v1/client-config"],
                    "{config} include_system={include_system}"
                );
                task.abort();
            }
        }

        // A current server answers in both states, with the flag travelling
        // only where it was asked for.
        for include_system in [false, true] {
            let (base, requests, task) = start(serde_json::json!({
                "version": "0.33.0", "system_messages_supported": true
            }))
            .await;
            let answer = vibe_talk::recap::run(options(&base, include_system))
                .await
                .expect("a current server answers");
            assert!(answer.contains("DONE 0 · UNREAD 0"), "{answer}");
            let requests = requests.lock().expect("requests").clone();
            assert_eq!(requests[0], "/api/v1/client-config", "{requests:?}");
            let recap = requests
                .iter()
                .find(|path| path.starts_with("/api/v1/channels/C1/recap?"))
                .expect("the recap ran");
            assert_eq!(
                recap.contains("include_system=true"),
                include_system,
                "{recap}"
            );
            task.abort();
        }
    }
}
