//! Classify one `gh` command line into a request class and a token cost.
//!
//! The classifier never touches the network. It is deliberately conservative: anything it does
//! not recognise as LOCAL, READ, SEARCH or GIT_CREDENTIAL is WRITE, so an alias, an extension, a
//! new `gh` subcommand, or an unparseable command line is paced as the most expensive class.

use crate::config::Config;
use serde::{Deserialize, Serialize};

/// Request class. Each non-LOCAL class has its own token bucket and hourly window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// No GitHub network traffic (help, version, completion, local config).
    Local,
    /// Reads from the core REST or GraphQL API.
    Read,
    /// Search API reads, which GitHub limits separately and more tightly.
    Search,
    /// Anything that may create or change content, and anything unrecognised.
    Write,
    /// `gh auth git-credential get`: one per git network operation.
    GitCredential,
}

impl Class {
    /// Lower-case name used in state, config and audit records.
    pub fn name(self) -> &'static str {
        match self {
            Class::Local => "local",
            Class::Read => "read",
            Class::Search => "search",
            Class::Write => "write",
            Class::GitCredential => "git_credential",
        }
    }

    /// Every class that has a budget.
    pub const PACED: [Class; 4] = [
        Class::Read,
        Class::Search,
        Class::Write,
        Class::GitCredential,
    ];
}

/// What one `gh api` invocation will do, as far as the command line says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiCall {
    /// HTTP method, upper case (explicit `-X`, or the implied GET/POST).
    pub method: String,
    /// Endpoint with any scheme, host and leading slash removed.
    pub endpoint: String,
    /// `--paginate` or `--slurp` was given.
    pub paginate: bool,
    /// `-i/--include` was given: gh prints the response status line and headers on stdout,
    /// which the wrapper then scans for pushback.
    pub include: bool,
}

/// The classifier's verdict for one command line.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Classification {
    /// Request class.
    pub class: Class,
    /// Tokens charged against the class bucket and hourly window.
    pub cost: u32,
    /// Top-level command (`pr`, `api`, ...), or empty for a bare `gh`.
    pub family: String,
    /// Subcommand (`comment`, `view`, ...), when the family has subcommands.
    pub sub: Option<String>,
    /// Short command description for messages and audit (`pr comment`, `api GET repos/o/r`).
    pub command: String,
    /// Why this class was chosen.
    pub reason: String,
    /// Loud warnings to print before the call (expensive pagination, watch loops).
    pub warnings: Vec<String>,
    /// When set, the call must be refused before it reaches GitHub (exit 64).
    pub refusal: Option<String>,
    /// Details of a `gh api` call.
    pub api: Option<ApiCall>,
    /// Index in the argument vector where the arguments after the command words begin.
    pub rest_start: usize,
    /// Wall-clock bound for a polling command (watch loops). The wrapper kills the child when it
    /// runs this long, so a loop can never poll beyond the tokens it was charged.
    pub deadline_secs: Option<f64>,
    /// The command line is not a complete built-in command: an alias, an extension, a
    /// passthrough command (`extension exec`, `copilot`), an unknown subcommand beneath a group
    /// (`issue publish`), or an unrecognised flag before the command was complete. Every later
    /// argument is opaque: inspected as possible body text and redacted in the audit.
    pub opaque: bool,
    /// Set when an admin-only `gh api` call is admitted by the host-local allowlist
    /// (see [`crate::admin_allow`]); the wrapper logs it and prints a one-line notice.
    pub admin_allow: Option<crate::admin_allow::AdminAllow>,
}

/// READ tokens charged for `gh status`: the default READ burst, the most one call may cost.
pub const STATUS_COST: u32 = 10;

const LOCAL_FAMILIES: &[&str] = &[
    "completion",
    "config",
    "alias",
    "help",
    "version",
    "accessibility",
    "a11y",
    "actions",
    "environment",
    "exit-codes",
    "formatting",
    "mintty",
    "reference",
    "telemetry",
    "licenses",
];

/// Families whose second word is an argument, not a subcommand.
const NO_SUB_FAMILIES: &[&str] = &[
    "api",
    "browse",
    "status",
    "completion",
    "version",
    "credits",
    "help",
    "accessibility",
    "a11y",
    "actions",
    "environment",
    "exit-codes",
    "formatting",
    "mintty",
    "reference",
    "telemetry",
    "licenses",
];

fn normalize_sub(sub: &str) -> &str {
    match sub {
        "ls" => "list",
        "co" => "checkout",
        "new" => "create",
        "rm" => "delete",
        other => other,
    }
}

/// READ subcommands per family (after alias normalisation).
fn read_subs(family: &str) -> &'static [&'static str] {
    match family {
        "pr" => &["view", "list", "status", "checks", "diff", "checkout"],
        "issue" => &["view", "list", "status"],
        "run" => &["view", "list", "download", "watch"],
        "workflow" => &["view", "list"],
        "repo" => &[
            "view",
            "list",
            "clone",
            "set-default",
            "gitignore",
            "license",
            "read-dir",
            "read-file",
        ],
        // The newer families the tree already modelled while the costs
        // didn't: a discussion list or view and a skill list or preview
        // charged the WRITE bucket, and their `-L` bought one token
        // however much it asked for. `skill search` isn't here, since it
        // searches and classify_inner prices it as SEARCH beside
        // `extension search`.
        "discussion" => &["view", "list"],
        "skill" => &["list", "preview"],
        "release" => &["view", "list", "download", "verify", "verify-asset"],
        "label" => &["list"],
        "gist" => &["view", "list", "clone"],
        "secret" => &["list"],
        "variable" => &["list", "get"],
        "cache" => &["list"],
        "ssh-key" | "gpg-key" => &["list"],
        "org" => &["list"],
        "project" => &["view", "list", "field-list", "item-list"],
        "ruleset" => &["view", "list", "check"],
        "attestation" => &["verify", "download", "trusted-root"],
        "codespace" => &["view", "list", "logs"],
        "extension" => &["list", "browse"],
        "agent-task" => &["view", "list"],
        _ => &[],
    }
}

/// Families whose arguments the body scan may read with a table rather
/// than as opaque text (see [`is_unknown_command`]). The empty family is
/// a bare `gh --help`.
///
/// The list is explicit, and it deliberately doesn't derive from
/// [`read_subs`]. Pricing `discussion list` or `skill preview` as the
/// read it is says nothing about where a discussion create keeps its
/// body, so letting a new read promote its whole family here would
/// have quietly stopped the scan inspecting every argument of its
/// writes and stopped the audit replacing them with `<arg>`. A family
/// joins this list when somebody models its body flags, not when
/// somebody prices one of its reads.
fn is_known_family(family: &str) -> bool {
    family.is_empty()
        || LOCAL_FAMILIES.contains(&family)
        || NO_SUB_FAMILIES.contains(&family)
        || matches!(
            family,
            "agent-task"
                | "attestation"
                | "auth"
                | "cache"
                | "codespace"
                | "extension"
                | "gist"
                | "gpg-key"
                | "issue"
                | "label"
                | "org"
                | "pr"
                | "project"
                | "release"
                | "repo"
                | "ruleset"
                | "run"
                | "search"
                | "secret"
                | "ssh-key"
                | "variable"
                | "workflow"
        )
}

fn is_flag(token: &str) -> bool {
    token.len() > 1 && token.starts_with('-')
}

/// A command word as anything shown or stored may carry it: the word
/// itself when it has the shape of one (letters, digits, `-`, `_` and
/// `.`, the last for an extension named like a domain), and
/// `<command>` otherwise. An opaque word is whatever the caller
/// spelled where a command belongs, and an alias name is whatever
/// gh's configuration holds, so a word carrying `@`, `/`, `:` or `=`
/// could be a credential in a URL rather than a command at all. The
/// command field reaches the audit, the state file, a cooldown, the
/// drainer's own command line and most refusal banners, which is why
/// it's cleaned here at its source instead of at one of those sinks.
pub(crate) fn shown_command_word(word: &str) -> &str {
    let plausible = !word.is_empty()
        && word.len() <= 64
        && word
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if plausible {
        word
    } else {
        "<command>"
    }
}

/// How a node of gh's command tree treats the word that follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    /// A command group such as `pr` or `repo autolink`: not runnable. A word that is not one of
    /// its subcommands names a user alias, because gh adds an alias such as `issue publish` as a
    /// child of the group it extends (or it names a gh command this table does not know).
    Group,
    /// A runnable command: a word after it is an argument.
    Leaf,
    /// A runnable command that also has subcommands (`codespace ports`): a known subcommand
    /// descends, any other word is an argument of the command itself.
    RunnableGroup,
    /// A help topic such as `environment`: not runnable and without subcommands, so a word after
    /// it can only name an alias.
    Topic,
    /// A command that turns flag parsing off and hands every later argument to another program
    /// (`extension exec`, `copilot`). Its arguments are opaque, like an alias's.
    Passthrough,
}

/// One command in gh's command tree.
struct Node {
    name: &'static str,
    aliases: &'static [&'static str],
    kind: NodeKind,
    children: &'static [Node],
}

const fn node(
    name: &'static str,
    aliases: &'static [&'static str],
    kind: NodeKind,
    children: &'static [Node],
) -> Node {
    Node {
        name,
        aliases,
        kind,
        children,
    }
}

const fn leaf(name: &'static str) -> Node {
    node(name, &[], NodeKind::Leaf, &[])
}

/// A runnable command with cobra aliases, such as `list` (`ls`).
const fn leaf_a(name: &'static str, aliases: &'static [&'static str]) -> Node {
    node(name, aliases, NodeKind::Leaf, &[])
}

const fn group(
    name: &'static str,
    aliases: &'static [&'static str],
    children: &'static [Node],
) -> Node {
    node(name, aliases, NodeKind::Group, children)
}

const fn topic(name: &'static str, aliases: &'static [&'static str]) -> Node {
    node(name, aliases, NodeKind::Topic, &[])
}

const LS: &[&str] = &["ls"];
const NEW: &[&str] = &["new"];

/// gh 2.104.0's built-in command tree, with cobra's own aliases (`ls`, `co`, `new`, `cs`, ...).
/// Taken from `gh help reference` and gh's hidden commands. A command that is missing here is
/// treated as opaque (WRITE, every argument inspected and redacted), which covers its pacing
/// and not its identity: the wrapper can judge `$GH_REPO` and a `--repo` value on an opaque
/// line, while the command's own positional or flag URL naming a same-family host would still
/// reach gh with the configured token. An omission can therefore cost protection, which is
/// what `issue artifact` did before it stood here, so this tree has to keep up with gh. A group
/// listed as a runnable command would let an alias beneath it pass as that command's argument,
/// so every command with subcommands is a group.
const ROOT: &[Node] = &[
    group(
        "agent-task",
        &["agent-tasks", "agent", "agents"],
        &[leaf("create"), leaf("list"), leaf("view")],
    ),
    group(
        "alias",
        &[],
        &[
            leaf("delete"),
            leaf("import"),
            leaf_a("list", LS),
            leaf("set"),
        ],
    ),
    leaf("api"),
    group(
        "attestation",
        &["at"],
        &[leaf("download"), leaf("trusted-root"), leaf("verify")],
    ),
    group(
        "auth",
        &[],
        &[
            leaf("login"),
            leaf("logout"),
            leaf("refresh"),
            leaf("setup-git"),
            leaf("status"),
            leaf("switch"),
            leaf("token"),
            leaf("git-credential"),
        ],
    ),
    leaf("browse"),
    group("cache", &[], &[leaf("delete"), leaf_a("list", LS)]),
    group(
        "codespace",
        &["cs"],
        &[
            leaf("code"),
            leaf("cp"),
            leaf("create"),
            leaf("delete"),
            leaf("edit"),
            leaf("jupyter"),
            leaf_a("list", LS),
            leaf("logs"),
            node(
                "ports",
                &[],
                NodeKind::RunnableGroup,
                &[leaf("forward"), leaf("visibility")],
            ),
            leaf("rebuild"),
            leaf("ssh"),
            leaf("stop"),
            leaf("view"),
        ],
    ),
    leaf("completion"),
    group(
        "config",
        &[],
        &[
            leaf("clear-cache"),
            leaf("get"),
            leaf_a("list", LS),
            leaf("set"),
        ],
    ),
    node("copilot", &[], NodeKind::Passthrough, &[]),
    group(
        "discussion",
        &[],
        &[
            leaf("comment"),
            leaf("create"),
            leaf("edit"),
            leaf_a("list", LS),
            leaf("view"),
        ],
    ),
    group(
        "extension",
        &["extensions", "ext"],
        &[
            leaf("browse"),
            leaf("create"),
            node("exec", &[], NodeKind::Passthrough, &[]),
            leaf("install"),
            leaf_a("list", LS),
            leaf_a("remove", &["uninstall"]),
            leaf("search"),
            leaf("upgrade"),
        ],
    ),
    group(
        "gist",
        &[],
        &[
            leaf("clone"),
            leaf_a("create", NEW),
            leaf("delete"),
            leaf("edit"),
            leaf_a("list", LS),
            leaf("rename"),
            leaf("view"),
        ],
    ),
    group(
        "gpg-key",
        &[],
        &[leaf("add"), leaf("delete"), leaf_a("list", LS)],
    ),
    group(
        "issue",
        &[],
        &[
            group(
                "artifact",
                &[],
                &[
                    leaf_a("create", NEW),
                    leaf("delete"),
                    leaf("download"),
                    leaf("edit"),
                    leaf_a("list", LS),
                    leaf("view"),
                ],
            ),
            leaf("close"),
            leaf("comment"),
            leaf_a("create", NEW),
            leaf("delete"),
            leaf("develop"),
            leaf("edit"),
            leaf_a("list", LS),
            leaf("lock"),
            leaf("pin"),
            leaf("reopen"),
            leaf("status"),
            leaf("transfer"),
            leaf("unlock"),
            leaf("unpin"),
            leaf("view"),
        ],
    ),
    group(
        "label",
        &[],
        &[
            leaf("clone"),
            leaf("create"),
            leaf("delete"),
            leaf("edit"),
            leaf_a("list", LS),
        ],
    ),
    leaf("licenses"),
    group("org", &[], &[leaf_a("list", LS)]),
    group(
        "pr",
        &[],
        &[
            leaf_a("checkout", &["co"]),
            leaf("checks"),
            leaf("close"),
            leaf("comment"),
            leaf_a("create", NEW),
            leaf("diff"),
            leaf("edit"),
            leaf_a("list", LS),
            leaf("lock"),
            leaf("merge"),
            leaf("ready"),
            leaf("reopen"),
            leaf("revert"),
            leaf("review"),
            leaf("status"),
            leaf("unlock"),
            leaf("update-branch"),
            leaf("view"),
        ],
    ),
    group("preview", &[], &[leaf("prompter")]),
    group(
        "project",
        &[],
        &[
            leaf("close"),
            leaf("copy"),
            leaf("create"),
            leaf("delete"),
            leaf("edit"),
            leaf("field-create"),
            leaf("field-delete"),
            leaf("field-list"),
            leaf("item-add"),
            leaf("item-archive"),
            leaf("item-create"),
            leaf("item-delete"),
            leaf("item-edit"),
            leaf("item-list"),
            leaf("link"),
            leaf_a("list", LS),
            leaf("mark-template"),
            leaf("unlink"),
            leaf("view"),
        ],
    ),
    group(
        "release",
        &[],
        &[
            leaf_a("create", NEW),
            leaf("delete"),
            leaf("delete-asset"),
            leaf("download"),
            leaf("edit"),
            leaf_a("list", LS),
            leaf("upload"),
            leaf("verify"),
            leaf("verify-asset"),
            leaf("view"),
        ],
    ),
    group(
        "repo",
        &[],
        &[
            leaf("archive"),
            group(
                "autolink",
                &[],
                &[
                    leaf_a("create", NEW),
                    leaf("delete"),
                    leaf_a("list", LS),
                    leaf("view"),
                ],
            ),
            leaf("clone"),
            leaf_a("create", NEW),
            leaf("delete"),
            group(
                "deploy-key",
                &[],
                &[leaf("add"), leaf("delete"), leaf_a("list", LS)],
            ),
            leaf("edit"),
            leaf("fork"),
            group("gitignore", &[], &[leaf_a("list", LS), leaf("view")]),
            group("license", &[], &[leaf_a("list", LS), leaf("view")]),
            leaf_a("list", LS),
            leaf("read-dir"),
            leaf("read-file"),
            leaf("rename"),
            leaf("set-default"),
            leaf("sync"),
            leaf("unarchive"),
            leaf("view"),
        ],
    ),
    group(
        "ruleset",
        &["rs"],
        &[leaf("check"), leaf_a("list", LS), leaf("view")],
    ),
    group(
        "run",
        &[],
        &[
            leaf("cancel"),
            leaf("delete"),
            leaf("download"),
            leaf_a("list", LS),
            leaf("rerun"),
            leaf("view"),
            leaf("watch"),
        ],
    ),
    group(
        "search",
        &[],
        &[
            leaf("code"),
            leaf("commits"),
            leaf("issues"),
            leaf("prs"),
            leaf("repos"),
        ],
    ),
    group(
        "secret",
        &[],
        &[
            leaf_a("delete", &["remove"]),
            leaf_a("list", LS),
            leaf("set"),
        ],
    ),
    group(
        "skill",
        &["skills"],
        &[
            leaf_a("install", &["add"]),
            leaf_a("list", LS),
            leaf_a("preview", &["show"]),
            leaf("publish"),
            leaf("search"),
            leaf("update"),
        ],
    ),
    group(
        "ssh-key",
        &[],
        &[leaf("add"), leaf("delete"), leaf_a("list", LS)],
    ),
    leaf("status"),
    group(
        "variable",
        &[],
        &[
            leaf_a("delete", &["remove"]),
            leaf("get"),
            leaf_a("list", LS),
            leaf("set"),
        ],
    ),
    group(
        "workflow",
        &[],
        &[
            leaf("disable"),
            leaf("enable"),
            leaf_a("list", LS),
            leaf("run"),
            leaf("view"),
        ],
    ),
    // Hidden runnable commands. Cobra adds the two completion commands
    // after gh loads aliases; alias.rs keeps its doubt for an alias of
    // either name before it consults this tree.
    leaf("credits"),
    leaf("version"),
    leaf("help"),
    leaf("__complete"),
    leaf("__completeNoDesc"),
    // Help topics.
    topic("accessibility", &["a11y"]),
    topic("actions", &[]),
    topic("environment", &[]),
    topic("exit-codes", &[]),
    topic("formatting", &[]),
    topic("mintty", &[]),
    topic("reference", &[]),
    topic("telemetry", &[]),
];

/// The command words at the front of a `gh` argument vector, found by walking [`ROOT`].
struct Lead {
    /// Canonical command words (`pr checkout` for `pr co`), plus the operation word of
    /// `auth git-credential`. An alias or extension name is not included (see `opaque_word`).
    words: Vec<String>,
    /// Index in the argument vector where the arguments after the command begin. For an alias
    /// or extension, that is just after its name.
    rest: usize,
    /// The first flag the walk did not recognise, when it stopped there.
    unknown_flag: Option<String>,
    /// The command line is not a complete built-in command whose flags gh-paced models: an
    /// alias or extension name, a passthrough command, or an unrecognised flag before the
    /// command was complete. Its arguments are opaque.
    opaque: bool,
    /// The word that named an alias, extension or unknown command.
    opaque_word: Option<String>,
    /// The walk ended on a command group without choosing a subcommand (gh prints help).
    bare_group: bool,
    /// Every `-R`/`--repo` value standing before the command was complete,
    /// where the walk had to skip the flag to find the command words.
    repo_values: Vec<String>,
    /// Why the lead can't run: a help or version value isn't a boolean
    /// gh can parse, an empty token or `-` stands before the command was
    /// complete (cobra skips both while it looks for the command), or a
    /// bare `--version` stands below the root, where cobra may give it
    /// the next word as a value. A caller value never stands here.
    refusal: Option<String>,
    /// What the last valid help flag in the lead said, read where the walk
    /// itself found it, so a `--repo -h` value isn't mistaken for one.
    help: Option<bool>,
    /// Why an `auth git-credential` operation can't run, when its
    /// arguments didn't read as one operation and nothing else.
    credential_refusal: Option<String>,
}

/// A boolean flag cobra adds around the command words, in every spelling
/// pflag accepts: `--help`, `--help=false`, `-h=0`, and the root's
/// `--version[=true|false]` beside them. Returns the name and what pflag
/// would read, where `None` is a value gh can't parse. A shorthand only
/// counts with `-h`, and a value flag's `=` form never lands here.
pub(crate) fn lead_bool(t: &str) -> Option<(&'static str, Option<bool>)> {
    for (name, spellings) in [
        ("help", &["--help", "-h"][..]),
        ("version", &["--version"][..]),
    ] {
        for spelling in spellings {
            if t == *spelling {
                return Some((name, Some(true)));
            }
            if let Some(v) = t
                .strip_prefix(spelling)
                .and_then(|rest| rest.strip_prefix('='))
            {
                return Some((name, crate::guard::parse_go_bool(v)));
            }
        }
    }
    None
}

/// The operation of `auth git-credential`, read the way pflag reads its
/// arguments: valid help booleans and a real `--` may stand around it, and
/// the first positional is the operation. Accepting only an immediate
/// non-flag word made `auth git-credential -- get` an ordinary WRITE, so
/// git's request on stdin never got judged at all. An unknown flag, an
/// unparsable help value, a missing or unknown operation, and any extra
/// positional refuse instead, without naming a value nobody modelled.
/// Returns a known operation, where the arguments after it begin in
/// `rest`, the refusal when there is one, and what its last valid help
/// flag said, since that flag stands inside the lead's rest and a later
/// false there must cancel an earlier true.
fn credential_operation(rest: &[String]) -> (Option<String>, usize, Option<String>, Option<bool>) {
    let mut positionals: Vec<(usize, &str)> = Vec::new();
    let mut refusal: Option<String> = None;
    let mut flags_end = false;
    let mut help = None;
    for (n, t) in rest.iter().enumerate() {
        let t = t.as_str();
        if !flags_end && t == "--" {
            flags_end = true;
            continue;
        }
        if !flags_end && is_flag(t) {
            match lead_bool(t) {
                Some(("help", Some(on))) => help = Some(on),
                Some(("help", None)) => {
                    refusal.get_or_insert(
                        "`gh auth git-credential`: --help takes true or false, so gh-paced \
                         can't tell which operation it would run"
                            .to_string(),
                    );
                }
                _ => {
                    refusal.get_or_insert(format!(
                        "`gh auth git-credential`: {} isn't a flag gh-paced knows for this \
                         command, so it can't tell which operation it would run",
                        flag_name(t)
                    ));
                }
            }
            continue;
        }
        positionals.push((n, t));
    }
    if positionals.len() > 1 {
        refusal.get_or_insert(
            "`gh auth git-credential` takes one operation and no other arguments, so \
             gh-paced won't guess which word git meant"
                .to_string(),
        );
    }
    let Some((at, op)) = positionals.first().copied() else {
        refusal.get_or_insert(
            "`gh auth git-credential` needs an operation (get, store or erase)".to_string(),
        );
        return (None, 0, refusal, help);
    };
    if matches!(op, "get" | "store" | "erase") {
        (Some(op.to_string()), at + 1, refusal, help)
    } else {
        refusal.get_or_insert(
            "`gh auth git-credential` names an operation gh-paced doesn't know; it only \
             answers get, store and erase"
                .to_string(),
        );
        (None, at + 1, refusal, help)
    }
}

/// Walk gh's command tree the way cobra's `Find` does, skipping the flags gh-paced knows can
/// appear before the command words (`-R/--repo VALUE`, `--help`, `-h`, `--version`).
///
/// Cobra strips a flag carrying `=` without looking at its value, so
/// `--help=false auth setup-git` finds `auth setup-git` exactly as the
/// bare line does, and `-h=false`, `--help=0` and `pr --help=false view`
/// behave the same. Matching only the exact tokens made every one of
/// those lines opaque: nothing was judged, and the setup-git, the
/// identity `config get` and the same-family clone all reached gh with
/// the proved credential. The alias walk already stripped them this way;
/// this one now agrees with it.
fn lead(args: &[String]) -> Lead {
    let mut words: Vec<String> = Vec::new();
    let mut children: &[Node] = ROOT;
    // The root behaves as a group: an unknown first word is an alias or an extension.
    let mut kind = NodeKind::Group;
    let mut i = 0;
    let mut unknown_flag = None;
    let mut opaque = false;
    let mut opaque_word = None;
    let mut repo_values = Vec::new();
    let mut refusal = None;
    let mut help = None;
    let mut credential_refusal = None;
    while i < args.len() {
        let t = args[i].as_str();
        // Every iteration runs before the command is complete, because
        // a leaf and a passthrough both break at once. Cobra's
        // stripFlags skips the empty token and anything starting with
        // `-`, and treats `--version` as a boolean only at the root
        // (see alias::first_words), so reading any of these as a
        // command word, or skipping `--version` below the root, walks
        // to a different command than gh would run:
        // `pr "" view <tenant>` and `skill --version list install ...`
        // both ran unjudged that way. Refusing is the bargain the
        // unknown-flag refusal already makes. Nothing after a leaf
        // reaches this loop, so `--body -`, `gist create -` and a
        // search for `""` keep working, and a `-` the walk took as a
        // `--repo` value was consumed below before it could stand here.
        if t.is_empty() || t == "-" {
            refusal.get_or_insert(
                "an empty argument or `-` stands before the command was complete, and \
                 cobra skips it while it looks for the command, so gh-paced can't tell \
                 which command gh would run or judge its targets; put it after the \
                 command, where gh-paced reads it as an argument"
                    .to_string(),
            );
            break;
        }
        if t == "--version" && !words.is_empty() {
            refusal.get_or_insert(
                "a bare `--version` stands below the root, where cobra doesn't know it \
                 as a boolean and may give it the next word as a value, so gh-paced \
                 can't tell which command gh would run; put `--version` after the \
                 command, or run `gh --version` on its own"
                    .to_string(),
            );
            break;
        }
        if is_flag(t) {
            if t == "-R" || t == "--repo" {
                if let Some(v) = args.get(i + 1) {
                    repo_values.push(v.clone());
                }
                i += 2;
                continue;
            }
            if let Some(v) = t.strip_prefix("--repo=") {
                repo_values.push(v.to_string());
                i += 1;
                continue;
            }
            if t.starts_with("-R") && t.len() > 2 {
                let v = &t[2..];
                repo_values.push(v.strip_prefix('=').unwrap_or(v).to_string());
                i += 1;
                continue;
            }
            if let Some((name, value)) = lead_bool(t) {
                match value {
                    Some(on) => {
                        if name == "help" {
                            help = Some(on);
                        }
                    }
                    None => {
                        // Cobra strips the token while it looks for the
                        // command, and pflag then rejects the value. The
                        // value may be a secret somebody spelled there,
                        // so only the flag's name stands in the refusal.
                        refusal.get_or_insert(format!(
                            "--{name} takes true or false, so gh-paced can't tell what \
                             gh would run; spell it --{name}, --{name}=true or \
                             --{name}=false"
                        ));
                    }
                }
                i += 1;
                continue;
            }
            // Before the command is complete, an unknown flag may take
            // the next word as its value, so what follows cannot be
            // read as command words. A runnable group needs one more
            // question first, because the flag may belong to the group
            // itself (`codespace ports -c name`): cobra's own model
            // says which word it could take next, and only a reading
            // that names a child (`ports --bogus=x forward`, where
            // cobra strips the `=` flag and finds `forward`) makes the
            // line one this walk didn't find. `-c`/`--codespace` take
            // a value here, so a codespace actually named `forward`
            // isn't a false refusal, and `--` ends cobra's search, so
            // `ports -- forward` still runs as `ports`.
            let descends = kind != NodeKind::RunnableGroup
                || crate::alias::first_words(&args[i..], false, &["-c", "--codespace"])
                    .into_iter()
                    .flatten()
                    .any(|at| {
                        let w = args[i + at].as_str();
                        children
                            .iter()
                            .any(|n| n.name == w || n.aliases.contains(&w))
                    });
            if descends {
                unknown_flag = Some(t.to_string());
                opaque = true;
            }
            break;
        }
        match children
            .iter()
            .find(|n| n.name == t || n.aliases.contains(&t))
        {
            Some(n) => {
                words.push(n.name.to_string());
                i += 1;
                kind = n.kind;
                children = n.children;
                match n.kind {
                    NodeKind::Passthrough => {
                        opaque = true;
                        break;
                    }
                    NodeKind::Leaf => {
                        if words == ["auth", "git-credential"] {
                            let (op, after, why, said) = credential_operation(&args[i..]);
                            credential_refusal = why;
                            if said.is_some() {
                                help = said;
                            }
                            if let Some(op) = op {
                                words.push(op);
                            }
                            i += after;
                        }
                        break;
                    }
                    NodeKind::Group | NodeKind::RunnableGroup | NodeKind::Topic => {}
                }
            }
            None if kind == NodeKind::RunnableGroup => break,
            None => {
                opaque = true;
                opaque_word = Some(t.to_string());
                i += 1;
                break;
            }
        }
    }
    let rest = i.min(args.len());
    Lead {
        bare_group: !opaque && kind == NodeKind::Group && !words.is_empty() && rest == args.len(),
        words,
        rest,
        unknown_flag,
        opaque,
        opaque_word,
        repo_values,
        refusal,
        help,
        credential_refusal,
    }
}

/// Every `--repo` value standing before the command was complete.
pub(crate) fn lead_repo_values(args: &[String]) -> Vec<String> {
    lead(args).repo_values
}

/// The built-in command named `word` beneath the built-in command path `path` (canonical names,
/// empty for the root), as cobra's `findNext` matches it (name or cobra alias, exact case).
/// Returns its canonical name and whether gh can add a user alias beneath it: only commands
/// that are not runnable (a group or a help topic) take aliases. `None`: `path` is not a
/// built-in path, or `word` is not one of its built-in children.
pub fn builtin_child(path: &[&str], word: &str) -> Option<(&'static str, bool)> {
    let mut children: &[Node] = ROOT;
    for p in path {
        children = children.iter().find(|n| n.name == *p)?.children;
    }
    children
        .iter()
        .find(|n| n.name == word || n.aliases.contains(&word))
        .map(|n| (n.name, matches!(n.kind, NodeKind::Group | NodeKind::Topic)))
}

/// Help turned on in the lead, or as the first flag after nothing but
/// bare words, with nothing later turning it off.
///
/// Pflag's last occurrence wins. In the lead the walk knows exactly
/// which tokens were help flags, because it skipped every `--repo`
/// value itself, so the last of them decides there:
/// `--help=false --help=true auth switch` prints help, while
/// `--help --help=false auth setup-git` runs the command. Past the
/// command help turned off may still stand anywhere flags stand, so
/// any such token that isn't plainly on cancels the reading: one
/// standing where a body belongs only costs the caller a charged
/// call gh then answers with help, while the other reading would let a
/// refused command run local and unjudged. Help turned on only in the
/// rest (`auth status --active --help`) still doesn't count, for the
/// same reason. Turning it on through the shorthand is narrower,
/// because `-h` is also a hostname on a leaf: a bare `-h` counts only
/// as the last token, and `-h=true` only before the command was
/// complete. Turning it off can't be that narrow. On a command where
/// `-h` is cobra's help rather than a value, `--help=true auth switch
/// -h=false` runs the switch, and reading only `--help=` in the rest
/// called that local and judged nothing. So `-h=` with anything but a
/// true literal cancels too, bundled behind other letters or not, and
/// a hostname spelled `-h=false` merely pays for a paced call.
fn cancels_help(t: &str) -> bool {
    if let Some(v) = t.strip_prefix("--help=") {
        return crate::guard::parse_go_bool(v) != Some(true);
    }
    let Some(short) = t.strip_prefix('-') else {
        return false;
    };
    if short.starts_with('-') {
        return false;
    }
    // Pflag reads a shorthand group letter by letter and gives what
    // follows `=` to the last of them, so `-ah=0` is a help value
    // exactly as `-h=0` is. An earlier value letter would take the
    // rest instead (`-Rh=false` is a repository), but the walk can't
    // tell those apart here and cancelling is the safe reading.
    match short.split_once('=') {
        Some((letters, v)) => {
            letters.ends_with('h')
                && letters.chars().all(|c| c.is_ascii_alphanumeric())
                && crate::guard::parse_go_bool(v) != Some(true)
        }
        None => false,
    }
}

fn is_help_request(args: &[String], lead: &Lead) -> bool {
    let lead_rest = lead.rest;
    match lead.help {
        Some(true) => {
            return !args[lead_rest.min(args.len())..]
                .iter()
                .any(|t| cancels_help(t));
        }
        Some(false) => return false,
        None => {}
    }
    let Some(idx) = args.iter().position(|t| is_flag(t)) else {
        return false;
    };
    let first = args[idx].as_str();
    let on = first == "--help"
        || first
            .strip_prefix("--help=")
            .is_some_and(|v| crate::guard::parse_go_bool(v) == Some(true))
        || (first == "-h" && idx + 1 == args.len())
        || (idx < lead_rest
            && first
                .strip_prefix("-h=")
                .is_some_and(|v| crate::guard::parse_go_bool(v) == Some(true)));
    // The same cancellation as the lead branch, wherever the token
    // stands: `config get oauth_token --help -h=false` had the same
    // gap, with the help merely spelled after the command words.
    on && !args
        .iter()
        .enumerate()
        .any(|(n, t)| n != idx && cancels_help(t))
}

/// Every value of a flag given as `-X v`, `-Xv`, `-X=v`, `--long v` or `--long=v`, in order,
/// including a shorthand inside a group such as `-dL1000`.
///
/// gh (pflag) lets the last occurrence of a scalar flag win. Callers that turn a value into a
/// cost or a limit take the most conservative of all occurrences instead, so the answer does not
/// depend on which occurrence gh honours.
///
/// The result is a superset of what pflag would read. In a group, pflag consumes boolean
/// shorthands one letter at a time until it meets a shorthand that takes a value, which then
/// takes the rest of the token (or the next argument). gh-paced does not know every command's
/// boolean letters, so it treats every letter as possibly boolean and keeps scanning, stopping
/// only at `=` (pflag gives the rest of the token to the letter before it) and at `R`, the global
/// `--repo` shorthand, which always takes a value. Nor does it know which other flags take a
/// value, so a token it reads as a value is still examined as a flag in its own right: in
/// `--label -dL --limit 1000`, gh reads `-dL` as the label, and gh-paced records both `--limit`
/// (from `-dL`) and `1000`. A wrong guess can only add a candidate, never hide one; callers
/// choose the most conservative candidate.
///
/// For the same reason a `--` does not stop the scan. gh reads `--` as the end of the flags
/// only when no flag before it takes it as a value: in `pr list --label -- --limit 1000`, `--`
/// is the label and gh fetches 1000 items. Values after a real `--` are positional arguments,
/// so reading them can only add a candidate.
pub(crate) fn flag_values<'a>(rest: &'a [String], short: Option<char>, long: &str) -> Vec<&'a str> {
    let long_eq = format!("{long}=");
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].as_str();
        if t == long {
            if let Some(v) = rest.get(i + 1) {
                out.push(v.as_str());
            }
            i += 1;
            continue;
        }
        if let Some(v) = t.strip_prefix(long_eq.as_str()) {
            out.push(v);
            i += 1;
            continue;
        }
        if let (Some(c), Some(group)) = (short, t.strip_prefix('-')) {
            if !group.is_empty() && !group.starts_with('-') {
                match short_group_value(group, c) {
                    GroupValue::Attached(v) => out.push(v),
                    GroupValue::Next => {
                        if let Some(v) = rest.get(i + 1) {
                            out.push(v.as_str());
                        }
                    }
                    GroupValue::Absent => {}
                }
            }
        }
        i += 1;
    }
    out
}

/// What a shorthand group (the token without its leading `-`) says about one value shorthand.
#[derive(Debug, PartialEq, Eq)]
enum GroupValue<'a> {
    /// The letter is not in the group, or pflag would not read it as a flag.
    Absent,
    /// The letter takes the rest of the token (`-L100`, `-dL100`, `-L=100`).
    Attached(&'a str),
    /// The letter ends the token and takes the next argument (`-L 100`, `-dL 100`).
    Next,
}

fn short_group_value(group: &str, target: char) -> GroupValue<'_> {
    for (idx, ch) in group.char_indices() {
        if ch == target {
            let after = &group[idx + ch.len_utf8()..];
            let after = after.strip_prefix('=').unwrap_or(after);
            return if after.is_empty() {
                GroupValue::Next
            } else {
                GroupValue::Attached(after)
            };
        }
        if ch == '=' || ch == 'R' {
            return GroupValue::Absent;
        }
    }
    GroupValue::Absent
}

/// Every occurrence of a flag that sets a price, as its value or `None` when the flag
/// ends the line and no value stands there.
///
/// [`flag_values`] answers which values a line names, which is the right question for a
/// repository and the wrong one for a cost: `pr list -L` named no value at all, so the
/// scan dropped the flag whole and the list cost one token, and `-L= 100` read as a
/// limit of 100 although the `=` had already given the flag an empty value. A priced
/// flag therefore keeps its occurrence whatever stands there — missing, empty, or a
/// word the superset scan may have taken from another flag's value — and the caller
/// that can't price one of them refuses rather than guessing which reading gh took.
///
/// Inside a shorthand group the scan isn't a superset any more,
/// because the guard's arity tables know which letters this priced
/// command is known to give a value, browse's optional `-c` included,
/// and pflag gives such a letter the rest of the token. That's a
/// narrower question than the target parser asks the same tables,
/// since a `-b` standing on a read should still take its token there
/// without being allowed to hide a limit here. Scanning on past a
/// known letter refused ordinary lines whose attached value began
/// with `L`: `pr list
/// -lLTS` is a label, `issue list -aLinus` an assignee, `run list
/// -bLTS` and `browse -bL0` branches, `browse -cL0` a commit,
/// `status -eL0/x` an exclusion and `codespace ports -cL0` a
/// codespace, and none of them carries a limit. A letter this command
/// doesn't have still doesn't stop the scan, however well some other
/// command knows it, since `pr list -bL100000` put a limit behind a
/// letter only a body or a branch elsewhere could have taken. A token
/// standing as another flag's separate value is still examined in its
/// own right, which is where the superset bargain above still earns
/// its keep.
fn priced_flag_values<'a>(
    c: &Classification,
    rest: &'a [String],
    short: Option<char>,
    long: &str,
) -> Vec<Option<&'a str>> {
    let long_eq = format!("{long}=");
    // The command's letters, found once rather than for every
    // letter of every token on the line.
    let priced = crate::guard::priced_short_values(c);
    let mut out = Vec::new();
    for (i, t) in rest.iter().enumerate() {
        let t = t.as_str();
        if t == long {
            out.push(rest.get(i + 1).map(String::as_str));
            continue;
        }
        if let Some(v) = t.strip_prefix(long_eq.as_str()) {
            out.push(Some(v));
            continue;
        }
        let (Some(target), Some(group)) = (short, t.strip_prefix('-')) else {
            continue;
        };
        if group.is_empty() || group.starts_with('-') {
            continue;
        }
        for (idx, ch) in group.char_indices() {
            if ch == target {
                let after = &group[idx + ch.len_utf8()..];
                out.push(match after.strip_prefix('=') {
                    // An `=` gives the flag the rest of the token, empty included.
                    Some(v) => Some(v),
                    None if after.is_empty() => rest.get(i + 1).map(String::as_str),
                    None => Some(after),
                });
                break;
            }
            if ch == '=' || crate::guard::short_value_known_in(priced, c, ch) {
                break;
            }
        }
    }
    out
}

/// One flag of a command whose flags gh-paced knows outright.
struct FlagSpec {
    long: &'static str,
    short: Option<char>,
    value: bool,
}

const fn value_flag(long: &'static str, short: Option<char>) -> FlagSpec {
    FlagSpec {
        long,
        short,
        value: true,
    }
}
const fn bool_flag(long: &'static str, short: Option<char>) -> FlagSpec {
    FlagSpec {
        long,
        short,
        value: false,
    }
}

/// `gh auth status`, from its own help. There's no `--user`: gh tests each
/// known account on a host unless `--active` stands, which is why the
/// wrapper has to read this line exactly rather than scan it.
const AUTH_STATUS_FLAGS: &[FlagSpec] = &[
    bool_flag("active", Some('a')),
    value_flag("hostname", Some('h')),
    value_flag("jq", None),
    value_flag("json", None),
    bool_flag("no-refresh", None),
    bool_flag("show-token", Some('t')),
    value_flag("template", None),
    bool_flag("help", None),
];
const AUTH_TOKEN_FLAGS: &[FlagSpec] = &[
    value_flag("hostname", Some('h')),
    bool_flag("no-refresh", None),
    value_flag("user", Some('u')),
    bool_flag("help", None),
];
/// `config get` and `config set` take the same flags.
const CONFIG_FLAGS: &[FlagSpec] = &[value_flag("host", Some('h')), bool_flag("help", None)];

/// One value occurrence: the flag, its value, where it stands in the
/// parsed slice as `(start, end)` with `end` exclusive (the flag token
/// alone, or the flag and the separate value after it), and the token
/// that has to stay behind when the occurrence comes out. A bundled
/// boolean prefix is the reason for that last part: `-ah=` sets
/// `--active` and an empty hostname in one token, so draining the
/// token whole would drop a boolean somebody counted on, while
/// replacing it with `-a` preserves the line exactly. The booleans
/// before a value letter are always bare trues, since a boolean
/// followed by `=` ends the group.
#[derive(Debug)]
struct ValueOccurrence {
    long: &'static str,
    value: String,
    start: usize,
    end: usize,
    keep: Option<String>,
}

/// A command line read the way pflag reads it: every value and boolean
/// occurrence in order, the positionals, and where flags end.
#[derive(Debug, Default)]
pub(crate) struct ParsedFlags {
    values: Vec<ValueOccurrence>,
    bools: Vec<(&'static str, bool)>,
    pub(crate) positionals: Vec<String>,
    /// Index in the parsed slice of a real `--`, or its length. Pins go
    /// here, where flags still stand.
    pub(crate) flags_end: usize,
}

impl ParsedFlags {
    pub(crate) fn values_of(&self, long: &str) -> Vec<&str> {
        self.values
            .iter()
            .filter(|o| o.long == long)
            .map(|o| o.value.as_str())
            .collect()
    }
    /// Every occurrence of `long`, in order, as `(start, end, value,
    /// keep)`: indices into the parsed slice with `end` exclusive, and
    /// the bundled-boolean token that replaces the first of them when
    /// a caller removes the occurrence (the rest of the span is then
    /// drained). The spans come from the exact parser, so text that
    /// merely looks like the flag (`--template --hostname=`) has no
    /// span here and stays text.
    pub(crate) fn value_spans(&self, long: &str) -> Vec<(usize, usize, String, Option<String>)> {
        self.values
            .iter()
            .filter(|o| o.long == long)
            .map(|o| (o.start, o.end, o.value.clone(), o.keep.clone()))
            .collect()
    }
    /// A boolean as pflag leaves it: the last occurrence wins.
    pub(crate) fn bool_of(&self, long: &str) -> Option<bool> {
        self.bools
            .iter()
            .rev()
            .find(|(n, _)| *n == long)
            .map(|(_, v)| *v)
    }
}

/// Read `rest` with pflag semantics for a command whose flags are all known.
///
/// This is the opposite bargain to [`flag_values`]. That scan is a superset,
/// which is safe where a caller refuses on candidates and unsafe where a
/// caller decides something is absent: `--template --hostname=github.com`
/// gives the scan a hostname pflag gave to `--template`, so an emptiness
/// test built on it skips a pin gh then doesn't see. Here a value flag takes
/// the next word whatever it looks like, `--` ends the flags only when no
/// flag took it, an unrecognised flag or a value gh can't read as a boolean
/// is an error rather than a guess, and shorthand groups work as pflag's do.
fn parse_flags(rest: &[String], specs: &[FlagSpec]) -> Result<ParsedFlags, String> {
    let mut out = ParsedFlags {
        flags_end: rest.len(),
        ..ParsedFlags::default()
    };
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].as_str();
        i += 1;
        if t == "--" {
            out.flags_end = i - 1;
            out.positionals.extend(rest[i..].iter().cloned());
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            let Some(spec) = specs.iter().find(|s| s.long == name) else {
                return Err(format!(
                    "--{} isn't a flag gh-paced knows for this command",
                    crate::guard::shown_flag(name)
                ));
            };
            if spec.value {
                let start = i - 1;
                let value = match inline {
                    Some(v) => v,
                    None => {
                        let v = rest
                            .get(i)
                            .cloned()
                            .ok_or_else(|| format!("--{name} needs a value"))?;
                        i += 1;
                        v
                    }
                };
                out.values.push(ValueOccurrence {
                    long: spec.long,
                    value,
                    start,
                    end: i,
                    keep: None,
                });
            } else {
                let on = match &inline {
                    None => true,
                    Some(v) => crate::guard::parse_go_bool(v)
                        .ok_or_else(|| format!("--{name} takes true or false"))?,
                };
                out.bools.push((spec.long, on));
            }
            continue;
        }
        if is_flag(t) {
            let chars: Vec<char> = t[1..].chars().collect();
            let mut j = 0;
            while j < chars.len() {
                let c = chars[j];
                let Some(spec) = specs.iter().find(|s| s.short == Some(c)) else {
                    return Err(format!("-{c} isn't a flag gh-paced knows for this command"));
                };
                if spec.value {
                    let attached: String = chars[j + 1..].iter().collect();
                    let start = i - 1;
                    let value = if attached.is_empty() {
                        let v = rest
                            .get(i)
                            .cloned()
                            .ok_or_else(|| format!("--{} needs a value", spec.long))?;
                        i += 1;
                        v
                    } else {
                        attached.strip_prefix('=').unwrap_or(&attached).to_string()
                    };
                    out.values.push(ValueOccurrence {
                        long: spec.long,
                        value,
                        start,
                        end: i,
                        keep: (j > 0)
                            .then(|| format!("-{}", chars[..j].iter().collect::<String>())),
                    });
                    break;
                }
                if chars.get(j + 1) == Some(&'=') {
                    // Only now is the rest of the token worth
                    // collecting. Collecting it for every boolean
                    // letter made a long bundle of booleans cost the
                    // square of its length.
                    let v: String = chars[j + 2..].iter().collect();
                    let on = crate::guard::parse_go_bool(&v)
                        .ok_or_else(|| format!("--{} takes true or false", spec.long))?;
                    out.bools.push((spec.long, on));
                    break;
                }
                out.bools.push((spec.long, true));
                j += 1;
            }
            continue;
        }
        out.positionals.push(t.to_string());
    }
    Ok(out)
}

/// `auth status` or `auth token` read exactly, beside where its arguments
/// begin in `args`. The classification can't supply that index, because a
/// local token read reports the end of the line.
pub(crate) fn parse_auth(args: &[String], sub: &str) -> Result<(usize, ParsedFlags), String> {
    let rest = lead(args).rest.min(args.len());
    let specs = if sub == "status" {
        AUTH_STATUS_FLAGS
    } else {
        AUTH_TOKEN_FLAGS
    };
    let parsed = parse_flags(&args[rest..], specs)?;
    if !parsed.positionals.is_empty() {
        // The word itself stays out: a refusal is audited, and an argument
        // nobody modelled may be a credential.
        return Err(format!(
            "`gh auth {sub}` takes no arguments, only its flags"
        ));
    }
    Ok((rest, parsed))
}

/// Where the arguments after the command words begin, local calls included.
pub(crate) fn command_rest(args: &[String]) -> usize {
    lead(args).rest.min(args.len())
}

/// Whether `auth token` certainly stays in the credential store.
///
/// gh refreshes an expired or near-expiry token over the network unless
/// `--no-refresh` is on, so the bare command isn't local however local it
/// looks. The exact parser answers it, because `--user --no-refresh` makes
/// the second word a login name rather than the flag, and it follows pflag's
/// last-wins rule for the boolean itself. An unrecognised argument leaves
/// the answer no: the wrapper refuses it by name a moment later.
fn auth_token_is_local(rest: &[String]) -> bool {
    parse_flags(rest, AUTH_TOKEN_FLAGS)
        .is_ok_and(|p| p.positionals.is_empty() && p.bool_of("no-refresh") == Some(true))
}
/// Why a `config get` or `config set` can't run through the pacer, when it
/// reaches shared identity state.
///
/// Both are local and mostly harmless, but checked against copies of a fake
/// store, gh reads and writes whatever key it's given. A per-host `user`
/// moves the active login on a write, `oauth_token` overwrites the stored
/// token, `users` replaces a host's whole login table with a string, and
/// `api_host` sends authenticated requests for that host somewhere else.
/// The reading half matters as much: `config get oauth_token --host ...`
/// prints whichever login happens to be active, not the configured one,
/// and `refresh_token` answers the same way, while `config list` shows
/// neither. Only `git_protocol` is a per-host setting a wrapper should
/// touch, so every other per-host key refuses in either direction rather
/// than trusting a list to stay complete. Without `--host`, the identity
/// keys and `http_unix_socket` (which routes the HTTP connection itself)
/// refuse the same way. An agent with a shell can edit hosts.yml directly,
/// so this isn't a sandbox; it keeps the paced route from printing the
/// active login's token, or from undoing the identity it just proved.
fn config_identity_refusal(rest: &[String], verb: &str) -> Option<String> {
    let parsed = match parse_flags(rest, CONFIG_FLAGS) {
        Ok(p) => p,
        Err(why) => {
            return Some(format!(
                "`gh config {verb}`: {why}, so gh-paced can't tell which key it would {}",
                if verb == "get" { "read" } else { "write" }
            ))
        }
    };
    let key = parsed.positionals.first().map(String::as_str)?;
    // An empty host is absent, as an empty $GH_REPO already was.
    let per_host = parsed
        .values_of("host")
        .iter()
        .any(|h| !h.trim().is_empty());
    let identity_key = matches!(
        key,
        "user" | "users" | "oauth_token" | "refresh_token" | "api_host" | "http_unix_socket"
    );
    if (per_host && key != "git_protocol") || identity_key {
        // A refusal is audited, so only a key gh actually has is named;
        // anything else the caller spelled there may itself be a secret.
        let key = if identity_key
            || matches!(
                key,
                "git_protocol"
                    | "editor"
                    | "browser"
                    | "pager"
                    | "aliases"
                    | "color_labels"
                    | "accessible_colors"
                    | "accessible_prompter"
                    | "spinner"
            ) {
            key
        } else {
            "<key>"
        };
        return Some(if verb == "get" {
            format!(
                "`gh config get {key}` reads shared identity state, and a token key prints \
                 whichever login happens to be active rather than the configured one; run \
                 the real gh directly, and only when you mean to maintain that login. A \
                 paced call selects its configured account outright, so the active account \
                 never answers for it"
            )
        } else {
            format!(
                "`gh config set {key}` writes shared identity state every shell and agent on \
                 this machine uses; run the real gh directly, and only when you mean to \
                 maintain that login. A paced call selects its configured account outright \
                 and never needs the store moved under it"
            )
        });
    }
    None
}

/// Whether a boolean long flag that sets a price (`--watch`, `--watch=false`) is on in
/// any occurrence. A single false is off, and a value gh cannot parse as a boolean counts
/// as on.
///
/// The priced flags all answer alike here. pflag lets the last occurrence win, and the
/// limit and interval readers never depended on that habit; a watch or a pagination that
/// a later false could unprice was the same bargain taken the other way, on a scan that
/// can't tell a flag from another flag's value in the first place. For that reason a `--`
/// doesn't stop the scan either, since only a `--` no flag took as its value ends the
/// flags, and reading past one can only add an occurrence.
fn bool_flag_set(rest: &[String], long: &str) -> bool {
    let long_eq = format!("{long}=");
    rest.iter().any(|t| {
        t == long
            || t.strip_prefix(long_eq.as_str())
                .is_some_and(|v| crate::guard::parse_go_bool(v) != Some(false))
    })
}

/// Parse an integer flag value the way pflag does (Go's `strconv.ParseInt(s, 0, 64)`): an
/// optional sign, then `0x`/`0X` (hexadecimal), `0o`/`0O` or a bare leading `0` (octal), `0b`/`0B`
/// (binary) or plain decimal digits, with `_` allowed between digits. Slightly more permissive
/// than Go about where `_` may appear, which can only add a candidate value.
fn parse_go_int(value: &str) -> Option<i128> {
    let v = value.trim();
    let (negative, digits) = match v.as_bytes().first() {
        Some(b'-') => (true, &v[1..]),
        Some(b'+') => (false, &v[1..]),
        _ => (false, v),
    };
    let lower = digits.to_ascii_lowercase();
    let (radix, body) = if let Some(b) = lower.strip_prefix("0x") {
        (16, b)
    } else if let Some(b) = lower.strip_prefix("0o") {
        (8, b)
    } else if let Some(b) = lower.strip_prefix("0b") {
        (2, b)
    } else if lower.len() > 1 && lower.starts_with('0') {
        (8, &lower[1..])
    } else {
        (10, lower.as_str())
    };
    let body: String = body.chars().filter(|&c| c != '_').collect();
    if body.is_empty() || body.len() > 70 {
        return None;
    }
    let n = i128::from_str_radix(&body, radix).ok()?;
    let n = if negative { -n } else { n };
    // pflag parses an integer flag as Go's 64-bit int, so a number
    // past that range is one gh itself can't read. Pricing it at the
    // cap instead made a huge limit answer the budget refusal (75)
    // where the guide promises the usage refusal (64) every other
    // unreadable limit gets.
    i64::try_from(n).ok().map(i128::from)
}

/// Parse a watch `--interval` value the way gh must read it to sleep for that many seconds.
///
/// gh declares `--interval` as an integer flag (pflag `IntVar`, which parses with Go's
/// `strconv.ParseInt(s, 0, 64)`), and sleeps `interval` seconds between polls; zero or a negative
/// value means no sleep at all. Only a plain positive decimal integer is accepted here. Anything
/// else is refused rather than guessed at: `0x1e` and `036` are valid integers to gh but in base
/// 16 and base 8, and `30s` is rejected by gh anyway.
fn parse_interval(value: &str) -> Option<f64> {
    let v = value.trim();
    let plain = !v.is_empty()
        && v.len() <= 9
        && !v.starts_with('0')
        && v.bytes().all(|b| b.is_ascii_digit());
    if !plain {
        return None;
    }
    v.parse::<u32>().ok().map(f64::from)
}

fn local(family: &str, sub: Option<String>, command: String, reason: &str) -> Classification {
    Classification {
        class: Class::Local,
        cost: 0,
        family: family.to_string(),
        sub,
        command,
        reason: reason.to_string(),
        warnings: Vec::new(),
        refusal: None,
        api: None,
        rest_start: 0,
        deadline_secs: None,
        opaque: false,
        admin_allow: None,
    }
}

/// Refuse a flag no table knows, on a command gh-paced models.
///
/// A bare unknown flag may take the next word as its value, so nothing
/// after it has a settled alignment: in `pr view --newflag --json
/// <tenant URL>` a future value-taking flag would consume `--json`
/// and leave the URL as the positional, while this parser lets the
/// known flag consume the URL instead. Judging the positionals one
/// reading produced doesn't cover the others, and an inline
/// `--newflag=tenant.ghe.com` names a host alone, which neither the
/// URL nor the repository reading catches. Every exact parser in the
/// tree already made this bargain, and the cost is close to zero
/// today, since the tables answer by name across all modelled
/// commands: a name they don't know is one gh itself would reject, and
/// a flag gh adds later stays unusable until the tables name it.
///
/// It lives here rather than in the wrapper's target check so a local
/// call, a paced one and `classify --json` all answer the same way,
/// and a local verdict moves to WRITE beside the refusal, because
/// the wrapper runs a local call before it looks at one. What it
/// doesn't touch: an opaque line (its arguments belong to another
/// program), `gh api` (its exact parser reports an unparsed call and
/// the wrapper refuses it there, fields and all), a line that
/// already refuses, and anything after a real `--`, where ssh flags,
/// git clone flags and a search query are arguments rather than
/// flags. `auth status`/`token` and `config` go through their exact
/// parsers instead of the guard's tables, which don't name `--host`
/// or `--active` at all; the exact reading is also the stronger one,
/// since it knows `-a` is a boolean there and won't let it swallow
/// the unknown flag after it as a value.
fn refuse_unknown_flag(args: &[String], lead: &Lead, c: &mut Classification) {
    if c.opaque || c.refusal.is_some() || c.family == "api" {
        return;
    }
    let words: Vec<&str> = lead.words.iter().map(String::as_str).collect();
    let rest = &args[lead.rest.min(args.len())..];
    let refusal = match words.as_slice() {
        ["auth", "git-credential", ..] => None,
        ["auth", "status"] | ["auth", "token"] | ["config", _] => {
            let specs = match words.as_slice() {
                ["auth", "status"] => AUTH_STATUS_FLAGS,
                ["auth", "token"] => AUTH_TOKEN_FLAGS,
                _ => CONFIG_FLAGS,
            };
            parse_flags(rest, specs).err().map(|why| {
                format!(
                    "`gh {}`: {why}, so gh-paced can't tell what gh would run or judge \
                     its targets; spell the call with the flags gh documents for it, and \
                     if gh has added one since, gh-paced's tables need updating before \
                     it can run paced",
                    words.join(" ")
                )
            })
        }
        _ => crate::guard::target_args(c, rest).unknown_flag.map(|flag| {
            format!(
                "{flag} isn't a flag gh-paced knows, and it may take the next word \
                     as its value, so nothing after it can be read or judged reliably; \
                     if gh has added it since gh-paced's tables were written, those \
                     tables need updating before the flag can run paced. Only the \
                     flag's name stands here, never its value"
            )
        }),
    };
    if let Some(why) = refusal {
        c.refusal = Some(why);
        if c.class == Class::Local {
            c.class = Class::Write;
            c.cost = 1;
        }
    }
}

// How many times this thread classified a line, for tests that
// assert work rather than a clock. Production keeps no counter.
#[cfg(test)]
thread_local! {
    static CLASSIFY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn classify_calls() -> usize {
    CLASSIFY_CALLS.with(|calls| calls.get())
}

#[cfg(test)]
pub(crate) fn reset_classify_calls() {
    CLASSIFY_CALLS.with(|calls| calls.set(0));
}

/// Whether a line is a git credential call, without classifying a
/// line that can't be one.
///
/// The credential command is a leaf with no alias and cobra matches
/// it exactly, so the word itself has to stand on the line. Asking
/// that first matters because the wrapper needs this answer before
/// it resolves aliases, purely to start the call's wait bound, and
/// an unconditional classification there made every ordinary call
/// pay for its endpoint three times: that check, the pre-snapshot
/// reading, and the reading of the snapshot gh will actually run.
/// The last two stay, since the snapshot is the one that has to
/// decide; this one only runs where the word stands.
pub(crate) fn is_git_credential(args: &[String], cfg: &Config) -> bool {
    args.iter().any(|arg| arg == "git-credential")
        && classify(args, cfg).class == Class::GitCredential
}

/// Classify a `gh` argument vector (without the `gh` program name).
pub fn classify(args: &[String], cfg: &Config) -> Classification {
    #[cfg(test)]
    CLASSIFY_CALLS.with(|calls| calls.set(calls.get() + 1));
    let lead = lead(args);
    let mut c = classify_inner(args, &lead, cfg);
    refuse_unknown_flag(args, &lead, &mut c);
    // For an alias or extension, everything after its name is its own argument list, which may
    // carry body text, so none of it is treated as a command word.
    c.rest_start = if c.class == Class::Local {
        args.len()
    } else {
        lead.rest
    };
    c
}

/// The verdict for a command line that is not a complete built-in command (see
/// [`Lead::opaque`]): WRITE, with every later argument opaque.
fn opaque_command(lead: &Lead) -> Classification {
    let path = lead.words.join(" ");
    // Only the shown form leaves this function, in the family, the
    // subcommand, the command and the reason alike.
    let shown = lead
        .opaque_word
        .as_deref()
        .map(|w| shown_command_word(w).to_string());
    let mut c = match (&shown, lead.words.first()) {
        (Some(word), None) => fail_safe(
            word,
            None,
            word.clone(),
            "unknown command (alias, extension, or new gh command)",
        ),
        (Some(word), Some(family)) => {
            let mut sub: Vec<&str> = lead.words[1..].iter().map(String::as_str).collect();
            sub.push(word.as_str());
            fail_safe(
                family,
                Some(sub.join(" ")),
                format!("{path} {word}"),
                &format!(
                    "`{word}` is not a subcommand of `gh {path}`, so it names an alias (gh adds an alias such as `issue publish` beneath the group it extends) or a gh command this wrapper does not know"
                ),
            )
        }
        (None, _) if lead.unknown_flag.is_some() => fail_safe(
            lead.words.first().map_or("", String::as_str),
            lead.words.get(1).cloned(),
            if path.is_empty() {
                "gh".into()
            } else {
                path.clone()
            },
            &format!(
                "unrecognised flag {} before the {}",
                lead.unknown_flag.as_deref().map_or("?".into(), flag_name),
                if lead.words.is_empty() {
                    "command"
                } else {
                    "subcommand"
                }
            ),
        ),
        (None, _) => fail_safe(
            lead.words.first().map_or("", String::as_str),
            lead.words.get(1).cloned(),
            path.clone(),
            "hands every later argument to another program, which may write",
        ),
    };
    c.opaque = true;
    if let Some(flag) = &lead.unknown_flag {
        // Cobra strips `--flag=value` and longer shorthands while it
        // looks for the command, so `--user=other auth switch`,
        // `-uother auth switch` and `pr --json=title view <url>` all
        // reach a modelled command this walk never found. Merely
        // skipping the flag wouldn't help either, because the exact
        // parsers only see what stands after the command. Only the
        // flag's name stands here; its value may be a credential.
        c.refusal = Some(format!(
            "{} stands before the command was complete, and cobra strips a flag like \
             it while it looks for the command, so gh-paced can't tell which command \
             gh would run or judge its targets; put flags after the command, where \
             gh-paced reads them",
            flag_name(flag)
        ));
    }
    c
}

fn classify_inner(args: &[String], lead: &Lead, cfg: &Config) -> Classification {
    if args.is_empty() {
        return local("", None, "gh".into(), "bare gh prints help");
    }
    if args.len() == 1
        && (args[0] == "version" || matches!(lead_bool(&args[0]), Some(("version", Some(true)))))
    {
        return local(
            "version",
            None,
            "version".into(),
            "prints the local version",
        );
    }
    if let Some(refusal) = &lead.refusal {
        let mut c = fail_safe(
            lead.words.first().map_or("", String::as_str),
            lead.words.get(1).cloned(),
            if lead.words.is_empty() {
                "gh".into()
            } else {
                lead.words.join(" ")
            },
            "a command walk gh-paced can't read the way cobra reads it",
        );
        c.refusal = Some(refusal.clone());
        c.opaque = lead.opaque;
        return c;
    }
    // Checked before help and before the local families: `gh issue publish --help`,
    // `gh config publish` and `gh --help publish` run a user alias named `publish`, which receives
    // `--help` as an argument and may do anything with it (an alias ending in `-b` turns it into a
    // comment body). `gh extension exec` and `gh copilot` hand `--help` to another program.
    if lead.opaque {
        return opaque_command(lead);
    }
    let words = &lead.words;
    if let Some(family @ ("__complete" | "__completeNoDesc")) = words.first().map(String::as_str) {
        // Cobra's dynamic completion hands the embedded words to gh's
        // own completion callbacks, and nobody has modelled which of
        // those call the API or what targets they accept. Making it
        // local would be a guess, and pacing it as an opaque WRITE
        // would judge nothing it carries, so it refuses outright,
        // help spellings included.
        let mut c = fail_safe(
            family,
            None,
            family.to_string(),
            "cobra's dynamic completion, whose callbacks may call the API",
        );
        c.refusal = Some(format!(
            "`gh {family}` runs gh's dynamic completion callbacks on the words embedded \
             in it, and gh-paced hasn't modelled which of those call the API or which \
             hosts they accept, so it won't hand them the configured credential; run \
             the real gh directly for shell completion, or spell the finished command \
             here"
        ));
        return c;
    }
    if is_help_request(args, lead) {
        // The whole command path is one of gh's own commands, which print help for `--help`.
        return local(
            words.first().map_or("", String::as_str),
            None,
            format!("{} --help", words.join(" ")).trim().to_string(),
            "help output is local",
        );
    }
    let rest = &args[lead.rest..];
    let Some(family) = words.first().map(String::as_str) else {
        // Root-only help and version spellings name no command, so gh
        // prints help or its version and contacts nobody. `--help=false`
        // and `--version=false` alone used to pace as a WRITE.
        if args
            .iter()
            .all(|t| matches!(lead_bool(t), Some((_, Some(_)))))
        {
            return local("", None, "gh".into(), "no command; gh prints help");
        }
        return fail_safe("", None, "gh".into(), "no command");
    };
    if lead.bare_group {
        return local(
            family,
            None,
            words.join(" "),
            "a command group without a subcommand prints help",
        );
    }
    if family == "config" {
        if let Some(verb @ ("get" | "set")) = words.get(1).map(String::as_str) {
            if let Some(refusal) = config_identity_refusal(rest, verb) {
                let mut c = fail_safe(
                    family,
                    Some(verb.to_string()),
                    format!("config {verb}"),
                    "config command that reaches shared identity state",
                );
                c.refusal = Some(refusal);
                return c;
            }
        }
    }
    if LOCAL_FAMILIES.contains(&family) {
        return local(
            family,
            words.get(1).cloned(),
            words.join(" "),
            "no GitHub traffic",
        );
    }
    if family == "api" {
        return classify_api(rest, cfg);
    }
    // Every read and search goes through the one limit reader, these three included.
    // Leaving them out priced a `-L` standing on them at nothing, which leaned on gh
    // rejecting a flag its tables know by name.
    if family == "browse" {
        let mut c = paced(
            Class::Read,
            1,
            family,
            None,
            "browse".into(),
            "opens a URL; may look up the repository",
        );
        apply_limit_cost(&mut c, rest);
        return c;
    }
    if family == "credits" {
        let mut c = paced(
            Class::Read,
            1,
            family,
            None,
            "credits".into(),
            "reads the contributor list",
        );
        apply_limit_cost(&mut c, rest);
        return c;
    }
    if family == "status" {
        // Its searches are GraphQL `search` queries, which draw on the GraphQL points that READ
        // tracks (as `gh api graphql` and `pr list --search` do), not on the REST search limit;
        // its other requests are REST reads (notifications, events), more when there are many
        // notifications. Charged the whole default READ burst, the most one call may cost.
        let mut c = paced(
            Class::Read,
            STATUS_COST,
            family,
            None,
            "status".into(),
            "gh status makes several GraphQL and REST read requests (charged the 10-token read burst)",
        );
        apply_limit_cost(&mut c, rest);
        return c;
    }
    let Some(raw_sub) = words.get(1).map(String::as_str) else {
        return fail_safe(
            family,
            None,
            family.to_string(),
            "command that may contact GitHub",
        );
    };
    let sub = normalize_sub(raw_sub);
    let command = format!("{family} {sub}");
    let sub_owned = Some(sub.to_string());
    if family == "auth" {
        return match sub {
            "status" => paced(
                Class::Read,
                1,
                family,
                sub_owned,
                command,
                "validates the token against the API",
            ),
            "login" | "logout" | "refresh" | "switch" => {
                // These change the stored credentials or the active account
                // every shell and agent on the machine shares. The paced
                // call names its account outright instead, so there's no
                // version of this a wrapper should run on a caller's behalf.
                let mut c = fail_safe(
                    family,
                    sub_owned,
                    command.clone(),
                    "auth operation that changes shared stored credentials",
                );
                c.refusal = Some(format!(
                    "`gh {command}` changes the stored credentials every shell and agent on \
                     this machine shares; run the real gh directly, and only when you mean to \
                     maintain that login. A paced call selects its configured account outright \
                     and never needs the active account moved"
                ));
                c
            }
            "token" if auth_token_is_local(rest) => {
                local(family, sub_owned, command, "local credential store only")
            }
            "token" => fail_safe(
                family,
                sub_owned,
                command,
                "gh refreshes an expired or near-expiry token over the network unless \
                 --no-refresh is on",
            ),
            "setup-git" => {
                // Not a store read. Against a fake home it cleared git's
                // credential helper for the host and wrote the real gh in
                // by absolute path, for every authenticated host when none
                // is named, so git fetch and push would then take the
                // active login unpaced — the exact route the guide sends
                // through this wrapper. Gh's own documentation suggests
                // the command, which is what makes it likely rather than
                // exotic.
                let mut c = fail_safe(
                    family,
                    sub_owned,
                    command.clone(),
                    "auth operation that rewires git around the pacer",
                );
                c.refusal = Some(
                    "`gh auth setup-git` rewrites git's credential helper to name the real \
                     gh by absolute path, so git fetch and push would take the active \
                     login unpaced; point git at the gh-paced wrapper instead \
                     (`!gh auth git-credential` through gh-team), or run the real gh \
                     directly when you really mean to rewire git"
                        .to_string(),
                );
                c
            }
            "git-credential" => {
                // A refused `get` keeps its class, so git still hears
                // `quit=1` rather than prompting; a refused store or
                // erase can't stay local, because the wrapper runs a
                // local call before it looks at a refusal.
                let mut c = match words.get(2).map(String::as_str) {
                    Some("get") => paced(
                        Class::GitCredential,
                        1,
                        family,
                        sub_owned,
                        "auth git-credential get".into(),
                        "git asks for a credential before each network operation",
                    ),
                    Some(op @ ("store" | "erase")) if lead.credential_refusal.is_none() => local(
                        family,
                        sub_owned,
                        format!("auth git-credential {op}"),
                        "gh ignores store and erase",
                    ),
                    Some(op @ ("store" | "erase")) => fail_safe(
                        family,
                        sub_owned,
                        format!("auth git-credential {op}"),
                        "a git-credential operation gh-paced can't read exactly",
                    ),
                    _ => fail_safe(
                        family,
                        sub_owned,
                        command,
                        "unknown git-credential operation",
                    ),
                };
                c.refusal = lead.credential_refusal.clone();
                c
            }
            _ => fail_safe(
                family,
                sub_owned,
                command,
                "auth operation that may contact GitHub",
            ),
        };
    }
    if family == "search" {
        let mut c = paced(Class::Search, 1, family, sub_owned, command, "search API");
        apply_limit_cost(&mut c, rest);
        return c;
    }
    if matches!(family, "extension" | "skill") && sub == "search" {
        // `skill search x -L 1000` charged one WRITE token, which
        // missed both the bucket GitHub limits hardest and the nine
        // extra pages the limit asked for.
        let mut c = paced(
            Class::Search,
            1,
            family,
            sub_owned,
            command,
            "searches repositories",
        );
        apply_limit_cost(&mut c, rest);
        return c;
    }
    if family == "codespace" && sub == "ports" && words.get(2).is_none() {
        // The runnable group on its own lists the ports. Its children
        // don't read — `forward` holds a tunnel open and `visibility`
        // changes who may reach a port — so `ports` can't simply join
        // the read subcommands, where the second word decides alone.
        let mut c = paced(
            Class::Read,
            1,
            family,
            sub_owned,
            command,
            "lists a codespace's ports",
        );
        apply_limit_cost(&mut c, rest);
        return c;
    }
    if family == "issue" && sub == "artifact" {
        // Gh 2.104's preview group. Leaving it opaque charged a WRITE and
        // judged nothing, so an artifact URL on a same-family host reached
        // gh with the configured token and gh connected to that host,
        // checked behind a local proxy. Downloads read, as a run or
        // release download does, and a list takes `--limit`.
        let third = words.get(2).map(|w| normalize_sub(w)).unwrap_or("");
        let command = format!("{family} {sub} {third}").trim().to_string();
        if matches!(third, "list" | "view" | "download") {
            let mut c = paced(
                Class::Read,
                1,
                family,
                sub_owned,
                command,
                "lists, views or downloads issue artifacts",
            );
            apply_limit_cost(&mut c, rest);
            return c;
        }
        return fail_safe(family, sub_owned, command, "changes issue artifacts");
    }
    if family == "repo" && (sub == "autolink" || sub == "deploy-key") {
        let third = words.get(2).map(|w| normalize_sub(w)).unwrap_or("");
        let command = format!("{family} {sub} {third}").trim().to_string();
        // Only an autolink views. The tree comes from gh's own reference and names no
        // `deploy-key view`, so that word stays opaque in the walk above rather than
        // becoming a read this branch invented for it.
        if third == "list" || (sub == "autolink" && third == "view") {
            // The one read path that never priced `-L`, beside the
            // artifact list right above it that always did.
            let mut c = paced(Class::Read, 1, family, sub_owned, command, "lists or views");
            apply_limit_cost(&mut c, rest);
            return c;
        }
        return fail_safe(family, sub_owned, command, "changes repository settings");
    }
    if read_subs(family).contains(&sub) {
        let mut c = paced(
            Class::Read,
            1,
            family,
            sub_owned,
            command,
            "read-only subcommand",
        );
        apply_limit_cost(&mut c, rest);
        apply_watch(&mut c, rest, cfg);
        return c;
    }
    // Every path that reaches here is one of gh's own commands (an alias or an extension was
    // handled by `opaque_command`).
    fail_safe(
        family,
        sub_owned,
        words.join(" "),
        "subcommand that may create or change content",
    )
}

/// True when the arguments of `c` must be treated as opaque: `c` is an alias, an extension, a
/// passthrough or unknown command ([`Classification::opaque`]), or one of gh's own commands in a
/// family whose body flags this classifier does not model (`discussion`, `skill`, ...), however
/// its reads are priced.
/// Every argument is then inspected as possible body text, gh's last-wins rule is not applied,
/// and the audit records flag names only, replacing every other argument with `<arg>`.
pub fn is_unknown_command(c: &Classification) -> bool {
    c.opaque
        || (c.class != Class::Local
            && c.family != "api"
            && (c.family.is_empty() || !is_known_family(&c.family)))
}

fn paced(
    class: Class,
    cost: u32,
    family: &str,
    sub: Option<String>,
    command: String,
    reason: &str,
) -> Classification {
    Classification {
        class,
        cost,
        family: family.to_string(),
        sub,
        command,
        reason: reason.to_string(),
        warnings: Vec::new(),
        refusal: None,
        api: None,
        rest_start: 0,
        deadline_secs: None,
        opaque: false,
        admin_allow: None,
    }
}

fn fail_safe(family: &str, sub: Option<String>, command: String, why: &str) -> Classification {
    paced(
        Class::Write,
        1,
        family,
        sub,
        command,
        &format!("{why}; classified WRITE (fail safe)"),
    )
}

/// `-L/--limit N` on a read or search: gh fetches up to 100 items per request.
///
/// This is the one limit reader, and every read and search path calls it except
/// `auth status`, whose exact parser refuses a `-L` outright. The largest positive
/// occurrence sets the cost, values read as pflag reads them (`--limit=0x3e8` is 1000).
/// An occurrence nobody can price refuses the line at an unbounded cost instead: zero,
/// a negative number, a word, an empty value, a flag with no value at all, or a number
/// too large to read. The old reader dropped those and charged one token, on the claim
/// that gh rejects them before any request — a habit nobody here has confirmed on every
/// list, and one command reading zero as "no limit" would page without bound for the
/// price of a single read. A valid occurrence beside one doesn't vouch for it either,
/// since the scan can't say which of them gh took, and the superset reading of a label
/// spelled `-dL` refuses for the same reason a label spelled `-L50001` always cost 501:
/// writing the text with `=` (`--label=-dL`) keeps it one word.
fn apply_limit_cost(c: &mut Classification, rest: &[String]) {
    let values = priced_flag_values(c, rest, Some('L'), "--limit");
    if values.is_empty() {
        return;
    }
    let parsed: Vec<Option<i128>> = values.iter().map(|v| v.and_then(parse_go_int)).collect();
    if parsed.iter().any(|n| !n.is_some_and(|n| n > 0)) {
        c.cost = u32::MAX;
        // The value itself stays out, as an interval's does: a refusal is audited, and
        // a limit nobody can parse may be a credential somebody spelled there.
        c.refusal = Some(format!(
            "{} has a --limit that is not a positive whole number of items, so gh-paced \
             can't bound the pages it may fetch; a zero or unreadable limit may mean no \
             limit at all to gh, and gh-paced won't lean on gh rejecting it. Pass a \
             positive `--limit`, and write a value that only looks like the flag with `=` \
             (`--label=-dL`)",
            c.command
        ));
        return;
    }
    let Some(n) = parsed
        .into_iter()
        .flatten()
        .map(|n| u64::try_from(n).unwrap_or(u64::MAX))
        .max()
    else {
        return;
    };
    let pages = u32::try_from(n.div_ceil(100).max(1)).unwrap_or(u32::MAX);
    if pages > c.cost {
        c.warnings.push(format!(
            "--limit {n} may fetch {pages} pages; charging {pages} {} tokens",
            c.class.name()
        ));
        c.cost = pages;
    }
}

/// Watch loops poll GitHub for as long as they run.
///
/// The loop is charged `watch_cost` tokens up front and given a deadline that the purchased
/// tokens are estimated to cover: `floor((cost - startup) / requests per poll) * interval`.
///
/// The per-poll figures are estimates with a margin, not a proof:
///
/// * `gh run watch` fetches the run, its workflow and its jobs on every poll (three requests),
///   plus one more page per 100 jobs and one annotations request the first time each job is
///   seen to fail. It is charged 4 per poll and 2 for startup (resolving the run).
/// * `gh pr checks --watch` fetches the checks once per poll (one GraphQL request per 100
///   checks). It is charged 2 per poll and 2 for startup (resolving the pull request).
///
/// A run with more than 100 jobs, or with several jobs that fail during the watch, can make more
/// requests than it paid for before the deadline stops it. The deadline still bounds the run's
/// wall time, and the interval floor bounds its request rate.
///
/// Because gh-paced cannot count those requests, a watch is refused unless
/// `GH_PACED_ALLOW_WATCH=1` accepts the estimate. Polling with repeated plain calls instead
/// (`gh pr checks`, `gh run view`) is paced call by call.
fn apply_watch(c: &mut Classification, rest: &[String], cfg: &Config) {
    // A line the limit reader already refused gets no deadline: its cost is unbounded,
    // and a deadline worked out from that cost would be a number nothing could honour.
    if c.refusal.is_some() {
        return;
    }
    let (is_watch, default_interval, startup, requests_per_poll) =
        match (c.family.as_str(), c.sub.as_deref()) {
            ("pr", Some("checks")) => (bool_flag_set(rest, "--watch"), 10.0, 2, 2),
            ("run", Some("watch")) => (true, 3.0, 2, 4),
            _ => (false, 0.0, 0, 1),
        };
    if !is_watch {
        return;
    }
    // Every `--interval` occurrence must be one gh sleeps for, a flag with no value
    // included, so a single non-positive or unreadable one anywhere is refused and the
    // smallest valid value sets the pace.
    let values = priced_flag_values(c, rest, Some('i'), "--interval");
    if values.iter().any(|v| v.and_then(parse_interval).is_none()) {
        // The value itself stays out: a refusal is audited, and an
        // interval nobody can parse may be a credential somebody
        // spelled there.
        c.refusal = Some(format!(
            "{} has an --interval that is not a positive whole number of seconds; gh would poll without sleeping or reject it. Pass `--interval {}`",
            c.command, cfg.min_watch_interval_secs
        ));
        return;
    }
    let interval = values
        .iter()
        .filter_map(|v| v.and_then(parse_interval))
        .reduce(f64::min)
        .unwrap_or(default_interval);
    c.cost = c.cost.max(cfg.watch_cost).max(startup + requests_per_poll);
    let polls = (f64::from(c.cost - startup) / f64::from(requests_per_poll))
        .floor()
        .max(1.0);
    let deadline = polls * interval;
    c.deadline_secs = Some(deadline);
    c.warnings.push(format!(
        "{} polls GitHub every {interval} s until it finishes; charging {} read tokens up front, estimated to cover startup plus {polls} polls of about {requests_per_poll} requests, so it is stopped after {deadline} s",
        c.command, c.cost
    ));
    if interval < cfg.min_watch_interval_secs && !cfg.allow_fast_watch {
        c.refusal = Some(format!(
            "{} would poll every {interval} s, faster than the {} s minimum; pass `--interval {}` (or set GH_PACED_ALLOW_FAST_WATCH=1)",
            c.command, cfg.min_watch_interval_secs, cfg.min_watch_interval_secs
        ));
    }
    if !cfg.allow_watch {
        let mut text = format!(
            "{} polls GitHub inside one gh call, and gh-paced cannot count the requests each poll makes (more than 100 jobs or checks, or failing jobs, add requests), so it cannot hold the call to what it charged. Poll with repeated plain calls instead, each of which is paced: run `gh pr checks <pr>` or `gh run view <run>` about once a minute in a loop. Or set GH_PACED_ALLOW_WATCH=1 to accept the estimated charge of {} read tokens and the {deadline} s deadline",
            c.command, c.cost
        );
        if let Some(other) = c.refusal.take() {
            text.push_str("; also, ");
            text.push_str(&other);
        }
        c.refusal = Some(text);
    }
}

/// Normalise an API endpoint: drop any scheme and authority, the
/// leading slash, and the query string, clean the path itself, then
/// scrub credentials from what's left. This is the one normaliser: the
/// admin check, the admin allowlist and everything that shows an
/// endpoint all read its answer, because copies that cleaned different
/// amounts are how a spelling reached one of them in a shape it
/// couldn't recognise.
///
/// Dropping an authority only for `http`/`https` left
/// `ssh://user:PLANTED@tenant/repos/o/r` standing whole in the
/// command field, which nothing redacts afterwards, and it left a
/// protocol-relative or half-spelled endpoint (`//api.github.com/
/// repos/o/r/hooks`, `https:api.github.com/...`) in a shape
/// [`admin_only`] never recognised. The shared authority parser
/// answers for every spelling at once. The scrubber still runs over
/// the remainder, because a plain path can carry userinfo too
/// (`user:PLANTED@tenant/repos/o/r`), and a second authority can
/// hide inside a real one's path.
///
/// Cleaning the path is the same argument one layer in. Whether
/// GitHub's front end resolves dot segments is exactly the habit the
/// half-spelling work refused to depend on, while `./repos/o/r/hooks`,
/// `repos/./o/r/hooks`, `x/../repos/o/r/hooks` and
/// `https://api.github.com/./repos/o/r/hooks` all ran past the admin
/// check because the dots stood where they were spelled. So
/// backslashes become slashes (a plain path's included, which only the
/// allowlist's old copy did), empty segments collapse, a `.` segment
/// goes and a `..` segment takes the segment before it with it,
/// stopping at the root rather than climbing past it.
///
/// Percent decoding now covers the letters as well as the separators,
/// because decoding only `%2e`, `%2f` and `%5c` left
/// `repos/o/r/%68ooks` an ordinary write, `s%65arch/issues` a read
/// and `graphq%6c` with a mutation in it a read too — and an
/// unreserved character's decoding is more standard than the
/// dot-segment resolution this function already refuses to leave to
/// the front end. What decodes here is still a short, safe list: the
/// unreserved ASCII set, the two separators, and the percent itself,
/// repeated until nothing changes so a double-encoded spelling
/// (`%2568ooks`, `%252e%252e`, `feat%252Fx`) arrives where a single
/// one does. Everything else stays escaped in the form this function
/// returns. That restraint is what keeps the result showable, since
/// decoding can't manufacture a space, a query, userinfo or a control
/// character that wasn't standing there, and it's what keeps
/// legitimate data readable: `labels/a%20b`, a `contents/` path with
/// an escaped plus or a non-ASCII name, and `{owner}`/`{repo}`
/// placeholders all stand as spelled. An invalid escape (`%zz`, a
/// trailing `%2`) stands too, rather than being guessed at. An
/// escaped slash inside a name (`branches/feat%2Fx`) does become a
/// separator in the shown endpoint, which costs a little fidelity in
/// a record and nothing in the classification, since the segments it
/// produces are the ones a front end that decodes would route on.
///
/// This is the shown form, though, not the whole judgment. Case,
/// format and matrix suffixes and the escapes left standing here are
/// [`canonical_endpoint_segments`]' problem, because those can only
/// be settled where a segment's place in the endpoint is known: a
/// `hooks.json` segment is a webhook endpoint under `repos/o/r/` and
/// an ordinary file under `contents/`, and a branch may really carry
/// a dot, a semicolon or a capital that a structural word may not.
pub fn normalize_endpoint(endpoint: &str) -> String {
    // Scrub before cleaning as well as after it. Cleaning
    // strips the scheme and host, which are exactly the list
    // context a spaced bare item claims through, so
    // `https://e.com/a user+tag:FAKE-…` arrived at the
    // scrubber as `a user+tag:FAKE-…` and the refusal recorded
    // the password it had just refused.
    crate::identity::strip_credentials(&cleaned_endpoint(&crate::identity::strip_credentials(
        endpoint,
    )))
}

/// [`normalize_endpoint`] before the credential scrubber runs. A
/// judgment reads this, because the scrubber answers a different
/// question and would happily settle this one by accident: it deletes
/// from the last slash before an `@`, which turns `repos/o/r/hooks@x`
/// into `repos/o/r/x` and a suffixed webhook endpoint into an
/// ordinary write. Nothing may show this form, or the segments
/// [`canonical_endpoint_segments`] builds from it, without scrubbing
/// it first.
fn cleaned_endpoint(endpoint: &str) -> String {
    let e = endpoint.trim();
    let path = match crate::identity::split_authority(e) {
        Some(authority) => authority.path,
        None => e.split(['?', '#']).next().unwrap_or("").to_string(),
    };
    clean_endpoint_path(&path)
}

/// The byte two hex digits spell, when both of them are hex.
fn hex_byte(digits: &[u8]) -> Option<u8> {
    let (hi, lo) = (*digits.first()?, *digits.get(1)?);
    let value = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    Some(value(hi)? * 16 + value(lo)?)
}

/// Whether an escape may decode into the shown endpoint: the unreserved
/// ASCII set (`A-Z a-z 0-9 - . _ ~`, which covers every letter, digit
/// and dot a structural word or a name needs), the two separators, and
/// the percent itself, which is what lets a further pass reach a
/// double-encoded spelling.
fn shown_escape(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b'\\' | b'%')
}

/// One pass of [`shown_escape`] decoding over `path`.
///
/// A decoded percent keeps going into the two characters behind it,
/// so a chain like `%25252f` settles in this pass rather than one pass
/// per level of encoding. The spelling `%25%32%66`, where the digits
/// are escaped as well, still needs the caller's next pass, though
/// each level of that shape triples the text, so the passes stay
/// logarithmic in the length. An escape that isn't on the list, or
/// isn't an escape at all (`%zz`, a trailing `%2`), keeps its percent
/// and the scan moves on by one character.
fn decode_shown_escapes(path: &str) -> String {
    let mut decoded = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find('%') {
        decoded.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let Some(mut byte) = hex_byte(after.as_bytes()).filter(|b| shown_escape(*b)) else {
            decoded.push('%');
            rest = after;
            continue;
        };
        let mut tail = &after[2..];
        while byte == b'%' {
            let Some(next) = hex_byte(tail.as_bytes()).filter(|b| shown_escape(*b)) else {
                break;
            };
            byte = next;
            tail = &tail[2..];
        }
        decoded.push(byte as char);
        rest = tail;
    }
    decoded.push_str(rest);
    decoded
}

/// One endpoint path with its safe escapes decoded until nothing
/// changes and its segments cleaned, as [`normalize_endpoint`]
/// describes. Every pass that changes anything shortens the text, so
/// this ends without a cap somebody could spell one level past.
fn clean_endpoint_path(path: &str) -> String {
    let mut decoded = path.to_string();
    loop {
        let next = decode_shown_escapes(&decoded);
        if next == decoded {
            break;
        }
        decoded = next;
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in decoded.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            // Clamped at the root: `../repos/o/r/hooks` is the hooks
            // endpoint or it's a line GitHub rejects, and neither may
            // run unjudged for climbing one segment too far.
            ".." => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    segments.join("/")
}

/// A segment with every valid percent escape decoded to the fixed
/// point repeated rounds would reach. Only a judgment reads this, never a record, which
/// is why it may decode what [`shown_escape`] won't: a semicolon, a
/// space, a control character or an `@` is exactly the suffix somebody
/// would hang on a structural word, while putting one into the shown
/// endpoint would manufacture text the caller didn't spell.
fn fully_decoded_segment(segment: &str) -> Vec<u8> {
    // A stack rather than whole-string rounds. Rounds copy whatever
    // hasn't settled yet, and a chain like `%252525...` sheds only
    // two bytes a round, so a legal 120 KB segment cost the square
    // of its length. Here each byte lands once and an escape reduces
    // the moment its second digit arrives, the new byte then getting
    // the same chance against a percent that stood before it
    // (`%25%32%66`, `%%32f`, `%2%66`). That reaches the rounds'
    // fixed point because an escape's digits are hex and so never
    // hold a percent of their own: two escapes can't overlap, and
    // reducing one early can't take a byte another reading would
    // have given to a neighbour. A test holds it against the naive
    // rounds over generated spellings.
    let mut out: Vec<u8> = Vec::with_capacity(segment.len());
    for &byte in segment.as_bytes() {
        out.push(byte);
        while out.len() >= 3 && out[out.len() - 3] == b'%' {
            let Some(decoded) = hex_byte(&out[out.len() - 2..]) else {
                break;
            };
            out.truncate(out.len() - 3);
            out.push(decoded);
        }
    }
    out
}
/// What a segment spells when a structural word belongs in its place:
/// its first run of letters, digits, `_` and `-`, lower case, with
/// whatever punctuation stood in front of the run and everything from
/// the first punctuation behind it left out.
///
/// One rule covers the whole suffix class rather than a list of the
/// spellings somebody happened to try. `hooks`, `HOOKS`, `hooks.json`,
/// `hooks;`, `hooks.`, `hooks;jsessionid=x`, `hooks%3B`, `hooks%00x`,
/// `hooks%20`, `hooks%40x`, `hooks%zz` and `.hooks` all read `hooks`,
/// and `SEARCH`, `GRAPHQL.json`, `rate_limit.` and `api/%76%33/`'s
/// `v3` come along with them. Paths are case-sensitive in principle
/// and nobody here has confirmed that GitHub's front end honours a
/// format or matrix suffix, but that's the habit this wrapper refuses
/// to depend on in the other direction: reading `hooks.json` as an
/// ordinary write costs a refusal when the front end does route it,
/// while reading it as hooks costs one only for an endpoint under
/// `repos/o/r/` that no documented call spells that way. A NUL ends
/// the segment first, since a reader in C would stop there, and
/// trailing `-`/`_` goes with the punctuation.
///
/// This is a comparison, not a rewrite. It runs only where
/// [`canonical_endpoint_segments`] knows a structural word belongs,
/// so it never touches a branch, a label, a file in `contents/` or a
/// repository whose name carries a dot.
fn structural_core(segment: &str) -> String {
    let decoded = fully_decoded_segment(segment);
    let bytes = &decoded[..decoded
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(decoded.len())];
    let word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let Some(start) = bytes.iter().position(word) else {
        return String::new();
    };
    let end = bytes[start..]
        .iter()
        .position(|b| !word(b))
        .map_or(bytes.len(), |n| start + n);
    let core = &bytes[start..end];
    let core = core
        .iter()
        .position(|b| b.is_ascii_alphanumeric())
        .map_or(&[][..], |n| &core[n..]);
    let core = core
        .iter()
        .rposition(|b| b.is_ascii_alphanumeric())
        .map_or(&[][..], |n| &core[..=n]);
    String::from_utf8_lossy(core).to_ascii_lowercase()
}

/// How far a segment climbs, when it spells a dot segment in any of
/// the shapes a front end might clean: `.`, `..`, `...`, `..;`,
/// `..;params`, `..%3B`, `..%00x`, an escaped space around the dots,
/// or a segment that's matrix parameters and nothing else (`;x`,
/// which names no place at all). The shown form cleans only the exact
/// dot segments, since a file may really be called `...`; a judgment
/// can't afford that courtesy, because `x/..;/repos/o/r/hooks` is the
/// dot spelling with a semicolon on it.
fn dot_segment(segment: &str) -> Option<usize> {
    let decoded = fully_decoded_segment(segment);
    let end = decoded
        .iter()
        .position(|b| matches!(b, 0 | b';' | b'?' | b'#'))
        .unwrap_or(decoded.len());
    let bytes = &decoded[..end];
    let blank = |b: &u8| *b <= b' ' || *b == 0x7f;
    let start = bytes.iter().position(|b| !blank(b)).unwrap_or(bytes.len());
    let stop = bytes
        .iter()
        .rposition(|b| !blank(b))
        .map_or(start, |n| n + 1);
    let bytes = &bytes[start..stop];
    if bytes.is_empty() {
        Some(1)
    } else if bytes.iter().all(|b| *b == b'.') {
        Some(if bytes.len() == 1 { 1 } else { 2 })
    } else {
        None
    }
}

/// The structural words that may stand behind `actions/permissions`
/// and behind a branch's `protection`. A tail word nobody named stays
/// as spelled, so an endpoint GitHub adds later still counts as the
/// admin call its prefix makes it, and an allowlist entry for it has
/// to name it exactly.
const PERMISSIONS_TAIL: &[&str] = &[
    "access",
    "artifact-and-log-retention",
    "repositories",
    "selected-actions",
    "selected-repositories",
    "workflow",
];
const PROTECTION_TAIL: &[&str] = &[
    "apps",
    "contexts",
    "enforce_admins",
    "required_pull_request_reviews",
    "required_signatures",
    "required_status_checks",
    "restrictions",
    "teams",
    "users",
];

/// Replace the segment at `at` with the structural word it spells,
/// when it spells one of `words`, and say whether it did.
fn canonical_word(segments: &mut [String], at: usize, words: &[&str]) -> bool {
    let Some(segment) = segments.get(at) else {
        return false;
    };
    let core = structural_core(segment);
    match words.iter().find(|w| **w == core) {
        Some(word) => {
            segments[at] = (*word).to_string();
            true
        }
        None => false,
    }
}

/// The structural words behind `repos/o/r/` or `orgs/o/`, starting at
/// `at`, with the tail each one governs.
fn canonical_admin_tail(segments: &mut [String], at: usize, words: &[&str]) {
    if !canonical_word(segments, at, words) {
        return;
    }
    match segments[at].clone().as_str() {
        "actions" => {
            if canonical_word(segments, at + 1, &["permissions"]) {
                for i in at + 2..segments.len() {
                    canonical_word(segments, i, PERMISSIONS_TAIL);
                }
            }
        }
        "branches" => {
            // A branch name may hold slashes, so which segment is the
            // protection word isn't settled by counting. Every
            // segment behind the branch's first component that spells
            // it counts, which is the reading `admin_only` always
            // took of the exact spelling: a branch really called
            // `feat/protection.json` is the one name this gives up,
            // and a router that strips a format suffix couldn't tell
            // it from `feat`'s protection either. The first component
            // stays data (`branches/protection` is a branch), the
            // rest of the name stays exact in case, dots and
            // semicolons alike, and a trailing `rename` is structural
            // because renaming is what that place means.
            let mut protection = None;
            for i in at + 2..segments.len() {
                if canonical_word(segments, i, &["protection"]) && protection.is_none() {
                    protection = Some(i);
                }
            }
            if let Some(first) = protection {
                for i in first + 1..segments.len() {
                    canonical_word(segments, i, PROTECTION_TAIL);
                }
            }
            if segments.len() >= at + 3 {
                let last = segments.len() - 1;
                canonical_word(segments, last, &["rename"]);
            }
        }
        _ => {}
    }
}

/// An endpoint as every judgment reads it: the shown form's segments,
/// with dot spellings cleaned, any Enterprise prefix dropped, and a
/// structural word in a structural place replaced by the word itself.
///
/// This is the one place the admin check, the admin allowlist, search,
/// GraphQL and the free rate limit all read from, because they used to
/// read three different amounts of cleaning — the admin check dropped
/// `api/v3/` and folded case, the allowlist dropped it again by its
/// own rule, and search looked for a `search/` prefix on an endpoint
/// the normaliser had kept whole, so the documented Enterprise URL
/// `https://tenant.ghe.com/api/v3/search/issues` charged a read.
///
/// - Dot and matrix segments go first, in every shape
///   [`dot_segment`] knows, clamped at the root.
/// - A leading `api/v3`, `api` or `v3` then drops, however it's
///   spelled (`API/V3`, `api/%76%33`, `api.json/v3;`), and it drops
///   repeatedly. Enterprise Server puts REST under `/api/v3/` and
///   GraphQL under `/api/graphql`, a full URL carries whichever one
///   applies, and no documented endpoint on the api host starts with
///   a resource called `api`, so the prefix isn't worth preserving
///   for a judgment. The shown endpoint keeps it.
/// - The root and the places a resource name belongs in — under
///   `repos/o/r/` and `orgs/o/`, behind `actions/`, and a branch's
///   `protection` and its tail — then read through
///   [`structural_core`]. Only those places do. An owner, a
///   repository, a branch, a label, a `contents/` path, a ruleset or
///   hook id and a collaborator all stay exactly as the shown form
///   spelled them, which is why this can't turn a label called hooks,
///   a file called `hooks.json` or a branch called `Main` into
///   something else, and why the allowlist can compare the result
///   exactly and still tell `Main` from `main`.
///
/// A root nobody named keeps its segments, so an endpoint this table
/// doesn't know is priced by its method exactly as it was. The one
/// judgment that looks past the root is GraphQL's, in [`is_graphql`].
/// These segments haven't met the credential scrubber (see
/// [`cleaned_endpoint`]), so a caller that shows them scrubs them.
pub(crate) fn canonical_endpoint_segments(endpoint: &str) -> Vec<String> {
    let cleaned = cleaned_endpoint(endpoint);
    let mut segments: Vec<String> = Vec::new();
    for segment in cleaned.split('/').filter(|s| !s.is_empty()) {
        match dot_segment(segment) {
            Some(2) => {
                segments.pop();
            }
            Some(_) => {}
            None => segments.push(segment.to_string()),
        }
    }
    // An offset, drained once: `drain(..1)` per prefix segment
    // shifts every segment behind it, and an endpoint spelling
    // `api/` thirty thousand times is a legal argument.
    let mut first = 0;
    while segments.len() - first > 1 {
        match structural_core(&segments[first]).as_str() {
            "api" if structural_core(&segments[first + 1]) == "v3" => first += 2,
            "api" | "v3" => first += 1,
            _ => break,
        }
    }
    let mut segments = segments.split_off(first);
    if segments.is_empty() {
        return segments;
    }
    if canonical_word(&mut segments, 0, &["search", "graphql", "rate_limit"]) {
        return segments;
    }
    if canonical_word(&mut segments, 0, &["repos"]) {
        canonical_admin_tail(
            &mut segments,
            3,
            &["actions", "hooks", "rulesets", "branches", "collaborators"],
        );
    } else if canonical_word(&mut segments, 0, &["orgs"]) {
        canonical_admin_tail(&mut segments, 2, &["actions", "hooks", "rulesets"]);
    }
    segments
}

/// Parsed `gh api` arguments.
#[derive(Debug, Default, Clone)]
pub struct ApiArgs {
    /// The last explicit `-X/--method` value, for a caller that wants the one pflag
    /// would keep. Pricing and the admin check read [`ApiArgs::methods`] instead.
    pub method: Option<String>,
    /// Every explicit `-X/--method` value, in its shown form and in order. A priced
    /// flag takes its most conservative occurrence, as `--limit` does, so a `GET`
    /// standing after a `DELETE` doesn't unprice the delete beside it.
    pub methods: Vec<String>,
    /// `-f/--raw-field key=value` pairs, verbatim.
    pub raw_fields: Vec<String>,
    /// `-F/--field key=value` pairs, verbatim (`@file` and `@-` read a file or stdin).
    pub typed_fields: Vec<String>,
    /// The last `--input FILE` (`-` = stdin). Inspection reads [`ApiArgs::inputs`].
    pub input: Option<String>,
    /// Every `--input` value, in order, for the same reason as the methods: a query
    /// file standing after a mutation, or after stdin, can't vouch for the first one.
    pub inputs: Vec<String>,
    /// Every `-H/--header` value, in order. The wrapper refuses a credential
    /// header outright, because gh lets one win over the environment.
    pub headers: Vec<String>,
    /// Every `--hostname` value, in order. gh honours the last one, while the
    /// wrapper judges them all, so a line naming two hosts can't depend on
    /// which occurrence a reader thinks won.
    pub hostnames: Vec<String>,
    /// Where each present `--hostname` stands in the parsed slice, as
    /// `(start, end, value)`, so the wrapper can strip an empty one or
    /// rewrite a same-host spelling without touching body text that
    /// merely looks like the flag.
    pub hostname_spans: Vec<(usize, usize, String)>,
    /// `--paginate` on in any occurrence. A single `--paginate=false` is off, while a
    /// later false doesn't unprice the pagination standing beside it, as with `--limit`.
    pub paginate: bool,
    /// `--slurp`, resolved the same way.
    pub slurp: bool,
    /// `-i/--include`, as gh resolves it (`-i=false` is off, and the last one wins):
    /// it describes the output rather than pricing the call.
    pub include: bool,
    /// Positional arguments. Every one of them is an endpoint to the classifier.
    pub positionals: Vec<String>,
    /// Every `--preview` value, in order. Gh turns one into an
    /// `Accept` header, so it has to hold the short hyphenated shape
    /// of a preview name before anything can judge the line; a short
    /// hyphenated word can't be told from a name, and isn't claimed to be.
    pub previews: Vec<String>,
    /// First flag the parser did not recognise.
    pub unknown: Option<String>,
    /// Consumed values no other reader judges, beside what a
    /// refusal may call each one: a method, a cache duration
    /// and a boolean's inline value, which name no text, and a
    /// bundled shorthand token whole where a boolean letter
    /// stands in front of an attached value. That token is the
    /// dash-headed target `-https://e.com/a user:FAKE-…` exactly
    /// as readily as it is help beside a template, and dropping
    /// it into the template is how the api seat alone ran what
    /// every other seat refused. A template or a jq query
    /// spelled as itself stays text, attached first letter
    /// included, and fields, headers, hostnames, previews and
    /// inputs keep the readers that already judge them.
    pub(crate) judged: Vec<(String, String)>,
}

impl ApiArgs {
    /// Every `--input` to inspect, a hand-built `input` included.
    pub(crate) fn all_inputs(&self) -> Vec<&String> {
        if self.inputs.is_empty() {
            self.input.iter().collect()
        } else {
            self.inputs.iter().collect()
        }
    }

    /// Every explicit method to price, a hand-built `method` included.
    fn all_methods(&self) -> Vec<&String> {
        if self.methods.is_empty() {
            self.method.iter().collect()
        } else {
            self.methods.iter().collect()
        }
    }
}

const API_VALUE_SHORT: &[char] = &['X', 'H', 'f', 'F', 'q', 't', 'p'];
const API_BOOL_SHORT: &[char] = &['i', 'h'];
const API_VALUE_LONG: &[&str] = &[
    "method",
    "header",
    "raw-field",
    "field",
    "jq",
    "template",
    "preview",
    "input",
    "cache",
    "hostname",
];
// Checked against `gh api --help` of gh 2.104.0. A missing boolean here
// doesn't just mischarge the call: an unrecognised api flag refuses, so a
// stale table rejects a documented line and blames the caller.
const API_BOOL_LONG: &[&str] = &[
    "allow-escape-sequences",
    "include",
    "paginate",
    "silent",
    "slurp",
    "verbose",
    "help",
];

/// Whether a `gh api` long flag takes a value, from the exact parser's
/// own tables above. The body scan asks here rather than keeping its
/// own list, so the two readers of one command line can't disagree
/// about which word is a flag's value and which is the body behind it.
pub(crate) fn api_long_takes_value(name: &str) -> bool {
    API_VALUE_LONG.contains(&name)
}

/// [`api_long_takes_value`] for a shorthand.
pub(crate) fn api_short_takes_value(ch: char) -> bool {
    API_VALUE_SHORT.contains(&ch)
}

/// An api method as anything shown or stored may carry it: only a
/// method gh could send keeps its name, upper-case. The value reaches
/// the command, the reason, `ApiCall` and the argument summary, so
/// `-X PLANTED` mustn't put a caller word in any of them; an
/// unrecognised method already classified as a write, and `<method>`
/// keeps it one.
pub(crate) fn shown_method(value: &str) -> String {
    let upper = value.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "PATCH" | "DELETE" | "TRACE" | "CONNECT"
    ) {
        upper
    } else {
        "<method>".to_string()
    }
}

fn api_store(a: &mut ApiArgs, name: &str, value: String) {
    match name {
        "X" | "method" => {
            a.method = Some(shown_method(&value));
            a.methods.push(shown_method(&value));
        }
        "f" | "raw-field" => a.raw_fields.push(value),
        "F" | "field" => a.typed_fields.push(value),
        "input" => {
            a.input = Some(value.clone());
            a.inputs.push(value);
        }
        "H" | "header" => a.headers.push(value),
        "p" | "preview" => a.previews.push(value),
        "hostname" => a.hostnames.push(value),
        _ => {}
    }
}

/// Parse the arguments that follow `gh api` with pflag semantics: `--flag value` consumes the
/// next argument even when it starts with `-`, short flags combine (`-iXPOST`), and `--` ends
/// flag parsing.
pub fn parse_api(rest: &[String]) -> ApiArgs {
    let mut a = ApiArgs::default();
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].as_str();
        i += 1;
        if t == "--" {
            a.positionals.extend(rest[i..].iter().cloned());
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (long, None),
            };
            if API_VALUE_LONG.contains(&name) {
                let at = i - 1;
                let present = inline.is_some() || rest.get(i).is_some();
                let value = match inline {
                    Some(v) => v,
                    None => {
                        let v = rest.get(i).cloned().unwrap_or_default();
                        i += 1;
                        v
                    }
                };
                if name == "hostname" && present {
                    a.hostname_spans
                        .push((at, i.min(rest.len()), value.clone()));
                }
                if matches!(name, "method" | "cache") {
                    a.judged
                        .push((format!("the value of `--{name}`"), value.clone()));
                }
                api_store(&mut a, name, value);
            } else if API_BOOL_LONG.contains(&name) {
                // pflag: `--flag` is true and `--flag=VALUE` is VALUE. A value gh cannot
                // read as a boolean counts as true. Pagination prices the call, so any
                // occurrence that's on keeps it on; `--include` only describes the output,
                // and it keeps pflag's last occurrence.
                let on = inline
                    .as_deref()
                    .is_none_or(|v| crate::guard::parse_go_bool(v) != Some(false));
                if let Some(value) = &inline {
                    a.judged
                        .push((format!("the value of `--{name}`"), value.clone()));
                }
                match name {
                    "paginate" => a.paginate |= on,
                    "slurp" => a.slurp |= on,
                    "include" => a.include = on,
                    _ => {}
                }
            } else if a.unknown.is_none() {
                a.unknown = Some(t.to_string());
            }
            continue;
        }
        if is_flag(t) {
            let chars: Vec<char> = t[1..].chars().collect();
            let mut j = 0;
            while j < chars.len() {
                let c = chars[j];
                if API_VALUE_SHORT.contains(&c) {
                    let attached: String = chars[j + 1..].iter().collect();
                    let value = if attached.is_empty() {
                        let v = rest.get(i).cloned().unwrap_or_default();
                        i += 1;
                        v
                    } else {
                        attached.strip_prefix('=').unwrap_or(&attached).to_string()
                    };
                    if c == 'X' {
                        a.judged
                            .push(("the value of `-X`".to_string(), value.clone()));
                    }
                    if j > 0 && !attached.is_empty() {
                        a.judged
                            .push(("a bundled api flag".to_string(), t.to_string()));
                    }
                    api_store(&mut a, &c.to_string(), value);
                    break;
                } else if API_BOOL_SHORT.contains(&c) {
                    // pflag gives a boolean shorthand followed by `=` the rest of the token as
                    // its value (`-i=false`); otherwise the shorthand is true.
                    let inline: Option<String> =
                        (chars.get(j + 1) == Some(&'=')).then(|| chars[j + 2..].iter().collect());
                    let on = inline
                        .as_deref()
                        .is_none_or(|v| crate::guard::parse_go_bool(v) != Some(false));
                    if c == 'i' {
                        a.include = on;
                    }
                    if let Some(value) = &inline {
                        a.judged
                            .push((format!("the value of `-{c}`"), value.clone()));
                    }
                    if inline.is_some() {
                        break;
                    }
                    j += 1;
                } else {
                    if a.unknown.is_none() {
                        a.unknown = Some(t.to_string());
                    }
                    break;
                }
            }
            continue;
        }
        a.positionals.push(t.to_string());
    }
    a
}

/// A flag's name without its value: `--token=X` is `--token`, `-tX` is `-t`.
pub(crate) fn flag_name(flag: &str) -> String {
    if flag == "--" {
        return "--".to_string();
    }
    if let Some(long) = flag.strip_prefix("--") {
        format!(
            "--{}",
            crate::guard::shown_flag(long.split('=').next().unwrap_or(""))
        )
    } else {
        flag.chars().take(2).collect()
    }
}

/// True when `text` contains `word` delimited by non-identifier characters.
pub fn contains_word(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = 0;
    while let Some(pos) = text[start..].find(word) {
        let at = start + pos;
        let end = at + word.len();
        let before_ok = at == 0 || !is_ident(bytes[at - 1]);
        let after_ok = end >= bytes.len() || !is_ident(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        start = at + 1;
    }
    false
}

/// Largest file the classifier reads to inspect a GraphQL document.
pub const MAX_INSPECT_BYTES: u64 = 1 << 20;

/// Read a regular file of at most [`MAX_INSPECT_BYTES`] as UTF-8; anything else is `None`.
fn read_small(path: &str) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_INSPECT_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    file.take(MAX_INSPECT_BYTES + 1)
        .read_to_string(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_INSPECT_BYTES {
        return None;
    }
    Some(buf)
}

/// Spacing Unicode doesn't call whitespace, but pasted text carries
/// anyway: every assigned format character (category Cf, the full
/// Egyptian range U+13430–U+1343F included), the other assigned
/// default-ignorables, variation selectors in both planes, and the
/// characters Unicode names as blanks, fillers or spaces outside
/// those classes — Hangul, Braille, Egyptian full and half blanks,
/// an ideographic half fill space, SignWriting location spaces, and
/// the Devanagari, Manichaean, Newa, Dives Akuru, Bhaiksuki, Kawi
/// and Khitan fillers. A mirror modifier that renders as nothing
/// itself stands with the Egyptian blanks and the musical format
/// and combining range; lost signs, damaged modifiers, viramas and
/// phonetic combining marks, visible word
/// separators and blank symbols don't, and neither do unassigned
/// points however a default-ignorable range is spelled.
/// `char::is_whitespace` is the Unicode White_Space property beside
/// them — a non-breaking space, the em, thin, ideographic, narrow
/// non-breaking, ogham and medium mathematical spaces, a next-line,
/// and the line and paragraph separators included — and controls
/// answer the way they already did in ASCII. The union is 544 code
/// points.
pub(crate) fn unicode_spacing(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{034f}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061c}'
                | '\u{06dd}'
                | '\u{070f}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08e2}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{2800}'
                | '\u{303f}'
                | '\u{3164}'
                | '\u{a8f9}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{10af6}'
                | '\u{110bd}'
                | '\u{110cd}'
                | '\u{1144e}'
                | '\u{11945}'
                | '\u{11c44}'..='\u{11c45}'
                | '\u{11f48}'
                | '\u{13430}'..='\u{13442}'
                | '\u{16fe4}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d182}'
                | '\u{1da7f}'..='\u{1da80}'
                | '\u{e0001}'
                | '\u{e0020}'..='\u{e007f}'
                | '\u{e0100}'..='\u{e01ef}'
        )
}

/// One text with its non-ASCII marks read the way ASCII ones are,
/// for every parameter and name reader below.
///
/// The readers used to know ASCII bytes alone, so a non-breaking
/// space pasted into `query.py is:issue` wasn't a word break at all:
/// the narrow key ran back over it, the qualifier glued itself to
/// the filename, and pagination refused the search at 75 again, down
/// to the charge. A non-ASCII mark isn't a letter just because its
/// bytes are high, either, which is how `query` and `x` with an em
/// dash or an emoji between them spelled one piece nobody recognised
/// where `query!x` carries the document. So spacing becomes a space,
/// a letter or a digit stays itself (`café` and `query.é` don't
/// move), and every other non-ASCII mark — punctuation, symbols,
/// combining marks, a replacement character — becomes a quote, the
/// soft ASCII punctuation that divides pieces without separating
/// parameters or introducing a valueless name. ASCII text, and text
/// whose non-ASCII is all letters, comes back borrowed.
fn normalized_marks(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_ascii()
        || text
            .chars()
            .all(|c| c.is_ascii() || (c.is_alphanumeric() && !unicode_spacing(c)))
    {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(
        text.chars()
            .map(|c| {
                if c.is_ascii() {
                    c
                } else if unicode_spacing(c) {
                    ' '
                } else if c.is_alphanumeric() {
                    c
                } else {
                    '"'
                }
            })
            .collect(),
    )
}

/// One parameter the decoded superset reading found in an endpoint
/// or another body value, as ranges into the decoded text rather
/// than copies of it.
///
/// Ranges are the whole performance story here. The first version
/// stored the value and everything behind the `=` as owned strings
/// for every assignment, and a legal 120 KB endpoint spelling `a=`
/// sixty thousand times made a release build take eleven seconds
/// and nearly 7 GB, because each parameter copied the suffix behind
/// it. A range costs the same however long the tail is, and the
/// readers below only ever scan a tail they actually need, once.
///
/// `value` stops at the next parameter separator, which is the
/// reading an admin field or a method override wants. `rest` is
/// everything behind the assignment for a valued parameter, because
/// a GraphQL document may hold any of those separators inside itself
/// and nobody here knows which one a front end would stop at. A
/// valueless parameter (`hooks;private`, `graphql;query`) has no
/// rest at all.
struct EndpointParameter {
    key: std::ops::Range<usize>,
    /// Everything since the last hard separator (`= : ? # & ; , |`),
    /// for the GraphQL reader alone. The narrow key stops at the
    /// first space or quote, so `graphql;qu ery=mutation{x}` read
    /// back as `ery` while the field and the `?` spelling of the
    /// same name wrote; the wide range keeps the whole name the
    /// caller spelled in that segment. Admin fields and overrides
    /// keep the narrow key, because a fragment a restricted entry
    /// never named already refuses there, and widening it would
    /// charge ordinary paths for the segments in front of them.
    wide_key: std::ops::Range<usize>,
    value: std::ops::Range<usize>,
    rest: Option<std::ops::Range<usize>>,
    /// Whether this parameter names a field an admin entry or the
    /// override check should answer for. A colon behind a name
    /// nobody can read — `query[ x ]:mutation{y}`, and beside it a
    /// time, an empty name or an IPv6 piece — still assigns for the
    /// GraphQL reader, because the wide segment is the name that
    /// matters there. Digits and an empty name don't name a field,
    /// though, which is what keeps `12:30`, `::1` and `hooks;:x` the
    /// ordinary calls they are.
    field: bool,
}

/// The decoded superset reading of one text: the text itself, kept
/// once, beside every parameter standing in it.
pub(crate) struct DecodedParameters {
    text: String,
    parameters: Vec<EndpointParameter>,
}

impl DecodedParameters {
    fn key(&self, parameter: &EndpointParameter) -> &str {
        &self.text[parameter.key.clone()]
    }

    /// Every field name these parameters send, each name whole and
    /// under its last dotted or bracketed piece as well, because
    /// `hooks.private=true` and `nested[private]=true` shouldn't
    /// answer to a name an entry happened to allow for something
    /// else. An empty name stands too, so the caller can call the
    /// field set unknown rather than quietly dropping a parameter
    /// nobody can name. Keys don't overlap — an assignment's key
    /// stops at the assignment before it — so copying them stays
    /// linear in the endpoint however many there are.
    pub(crate) fn field_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for parameter in self.parameters.iter().filter(|parameter| parameter.field) {
            let key = self.key(parameter);
            out.push(key.to_string());
            if let Some(suffix) = key
                .rsplit(['.', '[', ']'])
                .find(|piece| !piece.is_empty())
                .filter(|suffix| *suffix != key)
            {
                out.push(suffix.to_string());
            }
        }
        out
    }

    /// Whether any parameter asks the server to read the call as
    /// another method, with something standing where its value
    /// belongs.
    fn has_override(&self) -> bool {
        self.parameters.iter().any(|parameter| {
            parameter.field
                && !parameter.value.is_empty()
                && crate::identity::method_override_key(self.key(parameter))
        })
    }
}

/// The bytes a parameter key is made of. A dot and brackets stay in,
/// so `nested[private]` and `a.b` keep the name their caller
/// spelled, and a non-ASCII byte stays in too — the text has met
/// [`normalized_marks`] by then, so only a letter or a digit carries
/// one. `privateé` and a bare `é` used to read back as `private`
/// and nothing at all, which
/// admitted both beside a restricted entry, and an unreadable name
/// has to stay visible so the readers can fail closed on it.
/// Every other punctuation mark, a control character and a space
/// included, can stand in front of a key instead.
fn parameter_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']') || b >= 0x80
}

/// What can separate one parameter from the next in the decoded
/// superset reading: the separators themselves, and the whitespace
/// and control characters an escape may have been hiding
/// (`hooks%20private=true`, `hooks%00private=true`).
fn parameter_separator(b: u8) -> bool {
    matches!(b, b'?' | b'#' | b'&' | b';' | b',' | b'|') || b <= b' ' || b == 0x7f
}

/// The punctuation that can hang off the end of a key without
/// changing which key it is: spacing and controls in every spelling
/// (`private%20=`, `query%0B=`, `query%1F=`, `query%7F=`), quotes,
/// and the closing or trailing marks of `query!=`, `(query)=`,
/// `query@=`, `query/=`. A separator isn't one of them, because
/// `hooks;=x` names no parameter at all rather than one called
/// `hooks`, and neither assignment character is, since skipping
/// one would let every `=` in a run of them rescan the key behind
/// the first.
fn key_trailing_junk(b: u8) -> bool {
    b <= b' '
        || b == 0x7f
        || matches!(
            b,
            b'"' | b'\''
                | b'`'
                | b'!'
                | b')'
                | b'}'
                | b'>'
                | b'~'
                | b'*'
                | b'@'
                | b'^'
                | b'%'
                | b'$'
                | b'/'
                | b'\\'
        )
}

/// Whether a colon at `at` assigns a value to `key`, rather than
/// doing one of a colon's ordinary jobs.
///
/// The credential and override scans always read a colon, while this
/// superset knew only `=`, so `hooks;private:true`,
/// `graphql;query:mutation{x}` and `user?_method:DELETE` all
/// disappeared from it. No convention anyone here knows assigns
/// with a colon, which makes this hygiene rather than a blocker,
/// but a superset that silently drops a parameter isn't quite a
/// superset, and failing closed is cheap where the name is shaped
/// like one. The careful part is the colons an ordinary endpoint is
/// full of, and two questions keep them ordinary rather than one.
/// Whether a colon assigns at all is answered here, because a space
/// before a closing bracket leaves the narrow key as `]` alone and
/// `query[ x ]:mutation{y}` wasn't an assignment anyone read, where
/// the `=` spelling at least reached a guard that discarded it.
/// Whether the parameter names a field is [`colon_field`]'s question
/// beside it, which is what keeps a time, a date, a ratio, an empty
/// name and an IPv6 piece (`12:30`, `2020-01-01T00:00:00Z`, `16:9`,
/// `hooks;:x`, `::1`) from charging an admin entry for a field
/// nobody sent. A colon still doesn't assign where it's doing a
/// colon's ordinary job:
///
/// - a colon with two slashes behind it is a scheme's
///   (`https://api.github.com/repos/o/r/hooks` and `custom://x` have
///   to stay the admitted calls they are), and a known scheme keeps
///   its colon even half-spelled (`https:api.github.com/...`). One
///   slash doesn't make a scheme here, though, since
///   `custom:tenant/x` already names a field and `private:/true`
///   shouldn't answer differently for want of a word;
/// - digits behind the colon that end at a slash are a port
///   (`api.github.com:8443/repos/...`, `localhost:8443/x`), because
///   an authority with anything behind it has that slash. Digits
///   that end the text or meet a separator aren't a path's port, so
///   `private:1`, `private:1;name=x` and `a.private:8443&name=x`
///   assign, however host-shaped the dotted name looks.
///
/// What's left charges a little. A search qualifier, a label like
/// `priority:high`, a GraphQL argument like `a(b:1)`, the named
/// pieces of an IPv6 literal, a host and port with no path in a value
/// (`name=api.example.com:8443`), a one-slash scheme
/// (`name=custom:/x`) and a URL inside a value
/// (`callback=a,custom:tenant/x`) all name fields here, so a
/// restricted admin entry refuses an endpoint carrying one unless
/// it names that field too, exactly as a `=` inside a branch
/// already did. An ordinary endpoint doesn't move: those fields
/// only answer to an admin entry, an override check and a GraphQL
/// document, and a colon behind a name that isn't one of those
/// changes no class.
fn colon_assignment(text: &str, key: &str, at: usize) -> bool {
    if ["https", "http", "ssh", "git", "ftp", "file", "ws", "wss"]
        .iter()
        .any(|scheme| key.eq_ignore_ascii_case(scheme))
    {
        return false;
    }
    let rest = &text[at + 1..];
    if rest.starts_with("//") || rest.starts_with("\\\\") {
        return false;
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    !(digits > 0 && rest[digits..].starts_with(['/', '\\']))
}

/// Whether a colon's parameter names a field. A component that
/// begins with a letter, an underscore or a non-ASCII letter does,
/// and so does a closing bracket or a dot standing alone, since
/// `hooks;private[ x ]:1` sends something nobody can name exactly
/// as its `=` spelling does. Digits, an empty name and an opening
/// bracket don't: a time's `12`, a ratio, `hooks;:x` and the `[` of
/// `https://[::1]/repos/o/r/hooks` aren't fields an admin entry
/// could list, and `::1` has to keep running.
fn colon_field(key: &str) -> bool {
    (!key.bytes().any(|b| b.is_ascii_alphanumeric())
        && key.bytes().any(|b| matches!(b, b']' | b'.')))
        || key.split(['.', '[', ']']).any(|component| {
            component
                .trim_start_matches('-')
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b >= 0x80)
        })
}

/// Every parameter in the whole text, decoded to a fixed point first
/// so an escaped separator can't hide one, or `None` when the
/// escapes nest past the decoding bound.
///
/// The scan doesn't anchor on `?` or `#`, because the canonical
/// segments beside it already read `hooks;private=true` as `hooks`
/// and `graphql%3B...` as `graphql`: a matrix suffix is precisely
/// the front-end habit this code won't lean on, and a reader that
/// returned nothing without a query mark contradicted the segments
/// rather than merely trusting GitHub. So every `=` answers, with
/// the name read back over the key bytes behind it the way the
/// credential scan reads one, which makes `;`, `%3B`, `,`, `&`,
/// `|`, `.`, `:`, `/`, `%00`, `%20` and `.json;` one question
/// rather than a list of spellings. Spacing, quoting and trailing
/// punctuation in front of the `=` go first, since
/// `private%20=true`, `query%0B=` and `(query)=` are the same
/// parameter, and a `=` with no name at all stands as an empty one
/// rather than vanishing, because `hooks;=x` and `graphql;!!!=x`
/// send something nobody can name. A colon assigns too unless it's
/// doing a colon's ordinary job, as [`colon_assignment`] spells
/// out, although digits and an empty name name no field. A
/// valueless name behind a separator counts beside them
/// (`hooks;private`, `?query&x=1`), and so does one behind the
/// other punctuation a suffix can hang off a segment with
/// (`hooks@private`, `hooks!private`, `hooks(private)`), although a
/// name with more text behind its space doesn't, because
/// `,query R{y}` inside a document is a second operation rather
/// than an empty parameter, and neither does one behind a slash or
/// a dot, since every path segment would name a field then.
///
/// This is a superset, and it charges for that. A `=` inside a
/// branch or a file name names a field here, so a restricted admin
/// entry refuses such a call unless it names that field too, and a
/// word behind a comma in a query value is a field as well. Nothing
/// here knows which of these spellings GitHub honours; the safe
/// side of that doubt is the one that refuses.
///
/// The scan is linear in the text. The separator positions come from
/// one pass and a pointer walks them as the assignments go by, so a
/// value with no separator behind it doesn't rescan the tail for
/// every `=` in it; keys and valueless names don't overlap; and
/// nothing here copies a value or a tail, whatever shape the text
/// takes — many assignments, many separators, many quotes or a long
/// encoding chain (the identity reader bounds that one at its own
/// rounds, each of them linear).
pub(crate) fn decoded_endpoint_parameters(endpoint: &str) -> Option<DecodedParameters> {
    // Escapes come off first, so a percent-escaped non-breaking
    // space meets the same normalization a pasted one does.
    let text = normalized_marks(&crate::identity::percent_decoded(endpoint)?.replace('+', " "))
        .into_owned();
    let bytes = text.as_bytes();
    let separators: Vec<usize> = bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| parameter_separator(**b))
        .map(|(at, _)| at)
        .collect();
    let mut separator_at = 0;
    // Where the hard segment standing at each byte began, from one
    // pass: scanning back to it for every valueless name in a long
    // segment would cost the square of the segment.
    let mut wide_starts = Vec::with_capacity(bytes.len() + 1);
    let mut wide_start = 0;
    for (at, b) in bytes.iter().enumerate() {
        wide_starts.push(wide_start);
        if matches!(b, b'=' | b':' | b'?' | b'#' | b'&' | b';' | b',' | b'|') {
            wide_start = at + 1;
        }
    }
    wide_starts.push(wide_start);
    let mut parameters = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        if !matches!(b, b'=' | b':') {
            continue;
        }
        let mut end = i;
        while end > 0 && key_trailing_junk(bytes[end - 1]) {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && parameter_key_byte(bytes[start - 1]) {
            start -= 1;
        }
        if b == b':' && !colon_assignment(&text, &text[start..end], i) {
            continue;
        }
        if start == end && i > 0 && matches!(bytes[i - 1], b'=' | b':') {
            // The assignment before it already carries everything
            // behind this one in its own tail, so an empty name here
            // would only charge for `name==x` twice.
            continue;
        }
        // Spacing in front of the value doesn't make it empty, so
        // `_method=%20DELETE` still holds one. The runs a value can
        // skip don't overlap, because the next assignment stands
        // behind them.
        let mut value_start = i + 1;
        while value_start < bytes.len()
            && (bytes[value_start].is_ascii_whitespace() || bytes[value_start] == 0)
        {
            value_start += 1;
        }
        while separator_at < separators.len() && separators[separator_at] < value_start {
            separator_at += 1;
        }
        let value_end = separators.get(separator_at).copied().unwrap_or(bytes.len());
        parameters.push(EndpointParameter {
            key: start..end,
            wide_key: wide_starts[i]..end,
            value: value_start..value_end.max(value_start),
            rest: Some(i + 1..bytes.len()),
            field: b == b'=' || colon_field(&text[start..end]),
        });
    }
    // What can introduce a valueless name, and what can end one. A
    // brace or a parenthesis behind a name is a document's own
    // furniture (`query{y}`, an argument list), so neither counts
    // here, while the closing marks do, since `hooks(private)` ends
    // its name at the parenthesis it closes.
    let boundary = |b: u8| {
        parameter_separator(b)
            || matches!(
                b,
                b'@' | b'!' | b'$' | b'~' | b'^' | b'*' | b'%' | b'(' | b'<'
            )
    };
    let terminator = |b: u8| {
        parameter_separator(b)
            || matches!(
                b,
                b'@' | b'!' | b'$' | b'~' | b'^' | b'*' | b'%' | b')' | b'>'
            )
    };
    for (i, &b) in bytes.iter().enumerate() {
        if !boundary(b) {
            continue;
        }
        let mut start = i + 1;
        while start < bytes.len() && matches!(bytes[start], b'"' | b'\'' | b'`') {
            start += 1;
        }
        let mut end = start;
        while end < bytes.len() && parameter_key_byte(bytes[end]) {
            end += 1;
        }
        if start == end {
            continue;
        }
        let mut after = end;
        while after < bytes.len() && matches!(bytes[after], b'"' | b'\'' | b'`' | b' ' | b'\t') {
            after += 1;
        }
        // An assignment behind the trailing punctuation means the
        // valued scan above already has this name, so `(query)=x`
        // doesn't also stand here as an empty query beside its own
        // document, and ordinary text means it was never a
        // parameter at all.
        let mut probe = end;
        while probe < bytes.len() && key_trailing_junk(bytes[probe]) {
            probe += 1;
        }
        if probe < bytes.len()
            && (bytes[probe] == b'='
                || (bytes[probe] == b':' && colon_assignment(&text, &text[start..end], probe)))
        {
            continue;
        }
        if after < bytes.len() && !terminator(bytes[after]) {
            continue;
        }
        parameters.push(EndpointParameter {
            key: start..end,
            wide_key: wide_starts[start]..end,
            value: end..end,
            rest: None,
            field: true,
        });
    }
    Some(DecodedParameters { text, parameters })
}

/// What a parameter name says about a GraphQL document, wherever
/// the name stands — an endpoint in either reading, a field, or a
/// key at any depth of an input.
///
/// One reader for every route is the point. The endpoint used to
/// fold `Query=` while the field beside it still wanted the exact
/// word, although gh moves fields into the URL for a read, so the
/// same wire spelling answered two ways depending on which half of
/// the code read it.
///
/// A name splits into components on the punctuation that separates
/// one name from another (`. [ ] / \ @ : ; , | & ? # =`), and a
/// component is a run of name pieces divided by the softer marks a
/// caller can scatter inside a word. The word counts when
/// neighbouring pieces spell it between them. That's what makes the
/// spellings one question instead of a list: `Query`, `QUERY`,
/// `'query '`, `'"query"'`, `--query`, `_query`, `(query)`,
/// `a(query)`, `qu ery`, a control character or a quote inside the
/// word, `a/query`, `a@query` and `queryé` all carry the document,
/// while `myquery`, `querystring`, `x-query`, `query-x`,
/// `123query` and `qu/ery` don't, because a hyphen, a slash or the
/// letters themselves say something else. A component with no
/// letters or digits but a non-ASCII character in it still counts
/// as a name standing there, so `query.é` has more name behind the
/// word exactly as `query.x` does. The endpoint's superset reading
/// hands this the wide key beside the narrow one, since its narrow
/// key alone would stop at the space in `graphql;qu ery=`; the
/// standard reading judges its overlapping suffixes with the exact
/// component test in [`SuffixKeys`], and the superset beside it is
/// what covers the softer spellings there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum QueryKey {
    /// The word stands last, with no brackets around it:
    /// `query`, `a.query`, `.query`, `query]`.
    Document,
    /// Brackets anywhere around the word, or another component
    /// behind it (`nested[query]`, `query[x]`, `query.x`,
    /// `query/x`): the nested form nobody can inspect as one
    /// document. Extra pieces in the word's own component
    /// (`query x`, a GraphQL argument's `query{a(b`) stay a
    /// document, because including that value is the safe reading
    /// and an ordinary argument list in a URL query has to keep
    /// reading.
    Nested,
    /// No ASCII letters or digits at all, an empty name and a bare
    /// `é` included. A
    /// parameter nobody can name might be the document, so the
    /// readers that price a request fail closed on it, while an
    /// ordinary unreadable piece of a longer name (`café`) doesn't
    /// land here at all.
    Unreadable,
    Other,
}

/// Whether one component's letters and digits spell `query`.
fn component_is_query(component: &str) -> bool {
    let mut letters = component
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase());
    letters.by_ref().eq(b"query".iter().copied()) && letters.next().is_none()
}

/// Whether a component has a name in it at all: a letter or a
/// digit in any alphabet, since spacing and the marks beside it
/// have already become ASCII in the text these readers meet.
fn component_material(component: &str) -> bool {
    component
        .chars()
        .any(|c| c.is_alphanumeric() && !unicode_spacing(c))
}

fn query_key_from(
    any_query: bool,
    has_bracket: bool,
    last_is_query: bool,
    has_alphanumeric: bool,
) -> QueryKey {
    if !has_alphanumeric {
        QueryKey::Unreadable
    } else if !any_query {
        QueryKey::Other
    } else if has_bracket || !last_is_query {
        QueryKey::Nested
    } else {
        QueryKey::Document
    }
}

/// Whether neighbouring pieces of one component spell `query`
/// between them. A piece is letters and digits in any alphabet,
/// with `-` and `_`, so `x-query` and `123query` stay one piece saying
/// something else while the marks around `qu ery` divide it in two.
/// Pieces with no letters go first, and each piece left carries at
/// least one, so the window that can spell a five-letter word never
/// holds more than five pieces and a long name stays linear.
fn component_pieces(component: &str) -> Vec<Vec<u8>> {
    component
        .split(|c: char| !((c.is_alphanumeric() && !unicode_spacing(c)) || matches!(c, '-' | '_')))
        .map(|piece| {
            piece
                .bytes()
                .filter(u8::is_ascii_alphanumeric)
                .map(|b| b.to_ascii_lowercase())
                .collect::<Vec<u8>>()
        })
        .filter(|piece| !piece.is_empty())
        .collect()
}

fn component_carries_query(component: &str) -> bool {
    let pieces = component_pieces(component);
    pieces.iter().enumerate().any(|(at, _)| {
        let mut word: Vec<u8> = Vec::new();
        pieces[at..].iter().take(5).any(|piece| {
            word.extend(piece);
            word == b"query"
        })
    })
}

fn query_key(key: &str) -> QueryKey {
    // A real key meets the same marks a segment does, whether the
    // caller pasted a non-breaking space into a field name or a
    // JSON escape carried one into an input key.
    let normalized = normalized_marks(key);
    let key = &*normalized;
    let components: Vec<&str> = key
        .split([
            '.', '[', ']', '/', '\\', '@', ':', ';', ',', '|', '&', '?', '#', '=',
        ])
        .collect();
    query_key_from(
        components.iter().any(|c| component_carries_query(c)),
        key.contains('['),
        components
            .iter()
            .rev()
            .find(|c| component_material(c))
            .is_some_and(|c| component_carries_query(c)),
        key.bytes().any(|b| b.is_ascii_alphanumeric()),
    )
}

/// Whether a name's last named component ends in `query`, spelled
/// across neighbouring pieces when it has to be (`qu ery`, `a.qu
/// ery`, `qu ery]`). Earlier pieces in that component don't matter,
/// but a piece behind the word does: `query x`, `query{a(b` and
/// `slow query a` all carry the word without ending in it.
fn name_ends_in_query(name: &str) -> bool {
    let last = name
        .split([
            '.', '[', ']', '/', '\\', '@', ':', ';', ',', '|', '&', '?', '#', '=',
        ])
        .rev()
        .find(|component| component_material(component))
        .unwrap_or("");
    let pieces = component_pieces(last);
    (1..=5.min(pieces.len())).any(|take| {
        pieces[pieces.len() - take..]
            .iter()
            .flatten()
            .copied()
            .collect::<Vec<u8>>()
            == b"query"
    })
}

/// The wide key of one endpoint segment, read a little more
/// carefully than a field name because the segment may be a
/// document or a sentence rather than a name at all.
///
/// A brace ends the name this reader charges for: in
/// `query=query{x@include(if:true)}` the colon's segment is
/// `query{x@include(if`, and reading past the brace called an
/// ordinary directive a nested query. Charging isn't vouching,
/// though, and [`superset_graphql_documents`] keeps the two apart,
/// because the same truncation would otherwise invent a document
/// out of any argument colon standing in a value that mentions one.
/// A valueless segment on an endpoint also has to end in the word
/// before it counts as a document, since `x=the query is slow`
/// doesn't end where a name would while `graphql;qu ery;` and
/// `graphql;x query` do. A nested spelling keeps its answer either
/// way, because brackets or another component behind the word
/// aren't prose a sentence happens to carry.
fn wide_query_key(wide: &str, valued: bool) -> QueryKey {
    let name = wide.split('{').next().unwrap_or("");
    let kind = match query_key(name) {
        // The caller answers for an unreadable assignment itself,
        // glued value included; an empty name here may be only a
        // brace opening the segment, as in `{x=mutation`.
        QueryKey::Unreadable => QueryKey::Other,
        kind => kind,
    };
    if valued || kind != QueryKey::Document {
        return kind;
    }
    if name_ends_in_query(name) {
        QueryKey::Document
    } else {
        QueryKey::Other
    }
}

/// Whether whitespace or a control separates two words here.
/// Unicode spacing has become a plain space by then, and the hard
/// separators can't stand in a wide segment at all, since the
/// segment ends at each of them, so these are the only bytes that
/// can divide its text into the words a body string holds.
fn soft_separator(b: u8) -> bool {
    b <= b' ' || b == 0x7f
}

/// The punctuation that separates one component of a name from the
/// next, in the spellings a wide segment can still hold. A colon, an
/// `=` and the hard separators end the segment, so they don't stand
/// here.
fn segment_component_separator(b: u8) -> bool {
    matches!(b, b'.' | b'[' | b']' | b'/' | b'\\' | b'@')
}

/// Whether the word a caller scattered whitespace through crosses
/// the boundary between `before` and `after`.
///
/// The pieces adjoining the boundary have to spell a stretch of
/// `query` between them, which is what `qu ery` and each boundary of
/// `q u e r y` do and what `query.py is` doesn't: the pieces there
/// are `py` and `is`. A stretch rather than the whole word matters,
/// since `r y` on its own says only `ry` and the reader walking
/// backwards doesn't know yet whether a `q u e` stands in front of
/// it. Crossing a boundary that turns out to spell nothing is
/// harmless, because the name it builds still isn't a query.
fn split_query_boundary(before: &str, after: &str) -> bool {
    // The word can't cross a component separator, so only the
    // fragment of each side beside the boundary can carry it.
    let last = before
        .rsplit(|c: char| c.is_ascii() && segment_component_separator(c as u8))
        .next()
        .unwrap_or("");
    let first = after
        .split(|c: char| c.is_ascii() && segment_component_separator(c as u8))
        .next()
        .unwrap_or("");
    let before = component_pieces(last);
    let after = component_pieces(first);
    if before.is_empty()
        || after.is_empty()
        || before.last().is_some_and(|piece| piece.len() > 5)
        || after.first().is_some_and(|piece| piece.len() > 5)
    {
        return false;
    }
    (1..=5.min(before.len())).any(|back| {
        (1..=5.min(after.len())).any(|forward| {
            let spelled: Vec<u8> = before[before.len() - back..]
                .iter()
                .chain(&after[..forward])
                .flatten()
                .copied()
                .collect();
            spelled.len() <= b"query".len()
                && b"query"
                    .windows(spelled.len())
                    .any(|stretch| stretch == spelled)
        })
    })
}

/// The name an assignment in a body string actually carries, out of
/// the wide segment behind it.
///
/// The segment runs from the last hard separator, and on an endpoint
/// that's the right reach, because the text really is a parameter
/// list. A body string isn't one. In `q=query.py is:issue` the only
/// assignment is `is:` and its segment is the whole search string in
/// front of it, so charging the segment called a filename a nested
/// query and pagination then refused the call at 75. Free text
/// before qualifiers is how search is normally written, and the
/// qualifier's own name never mattered: a version, a bracket tag, an
/// `@` mention or plain prose like `Fix the query. status: open`
/// wrote the same way, while a comma rescued some of them only
/// because it reset the segment. Punctuation was deciding rather
/// than meaning.
///
/// So the name here is the contiguous word ending at the assignment,
/// extended across whitespace only where that whitespace stands
/// inside a name rather than between words: inside the word itself
/// (`qu ery=`, `a qu ery.x=`, `nested[qu ery]=`, `q u e r y=`),
/// in front of the punctuation that joins one component to the next
/// (`query [x]=`, `query .x=`, `query /x=`), or behind an opening
/// bracket (`query[ x]=`). A dot or a slash hanging off the end of
/// the word before it doesn't extend anything, because
/// `Fix the query. status: open` and `docs/query/ is:issue` are a
/// sentence and a path rather than a name, and `query. x=1` and
/// `query/ x=1` read beside a benign query for the same reason. That
/// last pair is a real price of the distinction, stated rather than
/// hidden: a space after the joining punctuation disconnects the
/// name where a space in front of it doesn't, because only the
/// first spelling is also ordinary prose. An opening bracket joins
/// just as unconditionally in the other direction, so the malformed
/// `query[ is:issue` writes where `query[0] is:issue`,
/// `query[] is:issue` and `query[ key] is:issue` read; a bracket
/// that hasn't closed is still a bracketed name, and loosening it
/// would let `nested[ query:1` read beside it.
///
/// A word with no letters or digits in it isn't a word that can
/// disconnect a name, either. That's the piece the first version
/// missed beside the guard that discarded these assignments whole:
/// `query _=`, `query -=`, `query (=` and a space in front of the
/// closing bracket in `query[ x ]=` all end in punctuation, and
/// `query _ .x=` and `qu - ery=` carry it in the middle. Unreadable
/// words therefore stand transparent between the readable ones,
/// while the boundary itself still has to join on its own terms —
/// an opening bracket among them counts, a component separator
/// stops the word crossing, and `query.py - is:issue` and
/// `query . x=1` stay ordinary, since a dash or a dot with spacing
/// around it is prose a search really spells. A closing bracket
/// in the name carries its opening one beside it, however many
/// words stand between them, so `query[ a x]=1` and
/// `nested[ a query]=1` don't read where `query[ x]=1` writes; a
/// qualifier behind a closed tag has no closing bracket of its
/// own, so `query [perf] is:issue` stays ordinary.
///
/// The scan walks the segment's words once and then answers each
/// boundary it crosses once, so a segment of many words costs its
/// length rather than its square.
fn body_assignment_name(wide: &str) -> &str {
    let bytes = wide.as_bytes();
    let mut words: Vec<std::ops::Range<usize>> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if soft_separator(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && !soft_separator(bytes[at]) {
            at += 1;
        }
        words.push(start..at);
    }
    // The readable words, with the punctuation between them left
    // where it stands in the segment. An assignment whose segment
    // holds none at all keeps the segment, so the caller can answer
    // for a name nobody can read.
    let readable: Vec<std::ops::Range<usize>> = words
        .into_iter()
        .filter(|word| component_material(&wide[word.clone()]))
        .collect();
    let Some(mut first) = readable.len().checked_sub(1) else {
        return wide;
    };
    // Closing brackets in the name so far that no opening one in
    // it answers for, beside where the segment's first opening
    // bracket stands. Each word the walk joins answers for its own
    // brackets once, so the balance costs the joined length.
    let unmatched = |text: &str| {
        let (mut closes, mut opens) = (0usize, 0usize);
        for b in text.bytes() {
            match b {
                b'[' => opens += 1,
                b']' if opens > 0 => opens -= 1,
                b']' => closes += 1,
                _ => {}
            }
        }
        (closes, opens)
    };
    let mut closes = unmatched(&wide[readable[first].start..]).0;
    let first_open = wide.find('[');
    while first > 0 {
        let before = &wide[readable[first - 1].clone()];
        let after = &wide[readable[first].clone()];
        let middle = &wide[readable[first - 1].end..readable[first].start];
        let joins = (closes > 0 && first_open.is_some_and(|at| at < readable[first].start))
            || after
                .bytes()
                .next()
                .is_some_and(segment_component_separator)
            || before.ends_with('[')
            || middle.contains('[')
            || (!middle.bytes().any(segment_component_separator)
                && split_query_boundary(before, &wide[readable[first].start..]));
        if !joins {
            break;
        }
        let (chunk_closes, chunk_opens) =
            unmatched(&wide[readable[first - 1].start..readable[first].start]);
        closes = chunk_closes + closes.saturating_sub(chunk_opens);
        first -= 1;
    }
    // Unreadable marks in front of the first readable word belong
    // to the name when no readable word stands before them
    // (`[ query]=`), and the marks behind the word that didn't join
    // stay with it either way.
    let start = if first == 0 {
        0
    } else {
        readable[first - 1].end
    };
    &wide[start..]
}

/// What an assignment in a body string holds when the assignment
/// isn't itself a document: everything glued to it, up to the
/// whitespace that starts the next word.
///
/// Hard separators don't end it, since `slow query a=1,mutation` has
/// no word boundary in it and nobody here knows which separator a
/// front end would have stopped at. Whitespace does, because in a
/// search string it starts another term: `query is:issue mutation`
/// searches for three things, while `slow query a=mutation` puts
/// the word where the assignment's value belongs and keeps the
/// price the guide names for it. Spacing and controls in front of
/// the value don't make it empty, exactly as the cut value beside
/// this already says.
fn body_glued_value<'a>(
    parameters: &'a DecodedParameters,
    parameter: &EndpointParameter,
) -> &'a str {
    let bytes = parameters.text.as_bytes();
    let mut start = parameter.value.start;
    while start < bytes.len() && soft_separator(bytes[start]) {
        start += 1;
    }
    let mut end = start;
    while end < bytes.len() && !soft_separator(bytes[end]) {
        end += 1;
    }
    &parameters.text[start..end]
}

/// Whether a colon that made a body-string name nested answers
/// through its glued value alone, because the colon is doing one of
/// its ordinary jobs in the name's last word rather than assigning
/// to the nested name in front of it.
///
/// The name reader joins `query [12` and `query [perf` for the same
/// reason it joins `query [x]`: the word behind the space starts
/// with the punctuation that joins one component to the next. A
/// colon standing inside a bracket its own word opened hasn't
/// reached the end of a bracketed name, though; `[12:30]`,
/// `[fe80::1]`, `[C:\x]`, `[perf:slow]` and `[src/main.rs:12]` are
/// how a time, an address, a path and a tag are normally written,
/// and their closed neighbours before a colon (`query [x]:1`,
/// `query [12]:1`) keep writing. The word, and not the narrow key,
/// settles the bracket, since a slash or an `@` stops the narrow
/// key inside `[a/b:c]` where a dot doesn't.
///
/// Beside that, a digit narrow key that names no field, which is
/// [`colon_field`]'s answer for it, covers the unbracketed
/// spellings the name reader joined the same way, `query .12:30`
/// and `query /12:30` included. Digits have to stand there: an
/// empty name or punctuation alone behind a nested name
/// (`query[ x ] -:1`, `query[ x ] (:1`) isn't a colon's ordinary
/// job, whatever [`colon_field`] says about it. A closing bracket
/// in the word takes the digit answer back too, because
/// `query [12]:1` and `query[ 12]:1` name a nested digit component
/// however little the narrow key says. A word that itself carries
/// `query` never answers this way, so `[qu!ery:1]`,
/// `[src/query.py:12]` and a bracket glued to the word in front
/// (`query/[x:1]`) stay nested, and a spaced bracket whose colon
/// does name a field (`query[ is:issue`, `nested[ query:1`,
/// `query [qu ery:1]`) keeps the stated unconditional join. The
/// caller scans the glued value either way, so `[12:mutation]`,
/// `[perf: mutation]` and `.12:mutation` still write.
fn body_colon_answers_through_value(name: &str, narrow_key: &str) -> bool {
    let word = name
        .rsplit(|c: char| c.is_ascii() && soft_separator(c as u8))
        .next()
        .unwrap_or("");
    if matches!(query_key(word), QueryKey::Document | QueryKey::Nested) {
        return false;
    }
    let inside_bracket = word
        .rfind('[')
        .is_some_and(|open| word.rfind(']').is_none_or(|close| close < open));
    inside_bracket
        || (!colon_field(narrow_key)
            && narrow_key.bytes().any(|b| b.is_ascii_digit())
            && !word.contains(']'))
}

/// A field or input key through [`query_key`], with its percent
/// escapes off first the way the credential check reads a key, so
/// `%71uery` doesn't answer differently in a field and in the URL
/// gh moves that field into. Escapes nested past the decoding bound
/// are unreadable rather than clean.
fn body_query_key(key: &str) -> QueryKey {
    match crate::identity::percent_decoded(key) {
        Some(decoded) => query_key(&decoded),
        None => QueryKey::Unreadable,
    }
}

/// One key text read at many starting points at once, for the
/// standard reading's overlapping suffixes.
///
/// Every `?` or `#` in a segment starts another candidate piece,
/// and those pieces' keys are suffixes of one another, so judging
/// each key on its own costs the square of a segment spelling
/// `?a? a? a...` before a long tail. The components, the bracket
/// positions and the letter positions come from one pass instead,
/// beside what stands behind each component; a starting point then
/// only has to settle the one component it cuts into, which binary
/// searches over those positions answer, because a component
/// spells `query` only when exactly five letters stand in the piece
/// that's left of it.
struct SuffixKeys<'a> {
    text: &'a str,
    /// Component ranges, in order, separators left out.
    components: Vec<std::ops::Range<usize>>,
    /// For each component, whether a later one spells `query`.
    later_query: Vec<bool>,
    /// For each component, whether the last named component behind
    /// it spells `query`, when one stands there.
    later_last: Vec<Option<bool>>,
    brackets: Vec<usize>,
    /// Where the letters and digits stand, beside the bytes
    /// themselves in lower case.
    alphanumeric: Vec<usize>,
    letters: Vec<u8>,
    non_ascii: Vec<usize>,
}

impl<'a> SuffixKeys<'a> {
    fn new(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let mut components = Vec::new();
        let mut start = 0;
        for (at, b) in bytes.iter().enumerate() {
            // The same component punctuation `query_key` splits
            // on, so `qu/ery` doesn't write here while the field
            // beside it reads.
            if matches!(
                b,
                b'.' | b'['
                    | b']'
                    | b'/'
                    | b'\\'
                    | b'@'
                    | b':'
                    | b';'
                    | b','
                    | b'|'
                    | b'&'
                    | b'?'
                    | b'#'
                    | b'='
            ) {
                components.push(start..at);
                start = at + 1;
            }
        }
        components.push(start..bytes.len());
        let mut later_query = vec![false; components.len()];
        let mut later_last = vec![None; components.len()];
        let mut query = false;
        let mut last = None;
        for at in (0..components.len()).rev() {
            later_query[at] = query;
            later_last[at] = last;
            let component = &text[components[at].clone()];
            query |= component_is_query(component);
            if last.is_none() && component_material(component) {
                last = Some(component_is_query(component));
            }
        }
        let alphanumeric: Vec<usize> = bytes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.is_ascii_alphanumeric())
            .map(|(at, _)| at)
            .collect();
        Self {
            text,
            components,
            later_query,
            later_last,
            brackets: bytes
                .iter()
                .enumerate()
                .filter(|(_, b)| **b == b'[')
                .map(|(at, _)| at)
                .collect(),
            letters: alphanumeric
                .iter()
                .map(|at| bytes[*at].to_ascii_lowercase())
                .collect(),
            alphanumeric,
            non_ascii: bytes
                .iter()
                .enumerate()
                .filter(|(_, b)| **b >= 0x80)
                .map(|(at, _)| at)
                .collect(),
        }
    }

    /// The exact-component reading for the suffix beginning at
    /// `start`, which has
    /// to stand on a character boundary.
    fn at(&self, start: usize) -> QueryKey {
        let letters_from = |from: usize, to: usize| {
            let first = self.alphanumeric.partition_point(|at| *at < from);
            let last = self.alphanumeric.partition_point(|at| *at < to);
            first..last
        };
        let whole = letters_from(start, self.text.len());
        let at = self
            .components
            .partition_point(|component| component.end <= start);
        if at == self.components.len() {
            return query_key_from(false, false, false, !whole.is_empty());
        };
        // The component the starting point cuts into, which may
        // carry a leading separator when the start stands on one.
        // Its letters are what matters either way.
        let end = self.components[at].end;
        let piece = letters_from(start, end);
        let first_is_query = self.letters[piece.clone()] == *b"query";
        let first_material = !piece.is_empty()
            || self
                .non_ascii
                .get(self.non_ascii.partition_point(|p| *p < start))
                .is_some_and(|p| *p < end);
        let last = match self.later_last[at] {
            Some(last) => last,
            None => first_material && first_is_query,
        };
        query_key_from(
            first_is_query || self.later_query[at],
            self.brackets
                .get(self.brackets.partition_point(|p| *p < start))
                .is_some(),
            last,
            !whole.is_empty(),
        )
    }
}

/// What the GraphQL documents on one line add up to so far, without
/// keeping the documents themselves.
///
/// Keeping them was its own quadratic shape: every `query=` in an
/// endpoint contributed everything behind it, so sixty thousand
/// occurrences of `query=a&` — a legal argument, if not a sensible one
/// — stored the suffix behind every occurrence, and the mutation
/// scan then read each copy. The readers below hand this a document
/// only when it's one they haven't already covered, since a tail
/// contains every tail behind it and the assignment character
/// before a later one is never a word character, so a mutation
/// word in a later copy stands in the earliest copy too.
#[derive(Default)]
struct GraphqlDocs {
    found: bool,
    mutation: bool,
}

impl GraphqlDocs {
    /// One document, or `None` when there's nothing in it to vouch
    /// for a read.
    fn add(&mut self, document: &str) -> Option<()> {
        if document.trim().is_empty() {
            return None;
        }
        self.found = true;
        self.mutation |= contains_word(document, "mutation");
        Some(())
    }

    /// A document whose text a tail I've already added covers, so
    /// only its emptiness is news.
    fn add_covered(&mut self, document: &str) -> Option<()> {
        if document.trim().is_empty() {
            return None;
        }
        self.found = true;
        Some(())
    }
}

/// The standard reading of one endpoint's query and fragment, which
/// is the reading a document needs and the superset above can't
/// give it, folded straight into `docs`.
///
/// The raw text splits before anything decodes: the part behind
/// each `?` or `#` cuts on `&` alone, and each key and value then
/// decodes on its own. Commas are insignificant in GraphQL and a
/// `%26`, `%3F`, `%23`, `%3B` or `%2C` inside a string was never a
/// separator, so decoding first and splitting after truncated
/// `query=query+Q{x},mutation+M{y}` at the comma and dropped the
/// mutation as a key with no `=`. A `;` isn't a standard separator
/// either, and splitting on one would cut a document whose string
/// holds a semicolon in the same way. A fragment counts beside the
/// query, although gh presumably doesn't send one, because nobody
/// here has confirmed that, and the part behind a `?` runs to the
/// end rather than stopping at a `#`, so a document a front end
/// might read whole isn't truncated here either.
///
/// Reading behind every `?` and `#` doesn't have to cost a copy of
/// the suffix behind each one, though, and the first version paid
/// exactly that. An `&` segment is the unit now. Its candidate
/// starts are the segment itself, when a mark stood in an earlier
/// segment, and the place behind each mark inside it; an escape
/// can't cross a mark, an `=` or an `&`, since none of them is a hex
/// digit, so the segment decodes in the disjoint pieces those
/// points cut it into and every key and value becomes a range into
/// that one decoded text. Starts that share their first `=` share a
/// value too, and their keys are suffixes of one another, which
/// [`SuffixKeys`] judges together. Only the earliest document in a
/// segment gets a mutation scan, for the reason [`GraphqlDocs`]
/// gives, while every occurrence still answers for being nested,
/// unreadable or empty. A value nobody needs doesn't decode at all
/// beyond the segment's own pieces, and escapes nested past the
/// bound answer `None` here as they do in the superset.
fn standard_graphql_documents(endpoint: &str, docs: &mut GraphqlDocs) -> Option<()> {
    let bytes = endpoint.as_bytes();
    let mut marked = false;
    let mut segment_start = 0;
    // Each `&` segment, with a sentinel behind the last one.
    for segment_end in bytes
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'&')
        .map(|(at, _)| at)
        .chain(std::iter::once(bytes.len()))
    {
        let marks: Vec<usize> = bytes[segment_start..segment_end]
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(b, b'?' | b'#'))
            .map(|(at, _)| segment_start + at)
            .collect();
        let mut starts: Vec<usize> = Vec::new();
        if marked {
            starts.push(segment_start);
        }
        starts.extend(marks.iter().map(|at| at + 1));
        marked |= !marks.is_empty();
        starts.retain(|start| *start < segment_end);
        starts.dedup();
        if starts.is_empty() {
            segment_start = segment_end + 1;
            continue;
        }
        let equals: Vec<usize> = bytes[segment_start..segment_end]
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'=')
            .map(|(at, _)| segment_start + at)
            .collect();
        // The points an escape can't cross, in order: the starts,
        // and both sides of every `=` a start may answer to.
        let mut points: Vec<usize> = starts.clone();
        for eq in &equals {
            points.push(*eq);
            points.push(eq + 1);
        }
        points.push(segment_end);
        points.sort_unstable();
        points.dedup();
        points.retain(|at| *at >= starts[0] && *at <= segment_end);
        // The segment from its first start, decoded piece by piece,
        // beside where each point lands in the decoded text.
        let mut decoded = String::new();
        let mut landed: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        for pair in points.windows(2) {
            landed.insert(pair[0], decoded.len());
            let piece = &endpoint[pair[0]..pair[1]];
            decoded.push_str(&normalized_marks(&crate::identity::percent_decoded(
                &piece.replace('+', " "),
            )?));
        }
        landed.insert(segment_end, decoded.len());
        let at = |point: usize| landed[&point];
        let mut covered = false;
        let mut group = 0;
        while group < starts.len() {
            let eq = equals
                .get(equals.partition_point(|eq| *eq < starts[group]))
                .copied();
            let mut next = group + 1;
            while next < starts.len()
                && equals
                    .get(equals.partition_point(|e| *e < starts[next]))
                    .copied()
                    == eq
            {
                next += 1;
            }
            let key_end = eq.unwrap_or(segment_end);
            let keys = SuffixKeys::new(&decoded[at(starts[group])..at(key_end)]);
            let mut document = false;
            for start in &starts[group..next] {
                match keys.at(at(*start) - at(starts[group])) {
                    QueryKey::Document => document = true,
                    QueryKey::Nested | QueryKey::Unreadable => return None,
                    QueryKey::Other => {}
                }
            }
            if document {
                let value = match eq {
                    Some(eq) => &decoded[at(eq + 1)..],
                    None => "",
                };
                if covered {
                    docs.add_covered(value)?;
                } else {
                    docs.add(value)?;
                    covered = true;
                }
            }
            group = next;
        }
        segment_start = segment_end + 1;
    }
    Some(())
}

/// Where a superset reading came from, because a parameter list a
/// front end may parse and a string the request merely carries
/// don't owe the same answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SupersetRoute {
    /// The endpoint as spelled.
    Endpoint,
    /// A field value, a typed file's text, or a JSON string at any
    /// depth, read through [`nested_graphql_documents`].
    BodyString,
}

/// Every document one decoded superset reading may carry, or `None`
/// when one of them can't be inspected.
///
/// A document's cut value is what makes an empty `graphql;query=&x=1`
/// uninspectable, and the tail behind the earliest document is what
/// keeps a mutation behind an insignificant comma in the document,
/// since nobody here knows which separator a front end would have
/// stopped at. That tail charges for its reach, because the word
/// `mutation` in the variables or the operation name behind a benign
/// URL query prices the call as a write; a query in a field doesn't
/// carry that price, and it's the spelling gh documents. The word
/// in the variables *before* the query doesn't pay it either, unless
/// it stands under a query-shaped name of its own, so the price
/// depends on the order the caller spelled — an odd line to have to
/// state, and still the safe side of not knowing where a front end
/// stops reading a document.
///
/// Two distinctions keep that reach off ordinary data. The first is
/// the route: a valueless name inside a body string isn't an empty
/// document, because the string isn't a parameter list anyone
/// parses, so `q=repo:o/r slow query`, `fix query, then ship` and a
/// variables array holding `slow query` carry no parameter at all,
/// while `graphql?query=query{a,query,b}` keeps its endpoint answer.
/// Only assignments speak for a body string, which leaves
/// `x=query=mutation{y}` writing, and an assignment there doesn't
/// inherit the sentence in front of it as its name either.
/// [`body_assignment_name`] reads the contiguous name the assignment
/// actually carries, so a filename, a version or a bracket tag in
/// front of an unrelated qualifier isn't a nested query, while an
/// assignment whose own name is query-shaped keeps its whole tail.
/// Where the word stands only in the words before an unrelated
/// assignment, what answers is [`body_glued_value`]: `slow query
/// a=mutation` writes because the word is the assignment's value,
/// and `query is:issue mutation` reads because there it's another
/// search term, with `query is:issue,mutation` writing again for
/// want of a word boundary. An assignment there with nothing
/// before its first separator (`title=My query:`, `x=query=;y`)
/// doesn't vouch and doesn't sink a benign query beside it, since
/// no real key stands empty; its whole tail still answers for a
/// mutation, because that word may start behind the separator a
/// front end wouldn't stop at. An empty or unreadable real key — a
/// field, a key at the top of an input, or a name on the endpoint —
/// stays uninspectable, while one inside the variables stays data,
/// since a request's own keys are the ones whose meaning the
/// wrapper has to know.
///
/// The narrow key doesn't get to discard that segment on its own,
/// which is the part the filename round missed. A space in front of
/// a closing bracket leaves the narrow key as `]` alone, so
/// `query[ x ]=mutation{y}` never reached the name reader at all
/// while `query[ x]=mutation{y}` wrote, and `query _=`, `query (=`
/// and their colon spellings read beside it on every body route. A
/// narrow key that says `query]` was discarding just as much in the
/// other direction, since `nested[ query]=1` counted as a document
/// for want of the bracket in front of the space. The segment's own
/// name therefore answers wherever the narrow key isn't already
/// nested: a nested name wins over a document one, and an unreadable
/// narrow key takes the name it actually carries. Where the
/// segment holds no ASCII letters or digits at all —
/// `!!!=mutation{y}`, a bare `=mutation{y}` or `:mutation{y}`,
/// `..:mutation{y}` — the glued value answers for the mutation,
/// because an assignment nobody can name might be the document. A
/// readable word in the segment is a name, so `slow
/// ..=mutation{y}`, `a=1 !!!=mutation{y}` and `count -=mutation`
/// read. One whose value says nothing of the kind stays data in a body string (`!!!=1`, `=1`,
/// `_=1`, a divider of `=` signs, `count -= 1`), which is the price
/// of not charging ordinary code and prose for a key only a
/// parameter list could really carry.
///
/// The second is that charging for a wide name isn't vouching for
/// one. [`wide_query_key`] ends a name at its first brace so an
/// ordinary directive isn't nested, and that truncation used to let
/// any argument colon in a value mentioning a document supply the
/// request's query: `graphql;z=query{a(b:1)}` and a lone
/// `-f 'x=query{mutation a(b:1)}'` read, because the tail the reader
/// scanned started behind the colon. A wide name now vouches for a
/// read only when the name the route reads ends in the word, as
/// `qu ery=` and `a.qu ery=` do — the whole segment on an endpoint,
/// the assignment's own name in a body string. One that doesn't — a
/// brace, an argument, or plain extra pieces behind the word, in an
/// endpoint's `z=query x=1` as much as in `z=query{a(b:1)}` — still
/// contributes its tail, and on an
/// endpoint still fails closed with nothing before its first
/// separator, so `query{x}=mutation{y}` writes
/// and a mutation behind the colon isn't lost; it just can't be the
/// query a request was missing. That prices a benign exotic name as
/// a write, since `graphql;query{x}=query{y}` and
/// `graphql;query x=query{y}` don't vouch where their field
/// spellings, whose names are real keys rather than segments, do.
fn superset_graphql_documents(
    parameters: &DecodedParameters,
    route: SupersetRoute,
    docs: &mut GraphqlDocs,
) -> Option<()> {
    let mut tail: Option<&str> = None;
    // The wide key answers only for the last parameter of each hard
    // segment. A query in an earlier prefix still stands in that
    // segment's longest name, and the valued parameter is always
    // its segment's last, so nothing is lost; judging every
    // valueless name's growing prefix instead would cost the square
    // of a segment spelling `a ` thirty thousand times.
    let mut last_in_segment: std::collections::HashMap<usize, usize> =
        std::collections::HashMap::new();
    for (at, parameter) in parameters.parameters.iter().enumerate() {
        let seen = last_in_segment
            .entry(parameter.wide_key.start)
            .or_insert(at);
        if parameter.key.end >= parameters.parameters[*seen].key.end {
            *seen = at;
        }
    }
    let last: std::collections::HashSet<usize> = last_in_segment.into_values().collect();
    for (at, parameter) in parameters.parameters.iter().enumerate() {
        if route == SupersetRoute::BodyString && parameter.rest.is_none() {
            // A name with no assignment behind it is a word in the
            // string, whatever shape it has. Skipping the nested
            // shapes beside the document one matters here, since a
            // variable mentioning `query.x` or `nested[query]` is
            // the same prose as one ending in `query`.
            continue;
        }
        let narrow = query_key(parameters.key(parameter));
        // A nested narrow key has already settled it, and an
        // unreadable one on the endpoint fails closed below. Every
        // other last parameter of a segment asks the segment, since
        // the narrow key stops at the first space and what stands in
        // front of that space is exactly what it can't see.
        let consult = last.contains(&at)
            && (matches!(narrow, QueryKey::Other | QueryKey::Document)
                || (route == SupersetRoute::BodyString && narrow == QueryKey::Unreadable));
        let (kind, vouches) = if consult {
            let wide = &parameters.text[parameter.wide_key.clone()];
            let valued = parameter.rest.is_some();
            // On an endpoint the segment is the name, because the
            // text is a parameter list. In a body string the
            // assignment carries only its contiguous name, and a
            // word standing in the words before it answers through
            // the value glued to the assignment rather than through
            // a tail that would swallow the next search term.
            let name = match route {
                SupersetRoute::Endpoint => wide,
                SupersetRoute::BodyString => body_assignment_name(wide),
            };
            let kind = wide_query_key(name, valued);
            if narrow == QueryKey::Document {
                // The narrow key really is the word, so it vouches
                // the way `z={query:1}` does unless the name in front
                // of its space makes it the nested form.
                if kind == QueryKey::Nested {
                    (QueryKey::Nested, true)
                } else {
                    (QueryKey::Document, true)
                }
            } else if kind == QueryKey::Nested
                && route == SupersetRoute::BodyString
                && parameter
                    .rest
                    .as_ref()
                    .is_some_and(|rest| parameters.text.as_bytes()[rest.start - 1] == b':')
                && body_colon_answers_through_value(name, parameters.key(parameter))
            {
                // A bracketed time or address isn't a nested query,
                // and neither is a digit colon the name reader joined
                // to the word in front. The colon keeps its
                // assignment, since `:mutation{y}` needs one to
                // exist; only its glued value can charge for it, the
                // way an unreadable assignment already answers.
                // Endpoints, real keys and `=` don't come here.
                docs.mutation |= contains_word(body_glued_value(parameters, parameter), "mutation");
                (QueryKey::Other, false)
            } else {
                if kind == QueryKey::Other
                    && route == SupersetRoute::BodyString
                    && (wide_query_key(wide, valued) != QueryKey::Other
                        || (narrow == QueryKey::Unreadable
                            && !name.bytes().any(|b| b.is_ascii_alphanumeric())))
                {
                    // The word in the words before an unrelated
                    // assignment, or a segment with no ASCII letters
                    // or digits in it: either way the glued value is what can answer. Each
                    // one ends at the whitespace the next such
                    // assignment needs in front of it, so scanning
                    // them one by one stays linear where keeping a
                    // tail behind each occurrence wouldn't.
                    docs.mutation |=
                        contains_word(body_glued_value(parameters, parameter), "mutation");
                }
                // Only a document can vouch, so a long ordinary
                // segment doesn't pay for its pieces twice.
                (kind, kind == QueryKey::Document && name_ends_in_query(name))
            }
        } else {
            (narrow, true)
        };
        match kind {
            QueryKey::Document => {
                // An endpoint query with nothing before its first
                // separator leaves nothing to inspect, valueless or
                // not. The same shape in a body string is only a
                // tail to scan, as the comment above explains.
                if parameter.value.is_empty() && route == SupersetRoute::Endpoint {
                    return None;
                }
                docs.found |= vouches && !parameter.value.is_empty();
                if let Some(rest) = &parameter.rest {
                    let rest = &parameters.text[rest.clone()];
                    if tail.is_none_or(|seen| rest.len() > seen.len()) {
                        tail = Some(rest);
                    }
                }
            }
            QueryKey::Nested => return None,
            // An unreadable name on the endpoint itself might be
            // the document. One in a body string has already answered
            // through the name its segment carries, or through its
            // glued value where no such name stands.
            QueryKey::Unreadable if route == SupersetRoute::Endpoint => return None,
            QueryKey::Unreadable | QueryKey::Other => {}
        }
    }
    if let Some(tail) = tail {
        docs.mutation |= contains_word(tail, "mutation");
    }
    Some(())
}

/// The documents one body value may carry under a name that isn't
/// itself a document: a JSON value read at any depth, and a
/// query-shaped assignment standing in a string or a plain value.
///
/// `variables={"query":"mutation{y}"}` and `x=query=mutation{y}` are
/// the same request spelled one level in, and the endpoint beside
/// them always charged for both, so a field that didn't would be
/// the reader disagreeing with itself again. A string that merely
/// says the word `mutation` isn't one of those, though: ordinary
/// variables keep reading, which is why this looks for a
/// query-shaped assignment rather than for a word wherever it
/// stands. That last word is the route distinction
/// [`superset_graphql_documents`] spells out, and it's what keeps
/// a documented search variable reading in either word order.
fn nested_graphql_documents(text: &str, docs: &mut GraphqlDocs) -> Option<()> {
    if let Some(value) = crate::identity::Json::parse(text.trim().as_bytes()) {
        if matches!(
            value,
            crate::identity::Json::Object(_) | crate::identity::Json::Array(_)
        ) {
            return json_graphql_documents(&value, false, docs).map(|_| ());
        }
    }
    let parameters = decoded_endpoint_parameters(text)?;
    superset_graphql_documents(&parameters, SupersetRoute::BodyString, docs)
}

/// Every query-shaped key in a JSON value, at any depth, beside
/// whether a document stood at the top of it when `top` asks.
///
/// Any query-shaped key anywhere contributes a document, and that's
/// a deliberate price rather than an accident of the walk. A
/// `variables` object holding `{"query":"mutation{y}"}` prices a
/// write, one holding `{"query":123}` or an empty string prices an
/// uninspectable write, and a `query[x]` key however deep it stands
/// does the same, although nobody here has confirmed that GitHub
/// reads a document out of the variables. The endpoint already
/// charged for the mutation word in the variables behind a URL
/// query, so the alternative was an input that read where the URL
/// spelling of the same request wrote. What doesn't pay is
/// ordinary data: `{"variables":{"name":"x","s":"mutation"}}` reads,
/// an escaped spelling of that word reads exactly as the plain one
/// does, and an unreadable name below the top (`{"é":1}` in the
/// variables) stays data, because a request's own keys are the ones
/// whose meaning the wrapper has to know.
///
/// A string under another name answers through
/// [`nested_graphql_documents`], so stringified JSON and a
/// query-shaped assignment in a variable count the way they count
/// in a field. The document strings themselves aren't read that
/// way, since a selection set is full of names and colons that
/// aren't parameters.
fn json_graphql_documents(
    value: &crate::identity::Json,
    top: bool,
    docs: &mut GraphqlDocs,
) -> Option<bool> {
    use crate::identity::Json;
    let mut found_top = false;
    match value {
        Json::Object(pairs) => {
            for (key, held) in pairs {
                match body_query_key(key) {
                    QueryKey::Document => {
                        let Json::String(document) = held else {
                            return None;
                        };
                        docs.add(document)?;
                        found_top |= top;
                    }
                    QueryKey::Nested => return None,
                    QueryKey::Unreadable if top => return None,
                    QueryKey::Unreadable | QueryKey::Other => {
                        json_graphql_documents(held, false, docs)?;
                    }
                }
            }
        }
        Json::Array(items) => {
            for item in items {
                json_graphql_documents(item, false, docs)?;
            }
        }
        Json::String(text) => nested_graphql_documents(text, docs)?,
        _ => {}
    }
    Some(found_top)
}

/// Every GraphQL document a `gh api graphql` call may send, or
/// `None` when any part of the request body cannot be inspected
/// without consuming stdin.
///
/// With `--input`, gh sends that file as the request body and moves
/// the fields into the URL; without it, the fields form the body.
/// Rather than model which one GitHub reads, every candidate is
/// collected and the call is READ only when none of them is a
/// mutation. Every name goes through the one [`query_key`] reader,
/// so a field, an input key and an endpoint parameter can't
/// disagree about whether `Query=`, `'query '=`, `a.query=`,
/// `--query=` or `nested[query]=` is a document:
///
/// - every `-f/-F` document field (a typed `@file` is read; `@-` is
///   uninspectable, under any name, since nobody can say what stdin
///   holds), and a nested, empty or unreadable field name is
///   uninspectable however benign the query beside it is. A field
///   under another name still answers for a document standing in
///   its value, as [`nested_graphql_documents`] explains;
/// - every document an endpoint carries, in the standard and the
///   decoded superset reading alike, which is a candidate like a
///   field is;
/// - every `--input FILE`, which must be a JSON object with a
///   document at the top of it, while a query-shaped key at any
///   depth contributes too. The parser once kept only the last
///   file, so a query standing after a mutation or after stdin
///   priced the whole call. The raw text isn't a document of its
///   own any more: the duplicate-aware parser decodes every key and
///   string, so reading the bytes beside it only charged for the
///   word `mutation` in ordinary variables when it was spelled
///   plainly and missed it when it was escaped, which is the
///   disagreement this reader exists to end;
/// - `--input -` is uninspectable, and so is an empty or blank query
///   wherever it stands, since there's nothing in it to vouch for a
///   read.
fn graphql_documents(a: &ApiArgs, endpoints: &[EndpointScan<'_>]) -> Option<GraphqlDocs> {
    let mut docs = GraphqlDocs::default();
    for (pair, typed) in a
        .raw_fields
        .iter()
        .map(|pair| (pair, false))
        .chain(a.typed_fields.iter().map(|pair| (pair, true)))
    {
        let (key, value) = pair.split_once('=').unwrap_or((pair.as_str(), ""));
        let kind = body_query_key(key);
        if matches!(kind, QueryKey::Nested | QueryKey::Unreadable) {
            return None;
        }
        // A typed `@file` is read and `@-` is uninspectable, under
        // any name. An unreadable file under another name is the
        // same doubt: the classifier can't say the line carries no
        // document in it, and gh would fail on the file anyway.
        let owned;
        let text = if typed {
            match value.strip_prefix('@') {
                Some("-") => return None,
                Some(path) => {
                    owned = read_small(path)?;
                    &owned
                }
                None => value,
            }
        } else {
            value
        };
        match kind {
            QueryKey::Document => docs.add(text)?,
            _ => nested_graphql_documents(text, &mut docs)?,
        }
    }
    // The endpoint's own query is a document candidate like a field
    // is. Collecting documents from fields and inputs alone priced
    // `api -X GET 'graphql?query=mutation{x}' -f 'query=query{x}'`
    // as a read, because the benign field was the only document
    // anyone read; whether GitHub honours the URL copy beside a
    // field is inference, and the rule here is not to lean on the
    // front end rejecting it.
    //
    // The documents pool across every endpoint on the line, on
    // purpose, and that isn't the admin fields' rule. Fields answer
    // per endpoint because the readings are alternatives and one
    // endpoint's parameters shouldn't sink another's entry, while a
    // body belongs to the whole line: the fields and the inputs
    // below can't be assigned to one reading at all, so a mutation
    // spelled on an ordinary endpoint beside a GraphQL one prices
    // the call as a write rather than being read as a document this
    // call couldn't have sent. A test relies on that reading.
    for scan in endpoints {
        standard_graphql_documents(scan.endpoint, &mut docs)?;
        superset_graphql_documents(
            scan.parameters.as_ref()?,
            SupersetRoute::Endpoint,
            &mut docs,
        )?;
    }
    for input in a.all_inputs() {
        if input == "-" {
            return None;
        }
        let text = read_small(input)?;
        let value @ crate::identity::Json::Object(_) =
            crate::identity::Json::parse(text.as_bytes())?
        else {
            return None;
        };
        if !json_graphql_documents(&value, true, &mut docs)? {
            return None;
        }
    }
    Some(docs)
}

/// One endpoint read once, for every judgment the line asks of it.
///
/// Pricing, the override check and the admin fields used to run the
/// superset scan and the canonical segments again for each question
/// — the admin fields for every endpoint on the line, before anyone
/// had asked whether it was an admin one — so a long endpoint paid
/// for its length many times over even once each scan was linear.
/// The segments and the parameters stand here together, the body
/// fields are read once for the whole line, and an endpoint nobody
/// needs the fields of never has them extracted.
struct EndpointScan<'a> {
    endpoint: &'a String,
    /// The shown form, scrubbed once. The filter that decides
    /// whether a positional names an endpoint at all used to scrub
    /// it, and the winning reading then scrubbed the same long path
    /// again; the scrubber is the expensive constant in a long
    /// matrix endpoint, so its answer stands here.
    shown: String,
    segments: Vec<String>,
    parameters: Option<DecodedParameters>,
}

impl<'a> EndpointScan<'a> {
    fn new(endpoint: &'a String) -> Self {
        Self {
            endpoint,
            shown: normalize_endpoint(endpoint),
            segments: canonical_endpoint_segments(endpoint),
            parameters: decoded_endpoint_parameters(endpoint),
        }
    }
}

/// True when an endpoint is a GraphQL endpoint, read from
/// [`canonical_endpoint_segments`] so `graphql`, Enterprise's
/// `api/graphql`, a full `https://tenant.ghe.com/api/graphql` URL,
/// `api/v3/graphql`, `GRAPHQL` and `graphq%6c.json` all answer alike.
///
/// A last segment that spells `graphql` also counts, which is the
/// reading this always took of the exact spelling, now carried
/// through the same core rule rather than left as a string suffix
/// somebody could spell around. Nobody here has enumerated the
/// prefixes a front end may put in front of GraphQL, and a `-X GET`
/// mutation read as a read is the expensive mistake. The cheap one is
/// a label or a branch really called `graphql`, which charges a write
/// for want of a query to inspect instead of running unjudged.
fn is_graphql(segments: &[String]) -> bool {
    segments.first().is_some_and(|s| s == "graphql")
        || segments
            .last()
            .is_some_and(|s| structural_core(s) == "graphql")
}

/// True when `endpoint` is on the search API, in any spelling and
/// behind any Enterprise prefix. A bare `search` counts too: nobody
/// here has enumerated what the front end answers there, and the
/// bucket GitHub limits hardest is the safe side of that doubt.
fn is_search(segments: &[String]) -> bool {
    segments.first().is_some_and(|s| s == "search")
}

/// True when `endpoint` is exactly the rate limit, in any spelling and
/// behind any Enterprise prefix.
fn is_rate_limit(segments: &[String]) -> bool {
    segments == ["rate_limit"]
}

/// What the GraphQL documents on one line add up to, every field and file counted.
enum GraphqlBody {
    /// At least one document, and none of them is a mutation.
    Query,
    /// A document contains a mutation.
    Mutation,
    /// No query stands on the line at all.
    NoQuery,
    /// Stdin, an unreadable file, a nested key or an empty query.
    Uninspectable,
}

fn graphql_body(a: &ApiArgs, endpoints: &[EndpointScan<'_>]) -> GraphqlBody {
    match graphql_documents(a, endpoints) {
        Some(docs) if !docs.found => GraphqlBody::NoQuery,
        Some(docs) if !docs.mutation => GraphqlBody::Query,
        Some(_) => GraphqlBody::Mutation,
        None => GraphqlBody::Uninspectable,
    }
}

/// One reading of a `gh api` line: a method on an endpoint, priced on its own.
struct ApiReading<'a> {
    method: &'a str,
    /// The endpoint's scan, or `None` when the line names none.
    endpoint: Option<&'a EndpointScan<'a>>,
    class: Class,
    cost: u32,
    reason: String,
}

/// How tightly a bucket is limited, for comparing api readings.
///
/// WRITE outranks SEARCH, which outranks READ, because that's the order GitHub's own
/// limits and the default budgets both take: content-generating requests are capped
/// hardest, search has a separate and tighter limit than the core API, and an ordinary
/// read draws on the widest one. An api reading produces only those three, since a local
/// call and a git credential never come through here. Ranking the bucket rather than
/// asking which endpoint looks benign is what stops a query, a free rate limit or an
/// ordinary read from downgrading the write or the search standing beside it.
fn api_bucket_rank(class: Class) -> u8 {
    match class {
        Class::Local => 0,
        Class::Read => 1,
        Class::Search => 2,
        Class::Write | Class::GitCredential => 3,
    }
}

/// Price one method on one endpoint, with pagination already inside the cost.
///
/// An endpoint nobody named prices by its method, as it always has, and an unknown
/// method, a missing endpoint, a mutation and an uninspectable body are all WRITE. Only
/// GET and POST can read GraphQL, because those are the methods it's served over: a
/// `DELETE` or a `TRACE` carrying a query used to read as a query, which leaned on the
/// front end rejecting a method nobody here has sent it. The free rate limit is free
/// only when it's the whole line, so `sole` says whether this reading is the only one.
fn price_api_reading<'a>(
    method: &'a str,
    explicit: bool,
    scan: Option<&'a EndpointScan<'a>>,
    body: &GraphqlBody,
    sole: bool,
    paginate: bool,
    cfg: &Config,
) -> ApiReading<'a> {
    let cost = if paginate {
        cfg.paginate_cost.max(1)
    } else {
        1
    };
    let reading = |class, reason: String| ApiReading {
        method,
        endpoint: scan,
        class,
        cost,
        reason,
    };
    let Some(scan) = scan else {
        return reading(
            Class::Write,
            "gh api with no endpoint to inspect; classified WRITE (fail safe)".into(),
        );
    };
    if method == "<method>" {
        // A GraphQL query without a mutation would otherwise read as a READ beside a
        // method nobody recognises.
        return reading(
            Class::Write,
            "explicit <method> request, which isn't a method gh-paced knows".into(),
        );
    }
    if is_graphql(&scan.segments) {
        // Inspected for every method: `-X GET graphql -f query=mutation{...}` is still
        // a mutation as far as this wrapper is concerned.
        if !matches!(method, "GET" | "POST") {
            return reading(
                Class::Write,
                format!(
                    "explicit {method} request on the GraphQL API, which is served over \
                     GET and POST; classified WRITE (fail safe)"
                ),
            );
        }
        return match body {
            GraphqlBody::Query => reading(Class::Read, "GraphQL query without a mutation".into()),
            GraphqlBody::Mutation => reading(Class::Write, "GraphQL mutation".into()),
            GraphqlBody::NoQuery => reading(
                Class::Write,
                "GraphQL request with no query to inspect; classified WRITE (fail safe)".into(),
            ),
            GraphqlBody::Uninspectable => reading(
                Class::Write,
                "GraphQL request whose body cannot be inspected; classified WRITE (fail safe)"
                    .into(),
            ),
        };
    }
    if matches!(method, "GET" | "HEAD" | "OPTIONS") {
        if is_search(&scan.segments) {
            reading(Class::Search, format!("{method} on the search API"))
        } else if sole && method == "GET" && is_rate_limit(&scan.segments) {
            reading(
                Class::Read,
                "GET /rate_limit (free on the primary limit, counted by secondary limits)".into(),
            )
        } else {
            reading(Class::Read, format!("{method} request"))
        }
    } else if explicit {
        reading(Class::Write, format!("explicit {method} request"))
    } else {
        reading(
            Class::Write,
            "fields or --input without -X GET make gh send a POST".into(),
        )
    }
}

fn classify_api(rest: &[String], cfg: &Config) -> Classification {
    let a = parse_api(rest);
    let paginate = a.paginate || a.slurp;
    if let Some(flag) = &a.unknown {
        // The unknown flag may take a value, so the method and the endpoint gh-paced read may be
        // that value (`api --token SECRET repos/o/r` reads `SECRET` as the endpoint). Neither is
        // kept: the command recorded in the audit log and the state file is `api <unparsed>`.
        let mut c = paced(
            Class::Write,
            1,
            "api",
            None,
            "api <unparsed>".into(),
            &format!(
                "unrecognised gh api flag {}; classified WRITE (fail safe)",
                flag_name(flag)
            ),
        );
        c.api = Some(ApiCall {
            method: "<unparsed>".into(),
            endpoint: "<unparsed>".into(),
            paginate,
            include: a.include,
        });
        charge_pagination(&mut c, paginate, cfg);
        return c;
    }
    // Every positional is an endpoint here, not just the first, and every method the
    // line names is a method. Gh takes one of each and presumably rejects a second
    // endpoint, but nobody here has confirmed that against a real gh, and reading only
    // the first let `api "" <tenant URL>` and an admin endpoint in second place run
    // unjudged. An empty or root-only word names no endpoint, so it adds no reading
    // beside a real one, while a line naming none at all is one opaque reading.
    //
    // The class then has to answer for all of them, which the first version of this
    // didn't: it asked whether any endpoint was GraphQL before it looked at the method
    // or the search API, so a benign query beside a DELETE repriced the call as a READ
    // in either order, a search beside a query lost its bucket, and a paginated DELETE
    // fit the default read burst. So each method is priced on each endpoint on its own,
    // through the canonical segments and with pagination inside the cost, and no
    // endpoint gets to vouch for its neighbour.
    //
    // The readings are alternatives for the one call gh will make, not requests known to
    // all run, so the price combines them by taking the tightest bucket and the largest
    // cost rather than by adding them up. Taking both maxima matters even though
    // pagination makes today's costs equal: choosing one reading whole would let a
    // write costing one token hide a search costing ten, and the single bucket a call
    // gets has to cover the strictest bucket and the most requests any reading could
    // make. Summing would price a line gh answers with one request as several, which
    // isn't the bargain the rest of the classifier takes with a repeated `--limit` or an
    // extra positional on `pr view`. The shown call is the reading that won the bucket,
    // the first of them when several tie, and the admin check below still answers for
    // every reading rather than for that one.
    //
    // No other command needs this, because the command tree settles one command before
    // its arguments begin: an extra positional on `pr view` names another pull request,
    // not another kind of request, and the flags that can raise a read's price already
    // take their most conservative occurrence.
    //
    // The judgments read the positionals as spelled rather than the shown form, because
    // the credential scrubber that makes an endpoint showable can delete a segment
    // holding an `@`, and a display rule mustn't decide whether a call needs admin rights.
    let endpoints: Vec<EndpointScan<'_>> = a
        .positionals
        .iter()
        .map(EndpointScan::new)
        .filter(|scan| !scan.shown.is_empty())
        .collect();
    let explicit = !a.all_methods().is_empty();
    let mut methods: Vec<String> = Vec::new();
    for method in a.all_methods() {
        if !methods.contains(method) {
            methods.push(method.clone());
        }
    }
    if methods.is_empty() {
        let has_body =
            !a.raw_fields.is_empty() || !a.typed_fields.is_empty() || !a.all_inputs().is_empty();
        methods.push(if has_body {
            "POST".into()
        } else {
            "GET".into()
        });
    }
    let named: Vec<Option<&EndpointScan<'_>>> = if endpoints.is_empty() {
        vec![None]
    } else {
        endpoints.iter().map(Some).collect()
    };
    let body = if endpoints.iter().any(|e| is_graphql(&e.segments)) {
        graphql_body(&a, &endpoints)
    } else {
        GraphqlBody::NoQuery
    };
    let sole = methods.len() == 1 && endpoints.len() == 1;
    let readings: Vec<ApiReading> = methods
        .iter()
        .flat_map(|method| {
            named.iter().map(|endpoint| {
                price_api_reading(method, explicit, *endpoint, &body, sole, paginate, cfg)
            })
        })
        .collect();
    let mut winning = &readings[0];
    for reading in &readings[1..] {
        if (api_bucket_rank(reading.class), reading.cost)
            > (api_bucket_rank(winning.class), winning.cost)
        {
            winning = reading;
        }
    }
    let cost = readings.iter().map(|r| r.cost).max().unwrap_or(1);
    let endpoint = winning
        .endpoint
        .map(|scan| scan.shown.clone())
        .unwrap_or_default();
    let command = format!("api {} {endpoint}", winning.method)
        .trim()
        .to_string();
    let reason = if readings.len() == 1 {
        winning.reason.clone()
    } else {
        format!(
            "the most conservative reading of a line naming {} method(s) and {} \
             endpoint(s): {}",
            methods.len(),
            endpoints.len(),
            winning.reason
        )
    };
    let mut c = paced(winning.class, cost, "api", None, command, &reason);
    c.api = Some(ApiCall {
        method: winning.method.to_string(),
        endpoint,
        paginate,
        include: a.include,
    });
    charge_pagination(&mut c, paginate, cfg);
    // A method override isn't a reading anyone can price, and a
    // preview name that isn't plain isn't a header anyone can judge.
    // `X-HTTP-Method-Override: DELETE` and `_method=DELETE` left a
    // GraphQL POST at READ and kept the branch-rename exemption,
    // because the classifier priced the method it could see and
    // ignored the one asking to replace it; whether GitHub honours
    // either spelling is unverified, so the spellings refuse, in a
    // header, a field, an endpoint's query or a body file alike.
    // `--preview` reached no structure at all before this: gh turns
    // it into an `Accept` header (inference — nobody here ran real
    // gh), so a value carrying a newline, a credential or header
    // punctuation can't be shown to be a preview name. The name is
    // judged by what a preview is — a short hyphenated word — rather
    // than by a list of headers somebody tried, because trimming
    // each comma piece let `inertia\r\n` run. The shape is all this
    // proves, though: a long unbroken or wholly hex token can't
    // stand there, while a short hyphenated secret such as
    // `abcd1234-efgh5678` can't be told from a preview name and
    // runs, so no document should promise more than the shape.
    // An override with nothing where its value belongs asks for
    // nothing, in a header as in a field or an endpoint parameter:
    // `X-HTTP-Method-Override:` refused here while `_method=` ran,
    // and the credential header reader already says an empty header
    // carries nothing however it's named. The value is what stands
    // behind the first separator with separators and spacing off,
    // so a quoted empty string, a comment and a method behind a
    // space or an `=` all still hold something and refuse.
    let header_override = |header: &str| {
        let header = header.trim();
        let cut = header.find([':', '=', ' ', '\t']).unwrap_or(header.len());
        let value = header[cut..]
            .trim_start_matches([':', '=', ' ', '\t'])
            .trim();
        !value.is_empty() && crate::identity::method_override_header(header[..cut].trim())
    };
    let override_on_line = a.headers.iter().any(|h| header_override(h))
        || a.raw_fields
            .iter()
            .chain(a.typed_fields.iter())
            .any(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair.as_str(), ""));
                !value.trim().is_empty()
                    && crate::identity::method_override_key(key.trim_start_matches('-'))
            })
        || endpoints.iter().any(|scan| {
            scan.parameters
                .as_ref()
                .is_some_and(DecodedParameters::has_override)
        });
    if override_on_line {
        c.refusal = Some(format!(
            "{} carries a method override, and gh-paced can't price a call whose method \
             another part of the line asks the server to replace; spell the method with \
             `-X` instead",
            c.command
        ));
        return c;
    }
    let plain_preview = |value: &str| {
        // No control character anywhere, trimmed or not: a tab after
        // a comma and a carriage return at the end are header text,
        // not spacing. One ordinary space behind a comma is the only
        // spacing a list may carry.
        !value.is_empty()
            && value.bytes().all(|b| b >= b' ' && b != 0x7f)
            && value.split(',').enumerate().all(|(i, piece)| {
                let name = if i == 0 {
                    piece
                } else {
                    piece.strip_prefix(' ').unwrap_or(piece)
                };
                !name.is_empty()
                    && name.len() <= 32
                    && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
                    && name
                        .bytes()
                        .last()
                        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    && name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
                    })
                    && !name.contains("--")
                    // A long hex run or a long unbroken word isn't a
                    // preview name, whatever alphabet it uses: the
                    // names gh documents are short hyphenated words.
                    && !(name.len() >= 16 && name.bytes().all(|b| b.is_ascii_hexdigit()))
                    && !(name.len() >= 20 && !name.contains('-'))
                    && !crate::identity::credential_key(name)
            })
    };
    if a.previews.iter().any(|value| !plain_preview(value)) {
        c.refusal = Some(format!(
            "{} has a --preview value without the shape of a short hyphenated preview name, and gh turns that \
             value into a header, so gh-paced won't hand over one it can't read; pass a \
             name like `--preview inertia`",
            c.command
        ));
        return c;
    }
    if !cfg.allow_admin_api {
        // Every reading, so an allowlisted call can't cover an admin endpoint standing
        // behind it, and an entry for one method can't cover another method beside it.
        // Pagination doesn't widen an entry either: it prices the call the entry admits,
        // and that price is already above the default write burst.
        let mut admitted: Vec<(&str, &String, crate::admin_allow::AdminAllow)> = Vec::new();
        // The body is read once, and only when a reading actually
        // needs the allowlist: an ordinary line shouldn't pay for
        // an `--input` file's fields at all.
        let mut body_fields: Option<crate::admin_allow::FieldSet> = None;
        'readings: for scan in &endpoints {
            let endpoint = scan.endpoint;
            let admin: Vec<(&String, &'static str)> = methods
                .iter()
                .filter_map(|method| {
                    admin_only_segments(method, &scan.segments).map(|what| (method, what))
                })
                .collect();
            if admin.is_empty() {
                continue;
            }
            // Per reading, since the endpoint's own query is part of
            // what that reading sends.
            let fields = crate::admin_allow::fields_with_parameters(
                body_fields.get_or_insert_with(|| crate::admin_allow::body_fields(&a)),
                scan.parameters.as_ref(),
            );
            for (method, what) in admin {
                match crate::admin_allow::check_segments(
                    &cfg.admin_allow_entries,
                    cfg.admin_allow_error.as_deref(),
                    method,
                    &scan.segments,
                    &fields,
                ) {
                    Ok(allowed) => admitted.push((method, endpoint, allowed)),
                    Err(detail) => {
                        let allow_hint = match &cfg.admin_allow_path {
                            Some(p) => format!(
                                "the host-local allowlist {} admits only the exact method and path it names; {detail}",
                                p.display()
                            ),
                            None => format!(
                                "no host-local admin allowlist file is in use; {detail}"
                            ),
                        };
                        c.refusal = Some(format!(
                            "{} calls {what}, which GitHub serves only to an account with admin rights; \
                             without them GitHub answers HTTP 403 or 404, so gh-paced does not send it. {allow_hint} If \
                             this account has admin rights there, set GH_PACED_ALLOW_ADMIN_API=1 for this \
                             call",
                            c.command
                        ));
                        c.admin_allow = None;
                        admitted.clear();
                        break 'readings;
                    }
                }
            }
        }
        if !admitted.is_empty() {
            let mut entries: Vec<&str> = Vec::new();
            for (_, _, allowed) in &admitted {
                if !entries.contains(&allowed.entry.as_str()) {
                    entries.push(&allowed.entry);
                }
            }
            c.reason = format!(
                "{} (admin allowlist {} {})",
                c.reason,
                if entries.len() == 1 {
                    "entry"
                } else {
                    "entries"
                },
                entries
                    .iter()
                    .map(|e| format!("`{e}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            // The record carries the reading that was priced when that reading needed
            // the allowlist, and the first admitted one otherwise.
            let chosen = admitted
                .iter()
                .position(|(method, endpoint, _)| {
                    *method == winning.method
                        && winning
                            .endpoint
                            .is_some_and(|scan| scan.endpoint == *endpoint)
                })
                .unwrap_or(0);
            c.admin_allow = Some(admitted.swap_remove(chosen).2);
        }
    }
    c
}

/// What a REST call needs admin rights for, when `method` on `endpoint` is one of the
/// requests GitHub serves only to repository or organization administrators. The endpoint
/// reads through [`canonical_endpoint_segments`], so an escaped, upper-case or suffixed
/// structural word and an Enterprise prefix in any of those shapes all name the call they
/// spell, while an owner, a repository, a branch or a label keeps its own spelling.
/// `{owner}`-style placeholders count as names. Reads that need only read or push access
/// (listing rulesets or collaborators, reading a branch), removing a collaborator (anyone may
/// remove themselves) and GraphQL are left alone.
///
/// Each exemption answers for its method as well as its path, and an unrecognised method
/// is a write here as it is in pricing. The branch rename didn't: any write whose last
/// segment spelled `rename` walked past the protection check, so a `PUT` or a `DELETE`
/// on `branches/main/protection/rename` ran unjudged. A rename is a POST, spelled out or
/// implied by the fields it carries, and that's the only reading the exemption admits.
/// The repository itself had the same shape in miniature, since only `PATCH` and
/// `DELETE` counted while the organization beside it took every write; a `POST`, a `PUT`
/// or a method nobody knows on `repos/o/r` is its settings too, rather than a call this
/// wrapper leans on GitHub rejecting. Webhooks and Actions permissions need admin rights
/// to read as well, so they take every method, and pagination or body fields don't change
/// any of these answers — they price the call and answer to an allowlist entry, which is
/// a different question from whether it needs admin rights.
pub fn admin_only(method: &str, endpoint: &str) -> Option<&'static str> {
    admin_only_segments(method, &canonical_endpoint_segments(endpoint))
}

/// [`admin_only`] over segments a caller already read, so pricing a
/// line doesn't canonicalise an endpoint again for every method
/// standing on it.
fn admin_only_segments(method: &str, segs: &[String]) -> Option<&'static str> {
    let write = !matches!(method, "GET" | "HEAD" | "OPTIONS");
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    match segs.as_slice() {
        ["repos", _, _] if write => {
            Some("the repository's settings (editing or deleting the repository)")
        }
        ["repos", _, _, "actions", "permissions", ..] => {
            Some("the repository's Actions permissions")
        }
        ["repos", _, _, "hooks", ..] => Some("the repository's webhooks"),
        ["repos", _, _, "rulesets", ..] if write => Some("a change to the repository's rulesets"),
        // Branch names may hold slashes, so a POST ending in `rename` renames the branch
        // its middle segments name, a branch called `protection` included.
        ["repos", _, _, "branches", rest @ ..]
            if write
                && rest.len() >= 2
                && rest[1..].contains(&"protection")
                && !(method == "POST" && rest.last() == Some(&"rename")) =>
        {
            Some("a change to branch protection")
        }
        // Anyone may remove themselves, so a DELETE naming exactly
        // one collaborator stays exempt. The prefix reading covered
        // `collaborators/u/permission` and a DELETE on the collection
        // itself, neither of which is somebody leaving.
        ["repos", _, _, "collaborators", rest @ ..]
            if write && !(method == "DELETE" && rest.len() == 1) =>
        {
            Some("a change to the repository's collaborators")
        }
        ["orgs", _] if write => Some("the organization's settings"),
        ["orgs", _, "actions", "permissions", ..] => Some("the organization's Actions permissions"),
        ["orgs", _, "hooks", ..] => Some("the organization's webhooks"),
        ["orgs", _, "rulesets", ..] if write => Some("a change to the organization's rulesets"),
        _ => None,
    }
}

/// Charge `paginate_cost` tokens for `--paginate` or `--slurp`, on every classification path.
///
/// A paginated write (a GraphQL mutation with a cursor, a POST that follows Link headers) can
/// repeat the write once per page, so it pays the same N tokens as a read.
fn charge_pagination(c: &mut Classification, paginate: bool, cfg: &Config) {
    if paginate {
        c.cost = c.cost.max(cfg.paginate_cost.max(1));
        c.warnings.push(format!(
            "--paginate fetches pages back to back; charging {} {} tokens for this one invocation",
            c.cost,
            c.class.name()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cls(line: &str) -> Classification {
        let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        classify(&args, &Config::default())
    }

    /// `cls` with watches allowed (`GH_PACED_ALLOW_WATCH=1`), so the interval checks show.
    fn clsw(line: &str) -> Classification {
        let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        let cfg = Config {
            allow_watch: true,
            ..Config::default()
        };
        classify(&args, &cfg)
    }

    fn class_of(line: &str) -> Class {
        cls(line).class
    }

    #[test]
    fn local_commands() {
        for line in [
            "",
            "--version",
            "version",
            "help",
            "help pr create",
            "help environment",
            "pr --help",
            "pr create --help",
            "api --help",
            "pr comment 12 -h",
            "completion -s bash",
            "config get git_protocol",
            "config set editor vim",
            "alias list",
            "alias set co 'pr checkout'",
            "auth token --no-refresh",
            "auth token --no-refresh=true --user someone",
            "config set git_protocol ssh --host github.com",
            "config set editor vim -- editor",
            "auth git-credential store",
            "auth git-credential erase",
            "environment",
            "exit-codes",
            "formatting",
            "reference",
            "actions",
            "mintty",
            "accessibility",
        ] {
            assert_eq!(class_of(line), Class::Local, "{line:?}");
        }
    }

    #[test]
    fn help_detection_is_not_fooled_by_a_flag_value() {
        // `-b --help` makes `--help` the body, so gh would post a comment.
        assert_eq!(class_of("pr comment 12 -b --help"), Class::Write);
        // `-h` that is not the last token is not treated as help.
        assert_eq!(class_of("pr comment -h 12 -b x"), Class::Write);
        // An alias or extension receives `--help` as an argument and may still write.
        assert_eq!(class_of("my-alias --help"), Class::Write);
        assert_eq!(class_of("my-alias 12 --help"), Class::Write);
        assert_eq!(class_of("some-extension -h"), Class::Write);
        assert_eq!(cls("my-alias --help").command, "my-alias");
        // `gh extension exec` hands `--help` to the extension, which may ignore it and write.
        assert_eq!(class_of("extension exec foo --help"), Class::Write);
        assert_eq!(class_of("extension exec foo -h"), Class::Write);
        assert_eq!(class_of("extension exec --help"), Class::Write);
        // gh's own extension subcommands still print help locally.
        assert_eq!(class_of("extension list --help"), Class::Local);
        assert_eq!(class_of("extension --help"), Class::Local);
    }

    #[test]
    fn compound_aliases_and_passthrough_commands_are_opaque() {
        // gh adds a user alias such as `issue publish` as a child of the group it extends, so a
        // word that is not one of the group's subcommands runs an alias, which receives `--help`
        // as an argument. cobra strips flags while it looks for the command, so `gh --help
        // publish` and `gh pr --help publish` run the aliases `publish` and `pr publish`.
        for line in [
            "issue publish --help",
            "issue publish -h",
            "issue -R o/r publish --help",
            "pr --help publish",
            "--help publish",
            "config publish x",
            "config publish --help",
            "alias publish",
            "environment publish",
            "mintty publish --help",
            "repo autolink publish --help",
            "extension exec my-ext --help",
            "ext exec my-ext",
            "copilot --help",
        ] {
            let c = cls(line);
            assert_eq!(c.class, Class::Write, "{line:?}");
            assert!(c.opaque, "{line:?}");
            assert!(is_unknown_command(&c), "{line:?}");
        }
        let c = cls("issue publish BODY words");
        assert_eq!(c.command, "issue publish");
        assert_eq!(c.rest_start, 2);
        let c = cls("extension exec my-ext --body=x");
        assert_eq!(c.command, "extension exec");
        assert_eq!(c.rest_start, 2);
        // gh's own commands are unchanged.
        for line in [
            "issue --help",
            "issue list --help",
            "config get editor",
            "config --help",
            "alias set co x",
            "environment",
            "pr",
            "repo autolink",
            "pr -R o/r",
        ] {
            let c = cls(line);
            assert_eq!(c.class, Class::Local, "{line:?}");
            assert!(!c.opaque, "{line:?}");
        }
        // A runnable command's argument is not an alias, even beneath a runnable group.
        let c = cls("codespace ports 8080");
        assert!(!c.opaque);
        assert_eq!(
            cls("codespace ports forward 1:2").command,
            "codespace ports forward"
        );
        assert!(!cls("pr view publish").opaque);
        // cobra's own aliases resolve to the command they name.
        assert_eq!(class_of("cs list"), Class::Read);
        assert_eq!(cls("rs view 1").command, "ruleset view");
        assert_eq!(cls("issue ls").command, "issue list");
        assert!(!cls("secret remove NAME").opaque);
    }

    #[test]
    fn read_commands() {
        for line in [
            "pr view 12",
            "pr list --state open",
            "pr ls",
            "pr status",
            "pr checks 12",
            "pr diff 12",
            "pr checkout 12",
            "pr co 12",
            "-R owner/repo pr view 12",
            "pr -R owner/repo list",
            "issue view 3",
            "issue list",
            "issue status",
            "run view 99",
            "run list",
            "run download 99",
            "workflow list",
            "workflow view ci.yml",
            "repo view",
            "repo list",
            "repo clone owner/repo",
            "repo gitignore list",
            "repo license view mit",
            "repo autolink list",
            "repo deploy-key list",
            "release list",
            "release view v1",
            "release download v1",
            "label list",
            "gist list",
            "gist view abc",
            "secret list",
            "variable list",
            "variable get NAME",
            "cache list",
            "ssh-key list",
            "gpg-key list",
            "org list",
            "project list",
            "project view 1",
            "ruleset list",
            "ruleset check",
            "attestation verify file",
            "auth status",
            "browse 12",
            "extension list",
            "api repos/owner/repo",
            "api /repos/owner/repo/pulls?state=open",
            "api -X GET repos/owner/repo/issues -f state=open",
            "api --method=get repos/owner/repo",
            "api -XGET repos/o/r/issues -F per_page=100",
            "api -X HEAD repos/o/r",
            "api https://api.github.com/repos/o/r",
            "api rate_limit",
            "api graphql -f query={viewer{login}}",
        ] {
            assert_eq!(class_of(line), Class::Read, "{line:?}");
        }
    }

    #[test]
    fn search_commands() {
        for line in [
            "search issues foo",
            "search prs --repo o/r bar",
            "search code baz",
            "search repos x",
            "search commits y",
            "api search/issues?q=foo",
            "api -X GET search/code -f q=bar",
            "extension search thing",
        ] {
            assert_eq!(class_of(line), Class::Search, "{line:?}");
        }
        // `gh status` searches through GraphQL, like `gh api graphql`, so it is READ; it was
        // SEARCH/3, which the burst rule (cost above the SEARCH burst of 2) refused outright.
        let status = cls("status");
        assert_eq!((status.class, status.cost), (Class::Read, STATUS_COST));
        assert!(STATUS_COST as f64 <= Config::default().read.burst);
    }

    #[test]
    fn write_commands() {
        for line in [
            "api -X POST repos/o/r/issues/1/comments -f body=hi",
            "api --method PATCH repos/o/r/issues/1",
            "api --method=put repos/o/r/contents/x",
            "api -XDELETE repos/o/r/labels/x",
            "api repos/o/r/issues/1/comments -f body=hi",
            "api repos/o/r/issues/1/comments -F body=@file.md",
            "api repos/o/r/issues/1/comments --raw-field body=hi",
            "api repos/o/r/issues/1/comments --field body=hi",
            "api --method POST repos/o/r/issues/1/comments --input request.json",
            "api repos/o/r/issues/1/comments --input -",
            "api graphql -f query=mutation{addComment}",
            "api graphql -F query=@-",
            "api graphql --input -",
            "api --unknown-flag repos/o/r",
            "pr create --title t --body b",
            "pr new",
            "pr comment 1 -b hi",
            "pr edit 1 --title t",
            "pr merge 1 --squash",
            "pr close 1",
            "pr reopen 1",
            "pr review 1 --approve",
            "pr ready 1",
            "pr lock 1",
            "pr update-branch 1",
            "issue create -t t -b b",
            "issue comment 1 -b hi",
            "issue edit 1 --add-label x",
            "issue close 1",
            "issue reopen 1",
            "issue delete 1",
            "issue transfer 1 o/r",
            "issue lock 1",
            "issue pin 1",
            "label create bug",
            "label edit bug",
            "label delete bug",
            "label clone o/r",
            "release create v1",
            "release edit v1",
            "release delete v1",
            "release upload v1 file",
            "workflow run ci.yml",
            "workflow enable ci.yml",
            "workflow disable ci.yml",
            "run rerun 1",
            "run cancel 1",
            "run delete 1",
            "repo create x",
            "repo edit --description d",
            "repo delete o/r",
            "repo fork o/r",
            "repo sync",
            "repo rename x",
            "repo archive o/r",
            "repo autolink create",
            "repo deploy-key add key.pub",
            "gist create file.txt",
            "gist edit abc",
            "gist delete abc",
            "secret set NAME",
            "secret delete NAME",
            "variable set NAME",
            "variable delete NAME",
            "cache delete key",
            "ssh-key add k.pub",
            "gpg-key delete 1",
            "project create",
            "project item-add 1",
            "auth login",
            "auth logout",
            "auth refresh",
            "auth switch --user someone",
            "auth token",
            "auth token --no-refresh=false",
            "auth token --user --no-refresh",
            "auth git-credential",
            "extension install o/gh-x",
            "codespace create",
            "my-alias",
            "some-extension arg",
            "--unknown pr view",
            "pr --state open list",
            "copilot suggest x",
        ] {
            assert_eq!(class_of(line), Class::Write, "{line:?}");
        }
    }

    #[test]
    fn git_credential_get() {
        assert_eq!(class_of("auth git-credential get"), Class::GitCredential);
        assert_eq!(
            cls("auth git-credential get").command,
            "auth git-credential get"
        );
    }

    /// Cobra strips any `--flag=value` and longer shorthands while it
    /// looks for the command, so a flag this walk doesn't recognise in
    /// the lead can hide a modelled command whole. Those lines refuse
    /// by the flag's name alone, and dynamic completion refuses beside
    /// them.
    #[test]
    fn an_unknown_lead_flag_and_dynamic_completion_refuse() {
        for (line, named) in [
            ("--user=other auth switch", "--user"),
            ("--host=github.com config get oauth_token", "--host"),
            ("--hostname=tenant.ghe.com api repos/o/r", "--hostname"),
            ("-uother auth switch", "-u"),
            (
                "pr --json=title view https://tenant.ghe.com/o/r/pull/1",
                "--json",
            ),
            ("pr --state open list", "--state"),
            ("--unknown pr view", "--unknown"),
            ("--token=CANARY-X pr view 1", "--token"),
            ("-zCANARY-X pr view 1", "-z"),
        ] {
            let c = cls(line);
            let why = c.refusal.as_deref().unwrap_or_default();
            assert!(
                why.contains(named) && why.contains("put flags after the command"),
                "{line:?}: {c:?}"
            );
            assert!(!why.contains("CANARY-X"), "{line:?}: {why}");
            assert_eq!(c.class, Class::Write, "{line:?}");
        }
        // An unparsable help or version value refuses without echoing it,
        // wherever in the lead it stands.
        for line in [
            "--help=CANARY-X auth switch",
            "--version=CANARY-X",
            "-h=CANARY-X pr view 1",
            "pr --help=CANARY-X view 1",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert!(!format!("{c:?}").contains("CANARY-X"), "{line:?}: {c:?}");
        }
        // Root-only spellings name no command, and the last help flag in
        // the lead wins, because the walk knows it wasn't a repo value.
        for line in [
            "--help=false",
            "--version=false",
            "-h=false",
            "--help=false --version=false",
            "--help=false --help=true auth switch",
            "--help --help=false --help auth setup-git",
            "--repo o/r --help=true pr view 1",
        ] {
            assert_eq!(class_of(line), Class::Local, "{line:?}");
        }
        assert!(cls("--repo -h pr view 1").class != Class::Local);
        assert!(cls("--help=true --help=false auth switch")
            .refusal
            .is_some());
        // Help turned on only in the rest still doesn't count.
        assert_ne!(class_of("auth status --active --help"), Class::Local);
        // Help turned off in the rest cancels it in every spelling,
        // whichever side of the command words the true stood on. The
        // shorthand matters most: where `-h` is cobra's help rather
        // than a value, these run the command, and reading only
        // `--help=` called them local and judged nothing.
        for line in [
            "--help=true config get oauth_token -h=false",
            "--help=true config get oauth_token -h=0",
            "--help=true auth switch -h=false",
            "--help=true auth switch -h=f",
            "--help=true auth switch -h=CANARY-X",
            "--help=true auth switch --help=0",
            "--help=true auth switch --help=f",
            "--help=true auth switch -ah=false",
            "--help auth switch -h=false",
            "config get oauth_token --help -h=false",
            "config get oauth_token --help -h=0",
            "auth switch --help -h=false",
            "auth switch --help -ah=0",
            "auth switch --help --help=f",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert_ne!(c.class, Class::Local, "{line:?}");
            assert!(!format!("{c:?}").contains("CANARY-X"), "{line:?}: {c:?}");
        }
        // A true literal in the rest cancels nothing, and help-shaped
        // git arguments after a clone's `--` only cost the paced
        // reading, never a bypass.
        for line in [
            "--help=true auth switch -h=true",
            "--help=true auth switch --help=1",
            "auth switch --help -h=T",
        ] {
            assert_eq!(class_of(line), Class::Local, "{line:?}");
        }
        for line in [
            "--help=true repo clone https://tenant.ghe.com/o/r -- --help=false",
            "repo clone --help https://tenant.ghe.com/o/r -- -h=false",
            "--help=true repo clone o/r -- --help=false",
        ] {
            assert_ne!(class_of(line), Class::Local, "{line:?}");
        }
        for line in [
            "__complete",
            "__complete pr view https://tenant.ghe.com/o/r/pull/1",
            "__completeNoDesc pr",
            "__complete --help",
            "--help=false __complete pr",
        ] {
            let c = cls(line);
            assert!(!c.opaque, "{line:?}: {c:?}");
            assert!(
                c.refusal
                    .as_deref()
                    .is_some_and(|r| r.contains("completion")),
                "{line:?}: {c:?}"
            );
        }
        // An empty config host is absent, while an identity key still
        // refuses beside it.
        assert_eq!(class_of("config get editor --host="), Class::Local);
        assert_eq!(class_of("config get editor --host= "), Class::Local);
        assert!(cls("config get oauth_token --host=").refusal.is_some());
    }

    /// The credential operation reads the way pflag reads it, so a
    /// `-- get` request gets judged instead of running as a WRITE.
    #[test]
    fn a_credential_operation_reads_like_pflag() {
        for line in [
            "auth git-credential get",
            "auth git-credential -- get",
            "auth git-credential --help=false get",
            "auth git-credential get --help=false",
            "auth git-credential -h=false -- get",
        ] {
            let c = cls(line);
            assert_eq!(c.class, Class::GitCredential, "{line:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        assert_eq!(class_of("auth git-credential -- store"), Class::Local);
        assert_eq!(class_of("auth git-credential --help"), Class::Local);
        for line in [
            "auth git-credential",
            "auth git-credential --help=false",
            "auth git-credential frobnicate",
            "auth git-credential -- frobnicate",
            "auth git-credential get extra",
            "auth git-credential -- get extra",
            "auth git-credential store extra",
            "auth git-credential --bogus get",
            "auth git-credential -zCANARY-X get",
            "auth git-credential --help=CANARY-X get",
            "auth git-credential CANARY-X",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert_ne!(c.class, Class::Local, "{line:?}");
            assert!(!format!("{c:?}").contains("CANARY-X"), "{line:?}: {c:?}");
        }
        // A refused get keeps its class, so git hears quit=1.
        assert_eq!(
            class_of("auth git-credential -- get extra"),
            Class::GitCredential
        );
        // A later false inside the credential arguments cancels an
        // earlier true in the lead.
        assert_eq!(
            class_of("--help=true auth git-credential --help=false get"),
            Class::GitCredential
        );
    }

    #[test]
    fn shared_state_auth_refuses_and_a_token_refresh_is_not_local() {
        for line in ["auth login", "auth logout", "auth refresh", "auth switch"] {
            let c = cls(line);
            assert_eq!(c.class, Class::Write, "{line}");
            assert!(
                c.refusal.as_deref().is_some_and(|r| r.contains("shares")),
                "{line}: {:?}",
                c.refusal
            );
        }
        assert_eq!(class_of("auth token --no-refresh"), Class::Local);
        assert_eq!(class_of("auth token"), Class::Write);
        assert_eq!(
            class_of("auth token --hostname ghe.example.invalid -u octocat"),
            Class::Write
        );
        // Setup-git rewires git's helper to the real gh, and a per-host
        // config key moves the login itself. Neither is local any more,
        // however local the write looks.
        for line in [
            "auth setup-git",
            "auth setup-git --hostname ghe.example.invalid",
            "config set user other --host github.com",
            "config set oauth_token X --host github.com",
            "config set users X --host github.com",
            "config set api_host other.example.invalid --host github.com",
            "config set -hgithub.com user other",
            "config set oauth_token X",
            "config set http_unix_socket /tmp/x",
            "config set --bogus user other",
            // The reading half of the pair: a token key prints whichever
            // login is active, checked against a fake store whose active
            // login wasn't the configured one.
            "config get oauth_token --host github.com",
            "config get refresh_token --host github.com",
            "config get user --host github.com",
            "config get users --host github.com",
            "config get -hgithub.com oauth_token",
            "config get --host=github.com api_host",
            "config get oauth_token",
            "config get http_unix_socket",
            "config get --bogus oauth_token",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line}: {c:?}");
            assert_ne!(c.class, Class::Local, "{line}");
        }
        assert!(
            !cls("auth setup-git").refusal.unwrap().contains("  "),
            "a refusal classify prints carries no runs of spaces"
        );
        assert_eq!(class_of("config set editor vim"), Class::Local);
        assert_eq!(class_of("config get editor"), Class::Local);
        assert_eq!(class_of("config list --host github.com"), Class::Local);
        assert_eq!(
            class_of("config get git_protocol --host github.com"),
            Class::Local
        );
        assert_eq!(
            class_of("config set git_protocol ssh --host github.com"),
            Class::Local
        );
        // The exact parser: a value flag takes the next word, so a hostname
        // standing where a template belongs isn't a hostname at all.
        let args = |line: &str| -> Vec<String> { line.split(' ').map(String::from).collect() };
        let (_, p) = parse_auth(
            &args("auth status --json hosts --template --hostname=github.com"),
            "status",
        )
        .unwrap();
        assert!(p.values_of("hostname").is_empty());
        assert_eq!(p.values_of("template"), ["--hostname=github.com"]);
        let (_, p) = parse_auth(&args("auth status -at --active=false"), "status").unwrap();
        assert_eq!(p.bool_of("active"), Some(false));
        assert_eq!(p.bool_of("show-token"), Some(true));
        assert!(
            parse_auth(&args("auth status --json hosts -- --active"), "status").is_err(),
            "a word after -- isn't a flag"
        );
        assert!(parse_auth(&args("auth status --bogus"), "status").is_err());
        assert!(parse_auth(&args("auth token --user"), "token").is_err());
        assert!(parse_auth(&args("auth status --active=maybe"), "status").is_err());
        // Gh's documented api boolean, which a stale table used to reject.
        assert!(parse_api(&args("--allow-escape-sequences repos/o/r"))
            .unknown
            .is_none());
        let a = parse_api(&args("-H Authorization:Bearer --header=Cookie:x repos/o/r"));
        assert_eq!(a.headers.len(), 2);
        let a = parse_api(&args(
            "--hostname ghe.example.invalid --hostname=github.com -f body=--hostname repos/o/r",
        ));
        assert_eq!(a.hostnames, ["ghe.example.invalid", "github.com"]);
        assert_eq!(a.positionals, ["repos/o/r"]);
    }

    #[test]
    fn issue_artifacts_are_modelled_rather_than_opaque() {
        for (line, class, command) in [
            ("issue artifact list 1", Class::Read, "issue artifact list"),
            ("issue artifact ls 1", Class::Read, "issue artifact list"),
            (
                "issue artifact view 1 2",
                Class::Read,
                "issue artifact view",
            ),
            (
                "issue artifact download 1",
                Class::Read,
                "issue artifact download",
            ),
            (
                "issue artifact create 1 notes.md",
                Class::Write,
                "issue artifact create",
            ),
            (
                "issue artifact new 1 notes.md",
                Class::Write,
                "issue artifact create",
            ),
            (
                "issue artifact edit 1 2",
                Class::Write,
                "issue artifact edit",
            ),
            (
                "issue artifact delete 1 2 --yes",
                Class::Write,
                "issue artifact delete",
            ),
        ] {
            let c = cls(line);
            assert_eq!((c.class, c.command.as_str()), (class, command), "{line}");
            assert!(!c.opaque, "{line}: {c:?}");
            assert_eq!(c.sub.as_deref(), Some("artifact"), "{line}");
        }
        assert_eq!(class_of("issue artifact"), Class::Local);
        assert_eq!(class_of("issue artifact view --help"), Class::Local);
        // A list's limit costs what any other list's does.
        assert_eq!(cls("issue artifact list 1 -L 1000").cost, 10);
        // An unknown word beneath the group still names an alias, or a
        // built-in newer than this tree.
        assert!(cls("issue artifact publish 1").opaque);
    }

    #[test]
    fn paginate_and_limit_costs() {
        let c = cls("api --paginate repos/o/r/issues");
        assert_eq!((c.class, c.cost), (Class::Read, 10));
        assert!(!c.warnings.is_empty());
        let c = cls("api --slurp --paginate repos/o/r/issues");
        assert_eq!(c.cost, 10);
        let c = cls("api -X GET --paginate search/issues -f q=x");
        assert_eq!((c.class, c.cost), (Class::Search, 10));
        assert_eq!(cls("pr list -L 1000").cost, 10);
        assert_eq!(cls("pr list --limit=250").cost, 3);
        assert_eq!(cls("pr list -L50").cost, 1);
        assert_eq!(cls("search issues x --limit 300").cost, 3);
        // A paginated write can repeat once per page, so it pays the same N tokens as a read.
        let c = cls("api --paginate -X POST repos/o/r/x");
        assert_eq!((c.class, c.cost), (Class::Write, 10));
        assert!(!c.warnings.is_empty());
        let c = cls("api graphql --paginate -f query=mutation{x}");
        assert_eq!((c.class, c.cost), (Class::Write, 10));
        // An unrecognised flag makes the call WRITE, and must not drop the pagination charge.
        // Its value may have been read as the method or endpoint, so neither is kept.
        for line in [
            "api --token CANARY repos/o/r",
            "api --token=CANARY repos/o/r",
            "api -ZCANARY repos/o/r",
            "api --token -X CANARY repos/o/r",
        ] {
            let c = cls(line);
            assert_eq!(
                (c.class, c.command.as_str()),
                (Class::Write, "api <unparsed>"),
                "{line:?}"
            );
            let api = c.api.as_ref().unwrap();
            for text in [&c.command, &c.reason, &api.method, &api.endpoint] {
                assert!(!text.contains("CANARY"), "{line:?}: {text:?}");
            }
        }
        assert!(!cls("--token=CANARY pr list").reason.contains("CANARY"));
        assert!(!cls("pr --token=CANARY list").reason.contains("CANARY"));
        for line in [
            "api --allow-escape-sequences --paginate -X POST repos/o/r/x",
            "api --paginate --allow-escape-sequences -X POST repos/o/r/x",
            "api -Z --slurp --paginate repos/o/r/issues",
        ] {
            let c = cls(line);
            assert_eq!((c.class, c.cost), (Class::Write, 10), "{line:?}");
            assert!(!c.warnings.is_empty(), "{line:?}");
        }
    }

    /// gh honours the last occurrence of a scalar flag; gh-paced takes the most conservative of
    /// all occurrences, so neither order escapes the charge or the refusal.
    #[test]
    fn repeated_flags_use_the_most_conservative_value() {
        assert_eq!(cls("pr list --limit 1 --limit 1000").cost, 10);
        assert_eq!(cls("pr list --limit 1000 --limit 1").cost, 10);
        assert_eq!(cls("pr list -L 1 --limit=1000").cost, 10);
        assert!(clsw("run watch 1 --interval 30 --interval 1")
            .refusal
            .is_some());
        assert!(clsw("run watch 1 -i 1 --interval 30").refusal.is_some());
        assert!(clsw("pr checks 1 --watch --interval 60 -i 2")
            .refusal
            .is_some());
        assert!(clsw("run watch 1 -i 30 --interval 45").refusal.is_none());
    }

    /// gh sleeps `interval` seconds and honours the last value; zero or a negative value means
    /// no sleep at all, so any such value is refused wherever it appears.
    #[test]
    fn non_positive_or_unreadable_intervals_are_refused() {
        for line in [
            "run watch 1 --interval 30 --interval -1",
            "run watch 1 --interval -1 --interval 30",
            "run watch 1 -i 30 -i -1",
            "run watch 1 -i30 -i=-5",
            "run watch 1 --interval=0",
            "run watch 1 --interval 30s",
            "run watch 1 --interval 0x1e",
            "run watch 1 --interval 036",
            "run watch 1 --interval=+30",
            "pr checks 1 --watch --interval 60 --interval -1",
            "pr checks 1 --watch -i -1",
        ] {
            let c = clsw(line);
            assert!(c.refusal.is_some(), "{line:?} must be refused");
        }
        // The fast-watch override allows a short interval, never a non-positive one.
        let cfg = Config {
            allow_fast_watch: true,
            allow_watch: true,
            ..Config::default()
        };
        let argv = |line: &str| -> Vec<String> { line.split(' ').map(String::from).collect() };
        assert!(classify(&argv("run watch 1 -i 30 -i -1"), &cfg)
            .refusal
            .is_some());
        assert!(classify(&argv("run watch 1 -i 0"), &cfg).refusal.is_some());
        let c = classify(&argv("run watch 1 -i 1"), &cfg);
        assert!(c.refusal.is_none());
        assert_eq!(c.deadline_secs, Some(4.0));
    }

    /// pflag reads boolean shorthands in a group one letter at a time until a value shorthand
    /// takes the rest of the token, so `-dL1000` is `--draft --limit 1000`.
    #[test]
    fn grouped_shorthands_are_read() {
        assert_eq!(cls("pr list --limit 1 -dL1000").cost, 10);
        assert_eq!(cls("pr list -dL 1000").cost, 10);
        assert_eq!(cls("run list -aL1000").cost, 10);
        assert_eq!(cls("run list -aL=1000").cost, 10);
        assert!(clsw("pr checks 1 --watch -i 60 -wi1").refusal.is_some());
        assert!(clsw("run watch 1 --interval 60 -xi -1").refusal.is_some());
        // `-R` takes the rest of the token as the repository, so `L` there is not a flag.
        assert_eq!(cls("pr list -RL1000/x").cost, 1);
        // `=` gives the rest of the token to the letter before it.
        assert_eq!(cls("pr list -d=L1000").cost, 1);
        assert_eq!(
            short_group_value("dL1000", 'L'),
            GroupValue::Attached("1000")
        );
        assert_eq!(short_group_value("dL", 'L'), GroupValue::Next);
        assert_eq!(short_group_value("RL5", 'L'), GroupValue::Absent);
        assert_eq!(short_group_value("d", 'L'), GroupValue::Absent);
        // A token read as another flag's value is still examined as a flag. One reading of
        // each of these gives the limit a word nobody can price, so none of them runs cheap;
        // spelling the text with `=` makes it one word and the real limit prices normally.
        for line in [
            "pr list --label -dL --limit 1000",
            "pr list --search -L -L 1000",
            "pr list --limit --limit=1000",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert_eq!(c.cost, u32::MAX, "{line:?}");
        }
        assert_eq!(cls("pr list --label=-dL --limit 1000").cost, 10);
        assert_eq!(cls("pr list --search=-L -L 1000").cost, 10);
    }

    /// pflag reads integers with Go's base-prefix rules, so `--limit=0x3e8` is 1000.
    #[test]
    fn limit_values_are_read_as_gh_reads_them() {
        for line in [
            "pr list --limit=0x3e8",
            "pr list -L 0X3E8",
            "pr list --limit 0o1750",
            "pr list --limit 01750",
            "pr list --limit 0b1111101000",
            "pr list --limit 1_000",
            "pr list --limit +1000",
            "pr list -L0x3e8",
        ] {
            assert_eq!(cls(line).cost, 10, "{line:?}");
        }
        // Nobody here has confirmed that gh rejects a zero, negative or unreadable limit
        // on every list, and a command that reads zero as "no limit" would page without
        // bound. Those lines refuse here instead, at an unbounded cost.
        for line in ["pr list --limit=-5000", "pr list --limit=lots"] {
            let c = cls(line);
            assert_eq!(c.cost, u32::MAX, "{line:?}");
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
        }
        assert_eq!(parse_go_int("0x3e8"), Some(1000));
        assert_eq!(parse_go_int("-0b11"), Some(-3));
        assert_eq!(parse_go_int("010"), Some(8));
        assert_eq!(parse_go_int("0"), Some(0));
        assert_eq!(parse_go_int("0x"), None);
        assert_eq!(parse_go_int("12z"), None);
        // Far beyond u64: still the most conservative charge, not dropped.
        assert_eq!(
            cls("pr list --limit 99999999999999999999999").cost,
            u32::MAX
        );
    }

    /// One limit reader prices every list, so a value it can't price refuses on the newer
    /// commands exactly as it does on `pr list` — every spelling, and beside a valid
    /// occurrence in either order. A positive limit keeps its old cost throughout.
    #[test]
    fn an_unpriceable_limit_refuses_on_every_list() {
        let commands = [
            "pr list",
            "issue list",
            "run list",
            "workflow list",
            "repo list",
            "release list",
            "label list",
            "gist list",
            "secret list",
            "variable list",
            "cache list",
            "ssh-key list",
            "gpg-key list",
            "org list",
            "project list",
            "project item-list 1",
            "project field-list 1",
            "ruleset list",
            "codespace list",
            "codespace ports",
            "extension list",
            "agent-task list",
            "search issues x",
            "extension search x",
            "discussion list",
            "skill list",
            "skills list",
            "skill search x",
            "issue artifact list 1",
            "repo autolink list",
            "repo deploy-key list",
            "repo gitignore list",
            "repo license list",
        ];
        for command in commands {
            let c = cls(&format!("{command} -L 200"));
            assert_eq!(c.cost, 2, "{command:?} with a valid limit: {c:?}");
            assert!(c.refusal.is_none(), "{command:?}: {c:?}");
            for limit in ["-L 0", "--limit=-1", "-L lots"] {
                let line = format!("{command} {limit}");
                let c = cls(&line);
                assert_eq!(c.cost, u32::MAX, "{line:?}: {c:?}");
                let refusal = c.refusal.unwrap_or_default();
                assert!(refusal.contains("--limit"), "{line:?}: {refusal}");
            }
        }
        // Every spelling of the flag, a missing value and an empty one included. The
        // flag at the end of the line used to vanish from the scan altogether.
        for line in [
            "discussion list -L0",
            "discussion list -L=0",
            "discussion list --limit 0",
            "discussion list --limit=0",
            "discussion list -L -1",
            "discussion list -L=-1",
            "discussion list --limit +0",
            "discussion list --limit 0x0",
            "discussion list --limit 00",
            "discussion list -L 1.5",
            "discussion list -L 1e3",
            "discussion list -L=",
            "discussion list --limit=",
            "discussion list -L",
            "discussion list --limit",
            "pr list -dL0",
            "pr list -dL",
            "pr list -L --json",
            "pr list --limit 999999999999999999999999999999999999999999999999999999999999999999999999999999",
            // A valid occurrence doesn't vouch for an unpriceable one, in either order.
            "skill search x -L 100 -L 0",
            "skill search x -L 0 -L 100",
            "repo deploy-key list --limit 200 --limit=lots",
            "repo autolink list --limit=lots --limit 200",
            // The other reads that take a limit flag standing on them, and a watch,
            // whose deadline must not be worked out from an unbounded cost.
            "discussion view 1 -L 0",
            "repo autolink view 1 -L 0",
            "status -L 0",
            "browse -L lots",
            "credits -L",
        ] {
            let c = cls(line);
            assert_eq!(c.cost, u32::MAX, "{line:?}: {c:?}");
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
        }
        let c = clsw("pr checks 1 --watch --interval 60 -L 0");
        assert!(c.refusal.is_some(), "{c:?}");
        assert_eq!(c.deadline_secs, None);
        // A missing interval is the same class: the scan used to drop it and price the
        // default pace instead.
        assert!(clsw("run watch 1 -i").refusal.is_some());
        assert!(clsw("run watch 1 --interval").refusal.is_some());
        assert!(clsw("run watch 1 -i=").refusal.is_some());
        // The one read the limit reader doesn't price: an exact parser refuses the flag.
        assert!(cls("auth status -L 0").refusal.is_some());
        // Benign limits are unchanged, boundaries included.
        for (line, cost) in [
            ("pr list -L 1", 1),
            ("pr list -L 100", 1),
            ("pr list -L 101", 2),
            ("discussion list", 1),
            ("status", 10),
            ("status -L 1000", 10),
            ("browse 1", 1),
            ("credits", 1),
            ("repo deploy-key list -L 30", 1),
        ] {
            let c = cls(line);
            assert_eq!(c.cost, cost, "{line:?}: {c:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
    }

    #[test]
    fn watch_loops_are_charged_and_fast_ones_refused() {
        let c = clsw("pr checks 12 --watch");
        assert_eq!(c.cost, 20);
        assert!(c.refusal.is_some(), "default 10 s interval is too fast");
        let c = clsw("pr checks 12 --watch --interval 60");
        assert!(c.refusal.is_none());
        assert_eq!(c.cost, 20);
        let c = clsw("run watch 99");
        assert!(c.refusal.is_some(), "default 3 s interval is too fast");
        let c = clsw("run watch 99 -i 30");
        assert!(c.refusal.is_none());
        // 20 tokens: 2 for startup, then 4 polls of 4 requests each, 30 s apart: 120 s.
        assert_eq!(c.deadline_secs, Some(120.0));
        // 20 tokens: 2 for startup, then 9 polls of 2 requests each, 30 s apart: 270 s.
        assert_eq!(
            clsw("pr checks 12 --watch --interval 30").deadline_secs,
            Some(270.0)
        );
        let c = cls("pr checks 12");
        assert_eq!(c.cost, 1);
        assert!(c.refusal.is_none());
        assert_eq!(c.deadline_secs, None);
        // A single `--watch=false` is off. A flag that sets a cost takes its most
        // conservative occurrence when it's repeated, as `--limit` and `--interval`
        // already did, so a later false doesn't unprice the watch standing beside it.
        for line in ["pr checks 12 --watch=false", "pr checks 12 --watch=0"] {
            let c = cls(line);
            assert_eq!((c.cost, c.deadline_secs), (1, None), "{line:?}");
            assert!(c.refusal.is_none(), "{line:?}");
        }
        for line in [
            "pr checks 12 --watch=false --watch",
            "pr checks 12 --watch --watch=F",
            "pr checks 12 --watch=true",
            "pr checks 12 --watch=maybe",
        ] {
            let c = clsw(line);
            assert_eq!(c.cost, 20, "{line:?}");
            assert!(
                c.refusal.is_some(),
                "{line:?}: default interval is too fast"
            );
        }
        assert_eq!(cls("pr view 12").deadline_secs, None);
        let cfg = Config {
            allow_fast_watch: true,
            allow_watch: true,
            ..Config::default()
        };
        let args: Vec<String> = ["run", "watch", "1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(classify(&args, &cfg).refusal.is_none());
    }

    #[test]
    fn api_parser_follows_pflag_rules() {
        let args: Vec<String> = ["-iXPOST", "repos/o/r", "-f", "-body=x", "--", "--input"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let a = parse_api(&args);
        assert_eq!(a.method.as_deref(), Some("POST"));
        assert!(a.include, "-i in a combined short group");
        assert_eq!(a.raw_fields, vec!["-body=x".to_string()]);
        assert_eq!(
            a.positionals,
            vec!["repos/o/r".to_string(), "--input".to_string()]
        );
        assert!(a.input.is_none());
        let args: Vec<String> = ["-H", "-X", "repos/o/r"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let a = parse_api(&args);
        assert!(a.method.is_none(), "-X here is the value of -H");
        assert!(!a.include);
        assert!(cls("api --include repos/o/r").api.expect("api").include);
        assert!(!cls("api repos/o/r").api.expect("api").include);
        assert!(
            !cls("api -H -i repos/o/r").api.expect("api").include,
            "-i here is the value of -H"
        );
        assert_eq!(normalize_endpoint("/repos/o/r?x=1"), "repos/o/r");
        assert_eq!(
            normalize_endpoint("https://api.github.com/graphql"),
            "graphql"
        );
    }

    #[test]
    fn graphql_query_files_are_inspected() {
        let dir = std::env::temp_dir().join(format!("gh-paced-gql-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let q = dir.join("q.graphql");
        std::fs::write(&q, "query { viewer { login } }").unwrap();
        let m = dir.join("m.graphql");
        std::fs::write(
            &m,
            "mutation { addComment(input: {}) { clientMutationId } }",
        )
        .unwrap();
        let inp = dir.join("in.json");
        std::fs::write(&inp, r#"{"query": "mutation X { y }"}"#).unwrap();
        let line = |extra: &str| -> Class {
            let mut args = vec!["api".to_string(), "graphql".to_string()];
            args.extend(extra.split_whitespace().map(str::to_string));
            classify(&args, &Config::default()).class
        };
        assert_eq!(line(&format!("-F query=@{}", q.display())), Class::Read);
        assert_eq!(line(&format!("-F query=@{}", m.display())), Class::Write);
        assert_eq!(line(&format!("--input {}", inp.display())), Class::Write);
        assert_eq!(line("-F query=@/nonexistent/file"), Class::Write);
        // gh sends the --input file as the request body (fields move to the URL), so a query
        // field cannot vouch for it: stdin cannot be inspected, and a mutation file is a write.
        assert_eq!(
            line("-f query=query{viewer{login}} --input -"),
            Class::Write
        );
        assert_eq!(
            line(&format!("-f query=query{{x}} --input {}", inp.display())),
            Class::Write
        );
        let qin = dir.join("qin.json");
        std::fs::write(&qin, r#"{"query": "query { viewer { login } }"}"#).unwrap();
        assert_eq!(line(&format!("--input {}", qin.display())), Class::Read);
        // Every query value counts, whichever gh keeps, and `--input` is no different
        // for being a scalar flag: the parser used to keep only the last file, so a
        // query standing after a mutation, or after stdin, priced the whole call.
        assert_eq!(line("-f query=query{x} -f query=mutation{y}"), Class::Write);
        assert_eq!(line("-f query=mutation{y} -f query=query{x}"), Class::Write);
        assert_eq!(
            line(&format!(
                "--input {} --input {}",
                inp.display(),
                qin.display()
            )),
            Class::Write
        );
        assert_eq!(
            line(&format!(
                "--input {} --input {}",
                qin.display(),
                inp.display()
            )),
            Class::Write
        );
        assert_eq!(
            line(&format!("--input - --input {}", qin.display())),
            Class::Write
        );
        assert_eq!(
            line(&format!(
                "--input {} --input {}",
                qin.display(),
                qin.display()
            )),
            Class::Read
        );
        // GraphQL is inspected whatever the method, and only the methods GraphQL is
        // served over can read at all.
        assert_eq!(line("-X GET -f query=mutation{y}"), Class::Write);
        assert_eq!(line("-X GET -f query=query{y}"), Class::Read);
        assert_eq!(line("-X POST -f query=query{y}"), Class::Read);
        for method in [
            "DELETE", "PUT", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT",
        ] {
            assert_eq!(
                line(&format!("-X {method} -f query=query{{y}}")),
                Class::Write,
                "{method}"
            );
        }
        // No query at all, and an empty one, leave nothing to vouch for a read.
        assert_eq!(line(""), Class::Write);
        assert_eq!(line("-f query="), Class::Write);
        assert_eq!(line("-F query="), Class::Write);
        let empty = dir.join("empty.json");
        std::fs::write(&empty, r#"{"query": "  "}"#).unwrap();
        assert_eq!(line(&format!("--input {}", empty.display())), Class::Write);
        let blank = dir.join("blank.graphql");
        std::fs::write(&blank, " \n").unwrap();
        assert_eq!(
            line(&format!("-F query=@{}", blank.display())),
            Class::Write
        );
        assert!(contains_word("mutation{x}", "mutation"));
        assert!(!contains_word("query { mutations }", "mutation"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// gh-paced cannot count the requests a watch makes, so a watch is refused unless
    /// `GH_PACED_ALLOW_WATCH=1` accepts the estimate. The charge and deadline are still worked
    /// out so the refusal can name them; a plain `pr checks` is untouched.
    #[test]
    fn watches_need_an_explicit_opt_in() {
        for line in [
            "pr checks 12 --watch --interval 60",
            "run watch 99 -i 30",
            "run watch 99",
        ] {
            let c = cls(line);
            let refusal = c.refusal.as_deref().unwrap_or_default();
            assert!(
                refusal.contains("GH_PACED_ALLOW_WATCH=1"),
                "{line:?}: {refusal}"
            );
            assert!(
                refusal.contains("cannot count the requests"),
                "{line:?}: {refusal}"
            );
            assert_eq!(c.cost, 20, "{line:?}");
            assert!(c.deadline_secs.is_some(), "{line:?}");
            assert!(clsw(&format!("{line} -i 30")).refusal.is_none(), "{line:?}");
        }
        // A too-fast interval is reported alongside, so one retry fixes both.
        let refusal = cls("run watch 99").refusal.unwrap();
        assert!(
            refusal.contains("faster than the 30 s minimum"),
            "{refusal}"
        );
        let c = cls("pr checks 12");
        assert_eq!((c.cost, c.deadline_secs, c.refusal), (1, None, None));
    }

    /// A `--` can be another flag's value (`--label --`), and gh then reads the flags after it.
    /// gh-paced does not know which flags take a value, so it reads past every `--`.
    #[test]
    fn a_double_dash_flag_value_does_not_hide_later_flags() {
        assert_eq!(cls("pr list --label -- --limit 1000").cost, 10);
        assert_eq!(cls("pr list --search -- -L1000").cost, 10);
        assert_eq!(cls("issue list --label -- --limit=250").cost, 3);
        // `--repo --` takes the `--`, so `--watch` after it is a real flag.
        let c = cls("pr checks 12 --repo -- --watch --interval 60");
        assert_eq!(c.cost, 20);
        assert!(c.deadline_secs.is_some());
        // A watch that is on before a `--` stays on whatever follows, since that `--` may end
        // the flags.
        let c = cls("pr checks 12 --watch --interval 60 -- --watch=false");
        assert!(c.deadline_secs.is_some());
        // Off everywhere is still off.
        let c = cls("pr checks 12 -- --watch=false");
        assert_eq!((c.cost, c.deadline_secs), (1, None));
    }

    /// A single `--paginate=false` is off, while a repeated flag that sets a cost takes
    /// its most conservative occurrence, as `--limit` already did. `--include` describes
    /// the output rather than pricing it, so it keeps pflag's reading.
    #[test]
    fn api_booleans_honour_explicit_false_values() {
        let args = |line: &str| -> Vec<String> { line.split(' ').map(String::from).collect() };
        for line in [
            "api --paginate=false repos/o/r/issues",
            "api --paginate=0 --slurp=false repos/o/r/issues",
        ] {
            let c = cls(line);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "{line:?}");
        }
        for line in [
            "api --paginate=false --paginate repos/o/r/issues",
            "api --paginate --paginate=false repos/o/r/issues",
            "api --slurp --slurp=false repos/o/r/issues",
            "api --paginate --slurp=false repos/o/r/issues",
        ] {
            assert_eq!(cls(line).cost, 10, "{line:?}");
        }
        assert_eq!(cls("api --paginate=maybe repos/o/r/issues").cost, 10);
        assert!(!parse_api(&args("--include=false repos/o/r")).include);
        assert!(!parse_api(&args("--include --include=false repos/o/r")).include);
        assert!(parse_api(&args("--include=false --include repos/o/r")).include);
        let a = parse_api(&args("-i=false repos/o/r"));
        assert!(!a.include);
        assert_eq!(a.unknown, None);
        assert_eq!(a.positionals, ["repos/o/r"]);
        let c = cls("api -i=false repos/o/r");
        assert_eq!((c.class, c.cost), (Class::Read, 1));
        assert!(parse_api(&args("-i=true repos/o/r")).include);
        assert!(parse_api(&args("-i repos/o/r")).include);
        // `-hi=false`: help, then include false.
        assert!(!parse_api(&args("-hi=false repos/o/r")).include);
    }

    /// #592 gh-paced-permission-403: requests GitHub serves only to administrators are refused
    /// before they reach GitHub, naming the override; reads that need only read or push access,
    /// and GraphQL, are not.
    #[test]
    fn admin_only_endpoints_are_refused() {
        for line in [
            "api repos/o/r/actions/permissions",
            "api -X GET /repos/{owner}/{repo}/actions/permissions/workflow",
            "api https://api.github.com/repos/o/r/actions/permissions?x=1",
            "api repos/o/r/hooks",
            "api -X POST repos/o/r/hooks -f name=web",
            "api -X DELETE repos/o/r/hooks/1",
            "api -X PATCH repos/o/r -f description=x",
            "api -X delete repos/o/r",
            "api -X POST repos/o/r/rulesets -f name=x",
            "api -X PUT repos/o/r/branches/main/protection --input p.json",
            "api -X DELETE repos/o/r/branches/feat/x/protection/required_signatures",
            "api -X PUT repos/o/r/collaborators/u",
            "api https://ghe.example/api/v3/repos/o/r/hooks",
            "api -X PATCH orgs/acme -f name=x",
            "api orgs/acme/hooks",
            "api orgs/acme/actions/permissions",
            "api -X PUT orgs/acme/rulesets/1 --input r.json",
        ] {
            let c = cls(line);
            let refusal = c
                .refusal
                .unwrap_or_else(|| panic!("{line:?} must be refused"));
            assert!(
                refusal.contains("GH_PACED_ALLOW_ADMIN_API=1"),
                "{line:?}: {refusal}"
            );
            assert!(refusal.contains("admin rights"), "{line:?}: {refusal}");
            let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
            let cfg = Config {
                allow_admin_api: true,
                ..Config::default()
            };
            assert!(
                classify(&args, &cfg).refusal.is_none(),
                "{line:?} with the override"
            );
        }
        for line in [
            "api repos/o/r",
            "api repos/o/r/rulesets",
            "api repos/o/r/rules/branches/main",
            "api repos/o/r/collaborators",
            "api repos/o/r/collaborators/u/permission",
            "api repos/o/r/branches/main",
            "api repos/o/r/branches/main/protection",
            "api -X POST repos/o/r/branches/protection/rename -f new_name=x",
            "api -X POST repos/o/r/branches/rel/protection/x/rename -f new_name=y",
            "api -X DELETE repos/o/r/collaborators/me",
            "api -X POST repos/o/r/issues -f title=t",
            "api orgs/acme",
            "api repos/o/hooks",
            "api graphql -f query=mutation{x}",
        ] {
            assert!(cls(line).refusal.is_none(), "{line:?} must not be refused");
        }
    }

    /// Dot segments walked an admin endpoint past the admin check, in
    /// every spelling a review tried and several it didn't. One
    /// normaliser cleans the path now, so the check, the allowlist and
    /// the shown endpoint all read the same answer, and ordinary
    /// endpoints keep their classes through it.
    #[test]
    fn a_cleaned_endpoint_still_names_the_call_it_spells() {
        for (raw, want) in [
            ("./repos/o/r/hooks", "repos/o/r/hooks"),
            ("repos/./o/r/hooks", "repos/o/r/hooks"),
            ("x/../repos/o/r/hooks", "repos/o/r/hooks"),
            ("../repos/o/r/hooks", "repos/o/r/hooks"),
            ("a/b/../../repos/o/r/hooks", "repos/o/r/hooks"),
            (
                "https://api.github.com/./repos/o/r/hooks",
                "repos/o/r/hooks",
            ),
            ("repos//o/r/hooks", "repos/o/r/hooks"),
            ("repos/o//r//hooks/", "repos/o/r/hooks"),
            (r"repos\o\r\hooks", "repos/o/r/hooks"),
            (r".\repos\o\r\hooks", "repos/o/r/hooks"),
            ("x/%2e%2e/repos/o/r/hooks", "repos/o/r/hooks"),
            ("x/%2E%2e/repos/o/r/hooks", "repos/o/r/hooks"),
            ("repos/%2e/o/r/hooks", "repos/o/r/hooks"),
            ("repos%2fo%2Fr%2fhooks", "repos/o/r/hooks"),
            ("repos%5co%5Cr%5chooks", "repos/o/r/hooks"),
            ("x%2f..%2frepos/o/r/hooks", "repos/o/r/hooks"),
            (r"\\api.github.com\repos\o\r\hooks", "repos/o/r/hooks"),
            // The decoding repeats, so a double-encoded dot arrives
            // where a single one does. An escape off the safe list,
            // and one that isn't an escape at all, stand as spelled.
            ("repos/o/r%252ehooks", "repos/o/r.hooks"),
            ("repos/o/r/contents/a%20b", "repos/o/r/contents/a%20b"),
            ("repos/o/r/contents/%zz%2", "repos/o/r/contents/%zz%2"),
            ("repos/{owner}/{repo}/issues", "repos/{owner}/{repo}/issues"),
            ("graphql", "graphql"),
            ("./graphql", "graphql"),
            ("api/v3/repos/o/r", "api/v3/repos/o/r"),
            ("", ""),
            ("./", ""),
            ("..", ""),
        ] {
            assert_eq!(normalize_endpoint(raw), want, "{raw:?}");
        }
        for line in [
            "api -X POST ./repos/o/r/hooks -f name=web",
            "api -X POST repos/./o/r/hooks -f name=web",
            "api -X POST x/../repos/o/r/hooks -f name=web",
            "api -X POST https://api.github.com/./repos/o/r/hooks -f name=web",
            "api -X POST repos//o/r/hooks -f name=web",
            "api -X POST x/%2e%2e/repos/o/r/hooks -f name=web",
            "api -X PATCH x/../repos/o/r -f description=x",
            "api -X PUT repos/o/r/./branches/main/protection --input p.json",
            "api api/./v3/repos/o/r/hooks",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?} must be refused: {c:?}");
            // The endpoint a record shows is the cleaned one, so a log
            // doesn't hold a spelling the check never read.
            assert!(
                !c.command.contains("/./") && !c.command.contains(".."),
                "{line:?}: {}",
                c.command
            );
        }
        assert_eq!(
            cls("api -X POST x/../repos/o/r/hooks").command,
            "api POST repos/o/r/hooks"
        );
        // Ordinary work keeps its class through the cleaning: GraphQL
        // in both shapes, search, the free rate limit, placeholders, a
        // branch with a slash in it and a read the admin list leaves
        // alone.
        for (line, class) in [
            ("api graphql -f query={viewer{login}}", Class::Read),
            ("api ./graphql -f query={viewer{login}}", Class::Read),
            ("api x/../graphql -f query=mutation{x}", Class::Write),
            ("api search/issues?q=x", Class::Search),
            ("api ./search//issues", Class::Search),
            ("api rate_limit", Class::Read),
            ("api repos/{owner}/{repo}/issues", Class::Read),
            ("api repos/o/r/branches/feat%2Fx", Class::Read),
            ("api repos/o/r/rulesets", Class::Read),
            ("api -X POST repos/o/r/issues -f title=t", Class::Write),
            ("api user", Class::Read),
        ] {
            let c = cls(line);
            assert_eq!(c.class, class, "{line:?}: {c:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        assert_eq!(
            cls("api ./rate_limit").api.expect("api").endpoint,
            "rate_limit"
        );
    }

    /// #3381 gh-identity: the normaliser decoded separators and not
    /// letters, so one escaped letter took an admin endpoint out of
    /// the admin check and took search and GraphQL out of their
    /// buckets with it. Structural words now read as themselves
    /// wherever one belongs, behind an Enterprise prefix included.
    #[test]
    fn a_structural_word_names_itself_in_every_spelling() {
        for line in [
            // The spellings the review proved, one escaped letter each.
            "api -X POST repos/o/r/%68ooks",
            "api -X POST repos/o/r/hook%73",
            "api -X POST %72epos/o/r/hooks",
            "api -X POST repos/o/r/%72ulesets",
            "api orgs/o/%68ooks",
            "api -X PUT repos/o/r/branches/main/%70rotection",
            "api api/%76%33/repos/o/r/hooks",
            // Double and triple encoding, and an escape whose digits
            // are escaped as well.
            "api -X POST repos/o/r/%2568ooks",
            "api -X POST repos/o/r/%252568ooks",
            "api -X POST repos/o/r/%25%36%38ooks",
            "api -X POST x/%252e%252e/repos/o/r/hooks",
            "api -X POST repos%252fo%252fr%252fhooks",
            // Case and every suffix shape, invalid escapes included.
            "api -X POST repos/o/r/HOOKS",
            "api -X POST Repos/O/R/Hooks.JSON",
            "api -X POST repos/o/r/hooks.json",
            "api -X POST repos/o/r/hooks;",
            "api -X POST repos/o/r/hooks.",
            "api -X POST repos/o/r/hooks;jsessionid=x",
            "api -X POST repos/o/r/hooks%3B",
            "api -X POST repos/o/r/hooks%00x",
            "api -X POST repos/o/r/hooks%20",
            "api -X POST repos/o/r/hooks%40x",
            // A judgment reads the path before the credential scrubber
            // can delete a segment for holding an `@`.
            "api -X POST repos/o/r/hooks@x",
            "api -X POST repos/o/r/hooks%zz",
            "api -X POST repos/o/r/hooks%2",
            "api -X POST repos/o/r/.hooks",
            // The rest of the admin shapes, and a dot or matrix segment
            // with a suffix on it.
            "api repos/o/r/actions.json/PERMISSIONS",
            "api orgs.json/o/hooks;",
            "api -X POST x/..;/repos/o/r/hooks",
            "api -X POST x/.../repos/o/r/hooks",
            "api -X POST x/%2e%2e%3b/repos/o/r/hooks",
            "api -X POST repos/o/r/;/hooks",
            "api -X POST repos%5co%5cr%5c%68ooks",
            "api -X PUT repos/o/r/collaborators%2Ejson/u",
            "api -X PUT repos/o/r/branches/feat/x/PROTECTION.json",
            "api -X PUT repos/o/r/branches/Main/%70rotection%3B",
            "api -X PATCH %72epos.json/O/R -f description=x",
            "api -X POST orgs/o/rulesets.json",
            "api -X POST repos/{owner}/{repo}/%68ooks",
            // Enterprise, in every shape the prefix takes.
            "api https://tenant.ghe.com/api/v3/repos/o/r/%68ooks",
            "api API/V3/repos/o/r/hooks",
            "api api.json/v3;/repos/o/r/hooks",
            "api api/repos/o/r/hooks",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?} must be refused: {c:?}");
            assert!(
                c.refusal
                    .as_deref()
                    .is_some_and(|r| r.contains("admin rights")),
                "{line:?}: {c:?}"
            );
        }
        // An allowlisted endpoint in front doesn't cover an escaped
        // admin endpoint behind it, and the escaped spelling of the
        // allowlisted call itself is the same call.
        let cfg = cfg_allow("PATCH repos/o/r fields=default_branch\nPOST repos/o/r/hooks\n");
        assert!(
            cls_allow(
                "api -X PATCH repos/o/r repos/o/r/%68ooks -f default_branch=main",
                &cfg
            )
            .refusal
            .is_some(),
            "an escaped admin endpoint behind an allowlisted one"
        );
        assert!(
            cls_allow("api -X POST repos/o/r/%68ooks.json", &cfg)
                .refusal
                .is_none(),
            "the allowlisted call, escaped and suffixed"
        );
        // Search prices the bucket GitHub limits hardest, a mutation
        // is a write and the rate limit is the free call, however each
        // one is spelled and whatever prefix stands in front of it.
        for line in [
            "api s%65arch/issues?q=x",
            "api SEARCH/issues",
            "api search.json/issues",
            "api search;/issues",
            "api search%2fissues",
            "api api/v3/search/issues",
            "api https://tenant.ghe.com/api/v3/search/issues?q=x",
            "api API/V3/SEARCH/issues",
            "api api.json/v3;/s%65arch/code",
            "api api/search/code",
        ] {
            let c = cls(line);
            assert_eq!((c.class, c.cost), (Class::Search, 1), "{line:?}: {c:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        for line in [
            "api -X GET graphq%6c -f query=mutation{x}",
            "api -X GET GRAPHQL -f query=mutation{x}",
            "api -X GET graphql.json -f query=mutation{x}",
            "api -X GET graphql; -f query=mutation{x}",
            "api -X GET api/graphql -f query=mutation{x}",
            "api -X GET api/v3/graphql -f query=mutation{x}",
            "api -X GET https://tenant.ghe.com/api/graphql -f query=mutation{x}",
            "api -X GET https://tenant.ghe.com/api/v3/GRAPHQL.json -f query=mutation{x}",
        ] {
            assert_eq!(cls(line).class, Class::Write, "{line:?}");
        }
        for line in [
            "api graphql -f query={viewer{login}}",
            "api api/graphql -f query={viewer{login}}",
            "api https://tenant.ghe.com/api/graphql -f query={viewer{login}}",
        ] {
            let c = cls(line);
            assert_eq!(c.class, Class::Read, "{line:?}: {c:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        for line in [
            "api rate%5Flimit",
            "api RATE_LIMIT",
            "api rate_limit.json",
            "api rate_limit.",
            "api api/v3/rate_limit",
            "api https://tenant.ghe.com/api/v3/rate_limit",
        ] {
            let c = cls(line);
            assert_eq!(c.class, Class::Read, "{line:?}: {c:?}");
            assert!(
                c.reason.contains("free on the primary limit"),
                "{line:?}: {}",
                c.reason
            );
        }
    }

    /// The other side of that rule: data keeps its spelling, so a
    /// label, a file, a branch or a repository that happens to carry a
    /// structural word, a dot, a capital or an escape stays an
    /// ordinary call.
    #[test]
    fn endpoint_data_keeps_its_own_spelling() {
        for (raw, want) in [
            ("repos/o/r/labels/a%20b", "repos/o/r/labels/a%20b"),
            (
                "repos/o/r/contents/a%20b%2Bc",
                "repos/o/r/contents/a%20b%2Bc",
            ),
            ("repos/o/r/contents/%zz%2", "repos/o/r/contents/%zz%2"),
            ("repos/{owner}/{repo}/issues", "repos/{owner}/{repo}/issues"),
            (
                "repos/O/R.json/branches/Main",
                "repos/O/R.json/branches/Main",
            ),
            ("repos/o/r/labels/%C3%A9", "repos/o/r/labels/%C3%A9"),
        ] {
            assert_eq!(normalize_endpoint(raw), want, "{raw:?}");
        }
        for (line, class) in [
            ("api repos/o/r/labels/hooks", Class::Read),
            ("api repos/o/r/labels/%68ooks", Class::Read),
            ("api repos/o/r/labels/hooks.json", Class::Read),
            ("api repos/o/r/labels/a%20b", Class::Read),
            ("api repos/o/r/contents/docs/hooks.json", Class::Read),
            ("api repos/o/r/contents/a%20b", Class::Read),
            ("api repos/o/r/branches/feat%2Fx", Class::Read),
            ("api repos/o/r/branches/feat%252Fx", Class::Read),
            ("api repos/o/r/branches/Main", Class::Read),
            ("api repos/o/r/branches/protection", Class::Read),
            ("api repos/o/r/branches/hooks.json", Class::Read),
            ("api repos/o/hooks", Class::Read),
            ("api repos/o/r.json/issues", Class::Read),
            ("api repos/{owner}/{repo}/issues", Class::Read),
            ("api repos/o/r/rulesets.json", Class::Read),
            ("api repos/o/r/collaborators", Class::Read),
            ("api orgs/acme/members", Class::Read),
            ("api user", Class::Read),
            ("api -X POST repos/o/r/issues -f title=t", Class::Write),
            ("api -X DELETE repos/o/r/collaborators/me", Class::Write),
            // Renaming a branch whose name holds `protection` still
            // isn't a change to protection, however it's spelled.
            (
                "api -X POST repos/o/r/branches/feat/protection/RENAME.json -f new_name=x",
                Class::Write,
            ),
        ] {
            let c = cls(line);
            assert_eq!(c.class, class, "{line:?}: {c:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
    }

    /// #3381 gh-identity: the tree modelled the newer commands while
    /// their costs didn't follow, so ordinary reads charged the
    /// smallest bucket and a `-L 1000` bought one token.
    #[test]
    fn the_newer_reads_carry_their_own_costs() {
        for (line, class, cost) in [
            ("discussion list", Class::Read, 1),
            ("discussion list -L 1000", Class::Read, 10),
            ("discussion ls --limit=250", Class::Read, 3),
            ("discussion view 1", Class::Read, 1),
            ("discussion view 1 --comments", Class::Read, 1),
            ("skill search x", Class::Search, 1),
            ("skill search x -L 1000", Class::Search, 10),
            ("skill search x -L=200", Class::Search, 2),
            (
                "skill preview o/r packages/agent-skills/x@v1",
                Class::Read,
                1,
            ),
            ("skill list", Class::Read, 1),
            ("skills list -L 200", Class::Read, 2),
            ("repo read-file README.md", Class::Read, 1),
            ("repo read-dir docs", Class::Read, 1),
            // The neighbouring read paths that never priced `-L`, and a
            // listing whose children don't read.
            ("repo autolink list -L 1000", Class::Read, 10),
            ("repo deploy-key list -L 200", Class::Read, 2),
            ("codespace logs -c name", Class::Read, 1),
            ("codespace ports", Class::Read, 1),
            ("codespace ports forward 8080", Class::Write, 1),
            ("codespace ports visibility 8080:private", Class::Write, 1),
            // Their writes stay writes.
            ("discussion create -t t -b b", Class::Write, 1),
            ("discussion edit 1 -b b", Class::Write, 1),
            ("discussion comment 1 -b b", Class::Write, 1),
            ("skill install o/r", Class::Write, 1),
            ("skill publish", Class::Write, 1),
            ("skill update", Class::Write, 1),
            ("repo edit -d x", Class::Write, 1),
        ] {
            let c = cls(line);
            assert_eq!((c.class, c.cost), (class, cost), "{line:?}: {c:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        // Pricing a read doesn't model a family's body flags, so its
        // writes keep the opaque treatment the guard gave them.
        for line in ["discussion create -t t -b b", "skill publish ."] {
            assert!(is_unknown_command(&cls(line)), "{line:?}");
        }
    }

    /// Every api positional is an endpoint, since gh rejecting a second
    /// one is a habit nobody here has confirmed.
    #[test]
    fn every_api_positional_counts() {
        let argv = |args: &[&str]| {
            classify(
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
                &Config::default(),
            )
        };
        for args in [
            &["api", "", "repos/o/r/hooks"][..],
            &["api", "user", "repos/o/r/hooks"],
            &["api", "-X", "POST", "", "x/../repos/o/r/hooks"],
            &["api", "repos/o/r", "./repos/o/r/hooks"],
        ] {
            assert!(argv(args).refusal.is_some(), "{args:?} must be refused");
        }
        // The shown endpoint is the reading that was priced; an empty word names none.
        assert_eq!(argv(&["api", "", "repos/o/r"]).command, "api GET repos/o/r");
        assert_eq!(
            argv(&["api", "user", "search/issues"]).command,
            "api GET search/issues"
        );
        assert_eq!(
            argv(&["api", "", "graphql", "-f", "query=mutation{x}"]).class,
            Class::Write
        );
        assert_eq!(argv(&["api", "user", "search/issues"]).class, Class::Search);
        // A rate limit beside anything else isn't the free call.
        assert!(!argv(&["api", "rate_limit", "user"])
            .reason
            .contains("free on the primary limit"));
        assert!(argv(&["api", "", "repos/o/r"]).refusal.is_none());
    }

    /// A benign GraphQL query used to reprice whatever stood beside it, because the
    /// classifier asked whether any endpoint was GraphQL before it looked at the method
    /// or the search API. Every method and endpoint on the line is one reading of the one
    /// call gh will make, and the price is the most conservative of them, so no neighbour
    /// can downgrade another in either order.
    #[test]
    fn api_pricing_takes_the_most_conservative_reading() {
        let q = "-f query=query{x}";
        for (line, class, cost) in [
            // Benign single calls keep their old price exactly.
            ("api user".into(), Class::Read, 1),
            (format!("api graphql {q}"), Class::Read, 1),
            ("api search/issues?q=x".into(), Class::Search, 1),
            ("api rate_limit".into(), Class::Read, 1),
            ("api -X DELETE repos/o/r/issues/1".into(), Class::Write, 1),
            ("api --paginate repos/o/r/issues".into(), Class::Read, 10),
            ("api -X HEAD repos/o/r".into(), Class::Read, 1),
            ("api some/endpoint/nobody/named".into(), Class::Read, 1),
            // The blocker, in both orders and with pagination: a paginated DELETE must
            // not fit the default read burst just because a query stands beside it.
            (
                format!("api -X DELETE repos/o/r/issues/1 graphql {q}"),
                Class::Write,
                1,
            ),
            (
                format!("api -X DELETE graphql repos/o/r/issues/1 {q}"),
                Class::Write,
                1,
            ),
            (
                format!("api --paginate -X DELETE repos/o/r/issues/1 graphql {q}"),
                Class::Write,
                10,
            ),
            (
                format!("api --slurp -X DELETE graphql repos/o/r/issues/1 {q}"),
                Class::Write,
                10,
            ),
            // Search keeps its bucket beside a query, and loses it only to a write.
            (
                format!("api -X GET search/issues graphql {q}"),
                Class::Search,
                1,
            ),
            (
                format!("api -X GET graphql search/issues {q}"),
                Class::Search,
                1,
            ),
            (
                format!("api --paginate -X GET user search/issues {q}"),
                Class::Search,
                10,
            ),
            // Fields with no method make the REST reading a POST, so that reading writes
            // however benign the query beside it is.
            (format!("api user graphql {q}"), Class::Write, 1),
            (format!("api search/issues graphql {q}"), Class::Write, 1),
            ("api user search/issues -f q=x".into(), Class::Write, 1),
            ("api user --input -".into(), Class::Write, 1),
            // The free rate limit is free only alone, and a write beside it still writes.
            ("api rate_limit user".into(), Class::Read, 1),
            ("api rate_limit search/issues".into(), Class::Search, 1),
            (
                format!("api -X DELETE rate_limit graphql {q}"),
                Class::Write,
                1,
            ),
            ("api -X POST rate_limit".into(), Class::Write, 1),
            // A mutation, an uninspectable body and a missing query all outrank a read or
            // a search, wherever they stand.
            (
                "api -X GET user graphql -f query=mutation{x}".into(),
                Class::Write,
                1,
            ),
            (
                "api -X GET search/issues graphql -F query=@-".into(),
                Class::Write,
                1,
            ),
            ("api -X GET search/issues graphql".into(), Class::Write, 1),
            ("api -X GET user graphql -f query=".into(), Class::Write, 1),
            // An endpoint nobody named prices by its method, beside anything.
            (
                format!("api -X DELETE some/endpoint graphql {q}"),
                Class::Write,
                1,
            ),
            ("api some/endpoint search/code".into(), Class::Search, 1),
            ("api search".into(), Class::Search, 1),
            ("api -X POST search/issues".into(), Class::Write, 1),
            ("api -X TRACE user".into(), Class::Write, 1),
            // Canonical spellings answer as the calls they spell, neighbours included.
            (
                format!("api -X GET s%65arch/issues GRAPHQL.json {q}"),
                Class::Search,
                1,
            ),
            (
                format!("api -X GET api/v3/search/issues https://tenant.ghe.com/api/graphql {q}"),
                Class::Search,
                1,
            ),
            (
                format!("api -X DELETE x/../repos/o/r/issues/1 ./graphql {q}"),
                Class::Write,
                1,
            ),
            // What stands after `--` is an endpoint too, flag-shaped words included.
            ("api -X GET user -- search/issues".into(), Class::Search, 1),
            (
                "api -X GET search/issues -- graphql".into(),
                Class::Write,
                1,
            ),
            // Repeated methods: every occurrence is a reading, in either order.
            ("api -X DELETE -X GET user".into(), Class::Write, 1),
            ("api -X GET -X DELETE user".into(), Class::Write, 1),
            (
                "api --method=GET --method=DELETE user".into(),
                Class::Write,
                1,
            ),
            ("api -X GET -X HEAD user".into(), Class::Read, 1),
            ("api -X GET -X FLY user".into(), Class::Write, 1),
            ("api -X FLY -X GET user".into(), Class::Write, 1),
            (format!("api -X GET -X POST graphql {q}"), Class::Read, 1),
            (
                format!("api -X GET -X DELETE search/issues graphql {q}"),
                Class::Write,
                1,
            ),
            // The readings are alternatives for one call, not requests known to all run,
            // so the cost is the largest reading's rather than their sum. Pagination is
            // already inside each reading.
            ("api user repos/o/r".into(), Class::Read, 1),
            (
                "api -X DELETE user repos/o/r/issues/1".into(),
                Class::Write,
                1,
            ),
            (
                "api --paginate user repos/o/r/issues".into(),
                Class::Read,
                10,
            ),
            // No endpoint at all is not a read.
            ("api".into(), Class::Write, 1),
            ("api -X GET".into(), Class::Write, 1),
            ("api --paginate".into(), Class::Write, 10),
            ("api -f x=1".into(), Class::Write, 1),
            (format!("api {q}"), Class::Write, 1),
        ] {
            let c = cls(&line);
            assert_eq!((c.class, c.cost), (class, cost), "{line:?}: {c:?}");
        }
        // Every spelling of the method flag reaches the same readings.
        for method in [
            "-X DELETE",
            "-XDELETE",
            "-X=DELETE",
            "--method DELETE",
            "--method=delete",
            "-iXDELETE",
        ] {
            let line = format!("api {method} repos/o/r/issues/1 graphql {q}");
            assert_eq!(cls(&line).class, Class::Write, "{line:?}");
        }
        // An admin endpoint beside a query still refuses, and a paginated write stays
        // above the default write burst rather than fitting the read one.
        let c = cls(&format!("api -X GET repos/o/r/hooks graphql {q}"));
        assert!(c.refusal.is_some(), "{c:?}");
        let c = cls(&format!(
            "api --paginate -X DELETE repos/o/r/issues/1 graphql {q}"
        ));
        assert_eq!(c.class, Class::Write);
        assert!(f64::from(c.cost) > Config::default().write.burst, "{c:?}");
        // An empty or root-only word names no endpoint, alone or beside a real one.
        let argv = |args: &[&str]| {
            classify(
                &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
                &Config::default(),
            )
        };
        for args in [
            &["api", ""][..],
            &["api", "./"],
            &["api", ".."],
            &["api", "-X", "GET", ""],
        ] {
            assert_eq!(argv(args).class, Class::Write, "{args:?}");
        }
        assert_eq!(argv(&["api", "", "user"]).class, Class::Read);
        assert!(cls("api rate_limit")
            .reason
            .contains("free on the primary limit"));
        assert!(!cls("api -X HEAD rate_limit")
            .reason
            .contains("free on the primary limit"));
    }

    fn cfg_allow(text: &str) -> Config {
        Config {
            admin_allow_entries: crate::admin_allow::parse_contents(text, "test-allow").unwrap(),
            admin_allow_path: Some(std::path::PathBuf::from("test-allow")),
            ..Config::default()
        }
    }

    fn cls_allow(line: &str, cfg: &Config) -> Classification {
        let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        classify(&args, cfg)
    }

    /// #1476 gh-paced-admin-allowlist: an exact allowlist entry admits only its own
    /// method, path and (for `fields=`) body fields; everything else stays refused.
    #[test]
    fn admin_allowlist_admits_only_exact_matches() {
        let cfg = cfg_allow(
            "PATCH repos/OWNER/REPO fields=default_branch,allow_merge_commit\n\
             POST repos/OWNER/REPO/rulesets\n\
             PUT repos/OWNER/REPO/rulesets/{id}\n\
             DELETE repos/OWNER/REPO/rulesets/{id}\n",
        );
        // Allowed PATCH with allowed fields passes and is marked.
        let c = cls_allow("api -X PATCH repos/OWNER/REPO -f default_branch=main", &cfg);
        assert!(c.refusal.is_none(), "{c:?}");
        let allowed = c.admin_allow.expect("allowlisted call is marked");
        assert_eq!(allowed.method, "PATCH");
        assert_eq!(allowed.fields, ["default_branch"]);
        let c = cls_allow(
            "api -X PATCH repos/OWNER/REPO -F allow_merge_commit=true -f default_branch=dev",
            &cfg,
        );
        assert!(c.refusal.is_none(), "{c:?}");
        // The same PATCH with an extra field is refused, naming the field.
        let c = cls_allow(
            "api -X PATCH repos/OWNER/REPO -f default_branch=main -f description=x",
            &cfg,
        );
        let refusal = c.refusal.expect("extra field must be refused");
        assert!(refusal.contains("description"), "{refusal}");
        assert!(refusal.contains("GH_PACED_ALLOW_ADMIN_API=1"), "{refusal}");
        assert!(c.admin_allow.is_none());
        // Non-listed admin paths stay refused (the mutant-sensitive cases).
        for line in [
            "api -X DELETE repos/OWNER/REPO",
            "api -X PUT repos/OWNER/REPO/branches/main/protection --input p.json",
            "api -X PATCH repos/OWNER/OTHER -f default_branch=main",
            "api -X POST repos/OWNER/REPO/rulesets/9 -f name=x",
            "api -X GET repos/OWNER/REPO/rulesets/9",
        ] {
            // GET rulesets/9 is a read, not admin-only: it must not be refused at all.
            if line.starts_with("api -X GET") {
                assert!(cls_allow(line, &cfg).refusal.is_none(), "{line:?}");
                continue;
            }
            let c = cls_allow(line, &cfg);
            assert!(c.refusal.is_some(), "{line:?} must stay refused: {c:?}");
            assert!(c.admin_allow.is_none(), "{line:?}");
        }
        // Ruleset id placeholder: exact id passes, missing/extra segments refuse.
        assert!(cls_allow(
            "api -X PUT repos/OWNER/REPO/rulesets/42 --input r.json",
            &cfg
        )
        .refusal
        .is_none());
        assert!(
            cls_allow("api -X DELETE repos/OWNER/REPO/rulesets/42", &cfg)
                .refusal
                .is_none()
        );
        assert!(cls_allow("api -X PUT repos/OWNER/REPO/rulesets", &cfg)
            .refusal
            .is_some());
        assert!(
            cls_allow("api -X PUT repos/OWNER/REPO/rulesets/42/extra", &cfg)
                .refusal
                .is_some()
        );
        // A load error refuses even a listed call.
        let bad = Config {
            admin_allow_error: Some("test load error".into()),
            ..cfg_allow("PATCH repos/OWNER/REPO fields=default_branch\n")
        };
        assert!(
            cls_allow("api -X PATCH repos/OWNER/REPO -f default_branch=main", &bad)
                .refusal
                .is_some()
        );
        // The boolean override is unchanged: it admits without any allowlist.
        let over = Config {
            allow_admin_api: true,
            ..Config::default()
        };
        let c = cls_allow("api -X PATCH repos/OWNER/REPO -f anything=1", &over);
        assert!(c.refusal.is_none());
        assert!(c.admin_allow.is_none());
        // One normaliser on both sides: a cleaned spelling of a listed
        // call matches it exactly, and a listed call in first place
        // doesn't cover an admin endpoint standing behind it.
        for line in [
            "api -X PATCH ./repos/OWNER/REPO -f default_branch=main",
            "api -X PATCH x/%2e%2e/repos/OWNER/REPO -f default_branch=main",
            "api -X PUT repos/OWNER/REPO//rulesets/42 --input r.json",
        ] {
            assert!(cls_allow(line, &cfg).refusal.is_none(), "{line:?}");
        }
        let c = cls_allow(
            "api -X PATCH repos/OWNER/REPO repos/OWNER/REPO/hooks -f default_branch=main",
            &cfg,
        );
        assert!(c.refusal.is_some(), "{c:?}");
        assert!(c.admin_allow.is_none(), "{c:?}");
    }

    /// The branch-rename exemption ignored the method, so any write ending in `rename`
    /// walked past the protection check. A rename is the one POST GitHub documents there;
    /// the neighbouring exemptions answer for their methods the same way, and every
    /// method and endpoint on the line meets the allowlist on its own.
    #[test]
    fn admin_exemptions_respect_the_method() {
        // The rename itself still runs, spelled out or implied by its fields, with a
        // branch called `protection` and with slashes in the name alike.
        for line in [
            "api -X POST repos/o/r/branches/protection/rename -f new_name=x",
            "api repos/o/r/branches/protection/rename -f new_name=x",
            "api -X POST repos/o/r/branches/rel/protection/x/rename -f new_name=y",
            "api -X POST repos/o/r/branches/main/rename -f new_name=x",
            // The reads and the self-removal the check has always left alone.
            "api repos/o/r/branches/main/protection",
            "api repos/o/r/rulesets",
            "api repos/o/r/collaborators",
            "api -X DELETE repos/o/r/collaborators/me",
            "api repos/o/r",
            "api orgs/acme",
        ] {
            assert!(cls(line).refusal.is_none(), "{line:?}: {:?}", cls(line));
        }
        for line in [
            "api -X PUT repos/o/r/branches/main/protection/rename",
            "api -X PATCH repos/o/r/branches/main/protection/rename",
            "api -X DELETE repos/o/r/branches/main/protection/rename",
            "api -X TRACE repos/o/r/branches/main/protection/rename",
            "api -X FLY repos/o/r/branches/main/protection/rename",
            "api -X PUT repos/o/r/branches/rel/protection/x/rename",
            "api --paginate -X DELETE repos/o/r/branches/main/protection/rename",
            "api -X DELETE repos/o/r/branches/main/protection/rename -f new_name=x",
            // A write on the repository itself is its settings whatever the method is
            // called, as the organization beside it already answered.
            "api -X POST repos/o/r",
            "api -X PUT repos/o/r",
            "api -X TRACE repos/o/r",
            "api -X FLY repos/o/r",
            "api repos/o/r -f description=x",
            "api -X PUT orgs/acme",
            "api -X PUT repos/o/r/collaborators/u",
            "api -X POST repos/o/r/rulesets -f name=x",
            "api repos/o/r/hooks",
            "api -X DELETE repos/o/r/hooks/1",
        ] {
            assert!(cls(line).refusal.is_some(), "{line:?}: {:?}", cls(line));
        }
        // Every reading meets the allowlist: an entry for the GET doesn't cover the
        // DELETE standing beside it, in either order, and pagination doesn't widen an
        // entry — it only prices the call the entry already admits.
        let cfg = cfg_allow("GET repos/o/r/hooks\nPATCH repos/o/r fields=default_branch\n");
        for line in [
            "api -X GET -X DELETE repos/o/r/hooks",
            "api -X DELETE -X GET repos/o/r/hooks",
            "api -X GET repos/o/r/hooks repos/o/r/hooks/1",
        ] {
            let c = cls_allow(line, &cfg);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert!(c.admin_allow.is_none(), "{line:?}");
        }
        let c = cls_allow("api -X GET repos/o/r/hooks", &cfg);
        assert!(c.refusal.is_none(), "{c:?}");
        let c = cls_allow(
            "api --paginate -X PATCH repos/o/r -f default_branch=main",
            &cfg,
        );
        assert!(c.refusal.is_none(), "{c:?}");
        assert_eq!((c.class, c.cost), (Class::Write, 10));
        // A second `--input` doesn't hide the first one's fields from a restricted entry.
        let c = cls_allow(
            "api -X PATCH repos/o/r --input - --input missing.json",
            &cfg,
        );
        assert!(c.refusal.is_some(), "{c:?}");
    }

    /// The tree comes from gh's own reference, and it has no `repo deploy-key view`:
    /// deploy keys list, add and delete, while autolinks also view. Pricing a word the
    /// reference doesn't name as a read would invent a command, so it stays opaque.
    #[test]
    fn deploy_keys_have_no_view_to_price() {
        let c = cls("repo deploy-key view 1");
        assert_eq!((c.class, c.cost), (Class::Write, 1), "{c:?}");
        assert!(c.opaque, "{c:?}");
        for (line, class, cost) in [
            ("repo deploy-key list", Class::Read, 1),
            ("repo deploy-key list -L 200", Class::Read, 2),
            ("repo deploy-key add key.pub", Class::Write, 1),
            ("repo deploy-key delete 1", Class::Write, 1),
            ("repo autolink list", Class::Read, 1),
            ("repo autolink view 1", Class::Read, 1),
            ("repo autolink create", Class::Write, 1),
            ("repo autolink delete 1", Class::Write, 1),
            ("repo gitignore view Rust", Class::Read, 1),
            ("repo license view mit -L 200", Class::Read, 2),
        ] {
            let c = cls(line);
            assert_eq!((c.class, c.cost), (class, cost), "{line:?}: {c:?}");
            assert!(!c.opaque, "{line:?}");
        }
    }

    fn cls_argv(args: &[&str]) -> Classification {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        classify(&args, &Config::default())
    }

    /// Cobra skips the empty token and `-`, and it knows `--version`
    /// as a boolean only at the root. Reading any of them the other
    /// way walked to a different command than gh would run, so the
    /// credential read, the completion callbacks and the tenant URL
    /// all went unjudged.
    #[test]
    fn an_empty_dash_or_version_in_the_lead_refuses() {
        for args in [
            &["", "config", "get", "oauth_token"][..],
            &["pr", "", "view", "https://tenant.ghe.com/o/r/pull/1"][..],
            &["", "__complete"][..],
            &["auth", "", "git-credential", "get"][..],
            &["search", "", "issues", "x"][..],
            &["pr", "-"][..],
            &[""][..],
            &["-"][..],
            &["environment", "", "x"][..],
            &["codespace", "ports", "", "forward", "1:2"][..],
            &["codespace", "ports", "-", "forward"][..],
            &["--help", "pr", "--version", "view"][..],
            &[
                "skill",
                "--version",
                "list",
                "install",
                "tenant.ghe.com/o/r",
            ][..],
            &["repo", "autolink", "--version", "create"][..],
            &["pr", "--version", "view"][..],
            &["environment", "--version"][..],
        ] {
            let c = cls_argv(args);
            assert!(c.refusal.is_some(), "{args:?}: {c:?}");
            assert_ne!(c.class, Class::Local, "{args:?}");
        }
        // An `=` flag is stripped without consuming the next word, so
        // the walk stays aligned and only an unparsable value refuses,
        // without the value standing in the refusal.
        assert!(cls("pr --version=false view 1").refusal.is_none());
        let c = cls("pr --version=CANARY-X view 1");
        assert!(c.refusal.is_some(), "{c:?}");
        assert!(!format!("{c:?}").contains("CANARY-X"), "{c:?}");
        // Nothing after a leaf reaches the walk, and a `-` the walk
        // took as a `--repo` value was consumed as one.
        for args in [
            &["issue", "create", "--body", "-"][..],
            &["issue", "create", "--body-file", "-"][..],
            &["gist", "create", "-"][..],
            &["api", "--input", "-", "repos/o/r/issues"][..],
            &["pr", "view", "-"][..],
            &["search", "issues", ""][..],
            &["codespace", "ports", "--", "-"][..],
            &["--repo", "-", "pr", "view", "1"][..],
            &["--repo", "", "pr", "view", "1"][..],
            &["skill", "list", "--version", "1.2"][..],
            &["--version"][..],
            &["--repo", "o/r", "--version"][..],
        ] {
            let c = cls_argv(args);
            assert!(c.refusal.is_none(), "{args:?}: {c:?}");
        }
        assert_eq!(class_of("--version"), Class::Local);
    }

    /// `codespace ports` is the one runnable group, so a flag there
    /// may belong to `ports` itself or hide the subcommand cobra
    /// would find after stripping it. Cobra's own model decides.
    #[test]
    fn a_flag_on_the_runnable_group_that_hides_a_child_refuses() {
        for line in [
            "codespace ports --bogus=x forward",
            "codespace ports --bogus forward",
            "codespace ports -z=x visibility",
            "codespace ports -z visibility",
            "codespace ports -c name forward 1:2",
            "codespace ports -cname forward 8080",
            "codespace ports --codespace=name forward",
            "codespace ports --codespace name visibility 8080:private",
            // No child in reach, so the unknown-flag refusal below the
            // command is the one that catches these.
            "codespace ports --bogus=x",
            "codespace ports --bogus=x 8080",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
        }
        // The first kind never found the command cobra would run.
        assert!(cls("codespace ports --bogus=x forward").opaque);
        for line in [
            "codespace ports",
            "codespace ports 8080",
            "codespace ports -c name",
            // A codespace actually named `forward` is a value, not
            // the subcommand.
            "codespace ports -c forward",
            "codespace ports --codespace=name",
            "codespace ports --codespace forward",
            "codespace ports -- forward",
            "codespace ports forward 1:2",
            // The remedy the guide names for the refused `-c` lines
            // above: the child first, then its flag.
            "codespace ports forward -c name 8080",
            "codespace ports visibility --codespace=name 8080:private",
            "codespace ports visibility 8080:private",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
            assert!(!c.opaque, "{line:?}: {c:?}");
        }
    }

    /// A flag no table knows may take the next word, so nothing after
    /// it has a settled alignment to judge. The refusal lives in the
    /// classifier, so local calls and `classify --json` answer the
    /// same way a paced call does.
    #[test]
    fn an_unknown_flag_on_a_modelled_command_refuses() {
        for line in [
            "pr view --newflag --json https://tenant.ghe.com/o/r/pull/1",
            "pr view -z --json https://tenant.ghe.com/o/r/pull/1",
            "pr view --newflag=tenant.ghe.com",
            "pr view -wz",
            "search issues --newflag x",
            "config list --bogus",
            "config clear-cache --bogus",
            // The exact parser, not the guard's tables: `-a` is a
            // boolean here and can't swallow what follows it.
            "auth status -a --bogus",
            "auth token --no-refresh --bogus",
            "completion bash --bogus",
            "alias list --bogus",
            "help pr view --bogus",
            "pr view --help --bogus",
            "browse --bogus",
            "credits --bogus",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert_ne!(c.class, Class::Local, "{line:?}");
        }
        // The name stands in the refusal and the value never does.
        for (line, named) in [
            ("pr view --newflag=CANARY-X 1", "--newflag"),
            ("pr view -zCANARY-X 1", "-z"),
            ("config list --bogus=CANARY-X", "--bogus"),
        ] {
            let c = cls(line);
            let why = c.refusal.as_deref().unwrap_or_default();
            assert!(why.contains(named), "{line:?}: {why}");
            assert!(!format!("{c:?}").contains("CANARY-X"), "{line:?}: {c:?}");
        }
        for line in [
            "pr view --json title 1",
            // Text stays text, whichever flag it stands behind.
            "issue create --body --bogus",
            "issue create --title --newflag",
            "auth status --template --bogus",
            // After a real `--` these are arguments, not flags.
            "search issues -- --bogus",
            "codespace ssh -- -L 8080:localhost:8080",
            "repo clone o/r -- --depth 1",
            // Documented names the guard's tables don't carry, read by
            // the exact parsers instead.
            "config list --host github.com",
            "auth status --active --show-token",
            "auth token --no-refresh",
            // An opaque line's arguments belong to another program.
            "publish --bogus",
            "extension exec x --bogus",
            "copilot --bogus",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        // `gh api` keeps its own exact reading: the call stays
        // unparsed here and the wrapper refuses it there.
        assert_eq!(cls("api --bogus repos/o/r").command, "api <unparsed>");
    }

    /// The command field reaches the audit, the state file, a cooldown
    /// and the drainer's own command line, so it's cleaned at its
    /// source rather than at one of those sinks.
    #[test]
    fn the_command_carries_no_credential() {
        for line in [
            "api ssh://user:PLANTED@tenant/repos/o/r",
            "api https:user:PLANTED@tenant/repos/o/r",
            "api //user:PLANTED@tenant/repos/o/r",
            "api ftp://user:PLANTED@tenant/repos/o/r",
            "api user:PLANTED@tenant/repos/o/r",
            "api -X PLANTED repos/o/r",
            "api -X PLANTED graphql -f query=query{viewer{login}}",
            "run watch 99 --interval PLANTED",
        ] {
            let c = cls(line);
            assert!(!format!("{c:?}").contains("PLANTED"), "{line:?}: {c:?}");
        }
        for line in [
            "api ssh://user:PLANTED@tenant/repos/o/r",
            "api https:user:PLANTED@tenant/repos/o/r",
            "api //user:PLANTED@tenant/repos/o/r",
        ] {
            assert_eq!(
                cls(line).api.expect("api").endpoint,
                "repos/o/r",
                "{line:?}"
            );
        }
        // A half-spelled admin endpoint reaches `admin_only` in the
        // shape it recognises, which it didn't before.
        for line in [
            "api //api.github.com/repos/o/r/hooks",
            "api https:api.github.com/repos/o/r/hooks",
            "api ssh://api.github.com/repos/o/r/hooks",
        ] {
            assert!(cls(line).refusal.is_some(), "{line:?}");
        }
        let c = cls("api -X PLANTED graphql -f query=query{viewer{login}}");
        assert_eq!(c.class, Class::Write);
        assert_eq!(c.api.expect("api").method, "<method>");
        assert_eq!(
            cls("api -X post repos/o/r").api.expect("api").method,
            "POST"
        );
        // A word standing where a command belongs keeps only a
        // command's shape, in every field at once.
        for args in [
            &["user:PLANTED@tenant.ghe.com/o/r"][..],
            &["issue", "user:PLANTED@tenant"][..],
            &["PLANTED=1"][..],
        ] {
            let c = cls_argv(args);
            assert!(!format!("{c:?}").contains("PLANTED"), "{args:?}: {c:?}");
        }
        assert_eq!(cls_argv(&["user:PLANTED@tenant/o/r"]).command, "<command>");
        assert_eq!(cls_argv(&["user:PLANTED@tenant/o/r"]).family, "<command>");
        assert_eq!(
            cls_argv(&["issue", "user:PLANTED@tenant"]).command,
            "issue <command>"
        );
        // Ordinary names are unchanged.
        for (line, command) in [
            ("my-ext x", "my-ext"),
            ("my_ext x", "my_ext"),
            ("a.b x", "a.b"),
            ("issue publish x", "issue publish"),
        ] {
            assert_eq!(cls(line).command, command, "{line:?}");
        }
    }

    /// Every value occurrence reports where it stands, so a caller can
    /// take an empty one out of the line instead of leaving it in last
    /// place where pflag keeps it.
    #[test]
    fn parsed_flags_report_value_spans() {
        let auth = |args: &[&str], sub: &str| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            parse_auth(&args, sub).expect("exact").1
        };
        // A bundled boolean prefix stays behind as its own token.
        let p = auth(&["auth", "status", "-ah="], "status");
        assert_eq!(
            p.value_spans("hostname"),
            [(0, 1, String::new(), Some("-a".into()))]
        );
        assert_eq!(p.bool_of("active"), Some(true));
        let p = auth(&["auth", "status", "-ath", ""], "status");
        assert_eq!(
            p.value_spans("hostname"),
            [(0, 2, String::new(), Some("-at".into()))]
        );
        for args in [
            &["auth", "status", "--hostname", ""][..],
            &["auth", "status", "-h", ""][..],
        ] {
            assert_eq!(
                auth(args, "status").value_spans("hostname"),
                [(0, 2, String::new(), None)],
                "{args:?}"
            );
        }
        for args in [
            &["auth", "status", "--hostname=github.com"][..],
            &["auth", "status", "-hgithub.com"][..],
            &["auth", "status", "-h=github.com"][..],
        ] {
            assert_eq!(
                auth(args, "status").value_spans("hostname"),
                [(0, 1, "github.com".into(), None)],
                "{args:?}"
            );
        }
        // The review's line: the empty occurrence is the last one, and
        // it has a span of its own.
        let p = auth(&["auth", "token", "--user=acct", "--user="], "token");
        assert_eq!(
            p.value_spans("user"),
            [(0, 1, "acct".into(), None), (1, 2, String::new(), None)]
        );
        assert_eq!(
            auth(&["auth", "token", "-u", ""], "token").value_spans("user"),
            [(0, 2, String::new(), None)]
        );
        // Text stays text, and a trailing `--` bounds where pins go.
        let p = auth(&["auth", "status", "--template", "--hostname="], "status");
        assert!(p.value_spans("hostname").is_empty());
        assert_eq!(
            p.value_spans("template"),
            [(0, 2, "--hostname=".into(), None)]
        );
        let p = auth(&["auth", "status", "--hostname=", "--"], "status");
        assert_eq!(p.flags_end, 1);
        assert_eq!(p.value_spans("hostname"), [(0, 1, String::new(), None)]);
    }
    /// An endpoint's query is part of the call: a mutation there
    /// prices as a write beside a benign field, `private=true` there
    /// answers to an admin entry's `fields=`, and an override or a
    /// preview name nobody can read refuses the line.
    #[test]
    fn an_endpoint_query_answers_for_pricing_and_admin_fields() {
        for args in [
            &[
                "api",
                "-X",
                "GET",
                "graphql?query=mutation{x}",
                "-f",
                "query=query{x}",
            ][..],
            &["api", "-X", "GET", "graphql?query=mutation%7Bx%7D"][..],
            &["api", "graphql?x=1;query=mutation{x}"][..],
            &["api", "graphql#query=mutation{x}"][..],
            &[
                "api",
                "-X",
                "GET",
                "https://api.github.com/graphql?query=mutation{x}",
            ][..],
            &[
                "api",
                "-X",
                "GET",
                "graphql",
                "repos/o/r?query=mutation{x}",
                "-f",
                "query=query{x}",
            ][..],
            &["api", "-X", "GET", "graphql?query="][..],
            &["api", "-X", "GET", "graphql?query[x]=mutation{x}"][..],
        ] {
            let c = cls_argv(args);
            assert_eq!(c.class, Class::Write, "{args:?}: {c:?}");
        }
        // A query in the URL alone is a document too, so the read gh
        // would make isn't charged as a write for want of a field.
        let c = cls_argv(&["api", "-X", "GET", "graphql?query=query{x}"]);
        assert_eq!((c.class, c.cost), (Class::Read, 1), "{c:?}");
        let cfg = cfg_allow("PATCH repos/o/r fields=default_branch\n");
        for line in [
            "api -X PATCH repos/o/r?private=true -f default_branch=main",
            "api -X PATCH repos/o/r?private%3Dtrue -f default_branch=main",
            "api -X PATCH repos/o/r?x=1;private=true -f default_branch=main",
            "api -X PATCH repos/o/r#private=true -f default_branch=main",
            "api -X PATCH repos/o/r?nested[private]=true -f default_branch=main",
        ] {
            let c = cls_allow(line, &cfg);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert!(c.admin_allow.is_none(), "{line:?}");
        }
        // The query answers per reading: a parameter on the ordinary
        // endpoint beside it doesn't sink the admitted one.
        let c = cls_allow(
            "api -X PATCH repos/o/r user?private=true -f default_branch=main",
            &cfg,
        );
        assert!(c.refusal.is_none(), "{c:?}");
        // Method overrides refuse as spellings, wherever they stand
        // on the line, and a rename doesn't keep its exemption
        // beside one.
        for args in [
            &[
                "api",
                "graphql",
                "-f",
                "query=query{x}",
                "-H",
                "X-HTTP-Method-Override: DELETE",
            ][..],
            &[
                "api",
                "graphql",
                "-f",
                "query=query{x}",
                "-H",
                "x-http-method: DELETE",
            ][..],
            &[
                "api",
                "graphql",
                "-f",
                "query=query{x}",
                "-f",
                "_method=DELETE",
            ][..],
            &["api", "graphql?_method=DELETE", "-f", "query=query{x}"][..],
            &[
                "api",
                "-X",
                "POST",
                "repos/o/r/branches/protection/rename?_method=DELETE",
                "-f",
                "new_name=x",
            ][..],
            &["api", "user", "--preview", "inertia\r\nAuthorization: x"][..],
            &["api", "user", "--preview="][..],
            &["api", "user", "--preview", "a b"][..],
            &["api", "user", "--preview", "token"][..],
            &["api", "user", "-p", "a b"][..],
            &["api", "user", "-pSYNTHSECRET\\nX: y"][..],
        ] {
            let c = cls_argv(args);
            assert!(c.refusal.is_some(), "{args:?}: {c:?}");
            assert!(c.admin_allow.is_none(), "{args:?}");
        }
        for args in [
            &["api", "user", "--preview", "inertia"][..],
            &["api", "user", "--preview=inertia-preview,nebula"][..],
            &["api", "user", "-H", "Accept: application/vnd.github+json"][..],
            &["api", "-X", "DELETE", "repos/o/r/collaborators/me"][..],
        ] {
            assert!(cls_argv(args).refusal.is_none(), "{args:?}");
        }
        // An override with nothing where its value belongs asks for
        // nothing, in a header as in a field: the header spelling
        // refused while `_method=` ran. A quoted empty string, a
        // comment and a stale method all hold something, so the
        // direct routes keep refusing at the same line.
        for header in [
            "X-HTTP-Method-Override:",
            "X-HTTP-Method-Override: ",
            "x-http-method-override:\t",
            "X-Method-Override:",
            "X-HTTP-Method:",
            "X-HTTP-Method-Override=",
            "Method: DELETE",
        ] {
            assert!(
                cls_argv(&["api", "user", "-H", header]).refusal.is_none(),
                "{header:?}"
            );
        }
        for header in [
            "X-HTTP-Method-Override: DELETE",
            "X-HTTP-Method-Override: expired DELETE",
            "X-HTTP-Method-Override: \"\"",
            "X-HTTP-Method-Override: # DELETE",
            "X-HTTP-Method-Override=DELETE",
            "X-HTTP-Method-Override DELETE",
        ] {
            assert!(
                cls_argv(&["api", "user", "-H", header]).refusal.is_some(),
                "{header:?}"
            );
        }
        for args in [
            &["api", "user", "-f", "_method=expired DELETE"][..],
            &["api", "user", "-F", "_method=expired DELETE"][..],
            &["api", "-X", "GET", "user?_method=expired%20DELETE"][..],
        ] {
            assert!(cls_argv(args).refusal.is_some(), "{args:?}");
        }
        // The collaborator exemption names exactly one segment.
        for line in [
            "api -X DELETE repos/o/r/collaborators/u/permission",
            "api -X DELETE repos/o/r/collaborators",
            "api -X DELETE repos/o/r/collaborators/u/extra/deep",
        ] {
            assert!(cls(line).refusal.is_some(), "{line:?}: {:?}", cls(line));
        }
    }

    /// An attached shorthand value that begins with `L` isn't a
    /// limit: the guard's arity tables say which letter took the
    /// rest of the token on this command.
    #[test]
    fn an_attached_value_beginning_with_l_isnt_a_limit() {
        for line in [
            "pr list -lLTS",
            "issue list -aLinus",
            "run list -bLTS",
            "browse -bL0",
            "status -eL0/x",
            "codespace ports -cL0",
            "pr list -lL0",
            "pr list -sL0",
            "issue list -l=L0",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        // Bundled booleans before the limit still price it, an
        // unknown letter doesn't stop the scan, and a separate value
        // that looks like the flag keeps the superset reading.
        assert_eq!(cls("pr list -dL1000").cost, 10);
        assert_eq!(cls("run list -aL1000").cost, 10);
        assert_eq!(cls("pr list -lLTS -L 1000").cost, 10);
        for line in [
            "pr list -dL0",
            "pr list --label -dL --limit 1000",
            "pr list --limit 99999999999999999999999",
            "pr list --limit 9223372036854775808",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_some(), "{line:?}: {c:?}");
            assert_eq!(c.cost, u32::MAX, "{line:?}");
        }
        // The largest integer gh itself can read prices at the cap
        // rather than refusing as usage; admission then answers 75.
        let c = cls("pr list --limit 9223372036854775807");
        assert!(c.refusal.is_none(), "{c:?}");
        assert_eq!(c.cost, u32::MAX);
    }

    /// A document needs the standard reading and a hidden parameter
    /// needs the superset, so neither may replace the other: a comma
    /// or an escaped separator inside a document used to truncate it
    /// at the mutation, while a matrix suffix returned no parameters
    /// at all.
    #[test]
    fn a_graphql_document_survives_both_endpoint_readings() {
        let mut endpoints = vec![
            "graphql?query=query+Q{x},mutation+M{y}&operationName=M".to_string(),
            "graphql?query=query{x(a:\",\")},mutation{y}".to_string(),
            "graphql?query=query{x(a:\";\")},mutation{y}".to_string(),
            "graphql?query=query{x}%23c%0Amutation{y}".to_string(),
            "graphql?query=query{x}#mutation{y}".to_string(),
            "graphql?x=1%2526query=mutation{x}".to_string(),
            "graphql%3Fquery%3Dmutation{x}".to_string(),
            "graphql;\"query\"=mutation{x}".to_string(),
            "graphql;query%20=mutation{x}".to_string(),
            "graphql;QUERY=mutation{x}".to_string(),
        ];
        for escape in ["%26", "%3F", "%23", "%3B", "%2C", "%2526"] {
            endpoints.push(format!(
                "graphql?query=query{{x(a:\"{escape}\")}},mutation{{y}}"
            ));
        }
        // Every way a parameter can hang off an endpoint without a
        // query mark, beside a benign field that used to vouch for it.
        for suffix in [
            ";query=mutation{x}",
            "&query=mutation{x}",
            ",query=mutation{x}",
            "|query=mutation{x}",
            "%3Bquery=mutation{x}",
            ".json;query=mutation{x}",
            ".query=mutation{x}",
            ":query=mutation{x}",
            "/query=mutation{x}",
            "%00query=mutation{x}",
            "%20query=mutation{x}",
            ";query[x]=query{x}",
            "?nested[query]=query{x}",
            ";query.foo=query{x}",
            ";query=&x=1",
            ";query",
            "?query&x=1",
        ] {
            endpoints.push(format!("graphql{suffix}"));
        }
        for endpoint in &endpoints {
            let c = cls_argv(&["api", "-X", "GET", endpoint, "-f", "query=query{x}"]);
            assert_eq!(c.class, Class::Write, "{endpoint:?}: {c:?}");
        }
        // The ordinary documents those spellings were hiding in: two
        // named queries behind an insignificant comma, a string
        // holding every separator, variables, and a matrix query.
        for endpoint in [
            "graphql?query=query+Q{x},query+R{y}&operationName=Q",
            "graphql?query=query{x(a:\"%26;x,y\")}&operationName=Q",
            "graphql?query=query{x}&variables=%7B%22a%22%3A1%7D",
            "graphql;query=query{x}",
            "graphql?query=query{x}",
        ] {
            let c = cls_argv(&["api", "-X", "GET", endpoint]);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "{endpoint:?}: {c:?}");
        }
        // The whole copy behind a URL query charges for its reach, as
        // its comment says: nobody knows which separator a front end
        // would have stopped at, so the word in the variables prices
        // a write here, although a field query wouldn't.
        let c = cls_argv(&[
            "api",
            "-X",
            "GET",
            "graphql?query=query{x}&variables={\"s\":\"mutation\"}",
        ]);
        assert_eq!(c.class, Class::Write, "{c:?}");
        // Documents pool across endpoints deliberately, unlike admin
        // fields: a mutation on the ordinary endpoint beside a
        // GraphQL one prices the call.
        let c = cls_argv(&[
            "api",
            "-X",
            "GET",
            "graphql",
            "user;query=mutation{x}",
            "-f",
            "query=query{x}",
        ]);
        assert_eq!(c.class, Class::Write, "{c:?}");
    }

    /// A parameter anywhere on the endpoint is a field for a
    /// restricted admin entry and an override wherever it stands, so
    /// a matrix suffix can't ride an entry or keep an exemption.
    #[test]
    fn a_matrix_parameter_answers_to_admin_fields_and_overrides() {
        let cfg = cfg_allow("POST repos/o/r/hooks fields=name\n");
        for endpoint in [
            "repos/o/r/hooks;private=true",
            "repos/o/r/hooks%3Bprivate=true",
            "repos/o/r/hooks,private=true",
            "repos/o/r/hooks&private=true",
            "repos/o/r/hooks|private=true",
            "repos/o/r/hooks.private=true",
            "repos/o/r/hooks:private=true",
            "repos/o/r/hooks%00private=true",
            "repos/o/r/hooks%20private=true",
            "repos/o/r/hooks;private=true?name=x",
            "repos/o/r/hooks?name=x|private=true",
            "repos/o/r/hooks.json;private=true",
            "repos/o/r/hooks;private",
            "repos/o/r/hooks;\"private\"=true",
            "repos/o/r/hooks;private%20=true",
            "repos/o/r/hooks?nested[private]=true",
            "repos/o/r/hooks?per_page=100",
            "repos/o/r/hooks;per_page=100",
            "repos/o/r/hooks?x=1%2526private=true",
        ] {
            let c = classify(
                &[
                    "api".to_string(),
                    "-X".to_string(),
                    "POST".to_string(),
                    endpoint.to_string(),
                    "-f".to_string(),
                    "name=x".to_string(),
                ],
                &cfg,
            );
            assert!(c.refusal.is_some(), "{endpoint:?}: {c:?}");
            assert!(c.admin_allow.is_none(), "{endpoint:?}");
        }
        // The admitted call itself, in its ordinary and suffixed
        // spellings, and a parameter the entry names.
        for endpoint in [
            "repos/o/r/hooks",
            "repos/o/r/hooks.json",
            "repos/o/r/hooks;",
            "repos/o/r/hooks?name=x",
            "repos/o/r/hooks;name=x",
            "https://api.github.com/repos/o/r/hooks",
        ] {
            let c = cls_allow(&format!("api -X POST {endpoint} -f name=x"), &cfg);
            assert!(c.refusal.is_none(), "{endpoint:?}: {c:?}");
            assert!(c.admin_allow.is_some(), "{endpoint:?}");
        }
        let cfg = cfg_allow("POST repos/o/r/hooks fields=name,per_page\n");
        assert!(
            cls_allow("api -X POST repos/o/r/hooks?per_page=100 -f name=x", &cfg)
                .refusal
                .is_none()
        );
        // Per endpoint, not pooled: a matrix parameter on the
        // ordinary endpoint beside it doesn't sink the entry.
        let cfg = cfg_allow("POST repos/o/r/hooks fields=name\n");
        assert!(cls_allow(
            "api -X POST repos/o/r/hooks user;private=true -f name=x",
            &cfg
        )
        .refusal
        .is_none());
        // An override in a matrix suffix refuses, and neither the
        // rename nor the collaborator exemption survives one.
        for args in [
            &["api", "graphql;_method=DELETE", "-f", "query=query{x}"][..],
            &["api", "graphql,_method=DELETE", "-f", "query=query{x}"][..],
            &["api", "graphql|_method=DELETE", "-f", "query=query{x}"][..],
            &["api", "graphql%3B_method=DELETE", "-f", "query=query{x}"][..],
            &["api", "graphql;_method%20=DELETE", "-f", "query=query{x}"][..],
            &["api", "graphql;_method=%20DELETE", "-f", "query=query{x}"][..],
            &[
                "api",
                "-X",
                "POST",
                "repos/o/r/branches/protection/rename;_method=DELETE",
                "-f",
                "new_name=x",
            ][..],
            &[
                "api",
                "-X",
                "DELETE",
                "repos/o/r/collaborators/me;_method=PUT",
            ][..],
        ] {
            let c = cls_argv(args);
            assert!(c.refusal.is_some(), "{args:?}: {c:?}");
        }
        // An empty override asks for nothing, and the exemptions
        // themselves still run.
        assert!(
            cls_argv(&["api", "graphql;_method=", "-f", "query=query{x}"])
                .refusal
                .is_none()
        );
        assert!(cls("api -X DELETE repos/o/r/collaborators/me")
            .refusal
            .is_none());
    }

    /// A preview is a short hyphenated word, so trimming can't launder
    /// a control character and a token can't stand where a name
    /// belongs, however plain its alphabet looks.
    #[test]
    fn a_preview_name_is_a_short_hyphenated_word() {
        for value in [
            "inertia\r\n",
            "inertia\n",
            "inertia\t",
            "\tinertia",
            "inertia,\tnebula",
            "inertia,  nebula",
            " inertia",
            "inertia ",
            "inertia ,nebula",
            "inertia\0",
            "ghp_0123456789abcdefghij0123456789abcd",
            "github_pat_0123456789abcdefghij",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "0123456789abcdef0123456789abcdef",
            "abcdefghijklmnopqrst",
            "inertia_preview",
            "inertia.preview",
            "Inertia",
            "-inertia",
            "inertia-",
            "inertia--preview",
            "aaaaaaaaaa-bbbbbbbbbb-ccccccccccc",
            "token",
            "inertia,ghp_0123456789abcdefghij0123456789abcd",
        ] {
            let c = cls_argv(&["api", "user", "--preview", value]);
            assert!(c.refusal.is_some(), "{value:?}: {c:?}");
            let c = cls_argv(&["api", "user", "-p", value]);
            assert!(c.refusal.is_some(), "-p {value:?}: {c:?}");
        }
        for value in [
            "inertia",
            "nebula",
            "inertia-preview",
            "inertia-preview,nebula",
            "inertia-preview, nebula",
            "ant-man",
            "luke-cage",
            "v2",
            "a1",
        ] {
            let c = cls_argv(&["api", "user", "--preview", value]);
            assert!(c.refusal.is_none(), "{value:?}: {c:?}");
        }
    }

    /// Browse's optional `-c` and a letter only another command knows
    /// were the same table disagreeing with itself in both directions:
    /// a commit priced as a limit, and a limit hidden behind a letter
    /// this command doesn't have.
    #[test]
    fn a_priced_scan_stops_only_at_a_letter_this_command_has() {
        for line in [
            "browse -cL0",
            "browse -cL100000",
            "browse -c=deadbeef",
            "pr list -SLTS",
            "pr list -ALinus",
            "pr list -BL0",
            "run list -wL0",
            "release download -pL0",
            "release download -DL0",
            "cache list -kL0",
            "gist view -fL0",
            "pr checkout -bL0",
            "codespace ports -cL0",
        ] {
            let c = cls(line);
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
            assert_eq!(c.cost, 1, "{line:?}: {c:?}");
        }
        for (line, cost) in [
            ("pr list -bL100000", 1000),
            ("pr list -gL1000", 10),
            ("pr list -FL1000", 10),
            ("pr list -TL1000", 10),
            ("issue list -bL1000", 10),
            ("browse -qL1000", 10),
            ("browse -tL1000", 10),
            ("status -bL100000", 1000),
            ("search issues -bL1000", 10),
            ("codespace ports -bL1000", 10),
            ("run list -dL1000", 10),
            ("gist list -bL1000", 10),
            ("pr view -bL1000", 10),
        ] {
            let c = cls(line);
            assert_eq!(c.cost, cost, "{line:?}: {c:?}");
            assert!(c.refusal.is_none(), "{line:?}: {c:?}");
        }
        // An unpriceable limit behind such a letter refuses, and a
        // watch interval answers the same way.
        assert!(cls("pr list -bL0").refusal.is_some());
        assert!(clsw("run watch 1 -bi0").refusal.is_some());
        assert!(clsw("pr checks 1 --watch -bi0").refusal.is_some());
        assert!(clsw("run watch 1 -i30").refusal.is_none());
        // A bare `-c` still leaves the next word a positional, which
        // is the target parser's optional part rather than a second
        // arity answer.
        assert_eq!(cls("browse -c docs/readme.md").cost, 1);
    }

    /// The endpoint learned to fold `Query=` while the field beside
    /// it still wanted the exact word, although gh moves fields
    /// into the URL for a read. One reader answers for every route
    /// now, so the same spelling can't price two ways depending on
    /// which half of the code read it.
    #[test]
    fn a_query_name_answers_the_same_in_a_field_and_an_endpoint() {
        let documents = [
            "query",
            "Query",
            "QUERY",
            "query ",
            " query",
            "\"query\"",
            "'query'",
            "`query`",
            "a.query",
            ".query",
            "query.",
            "query]",
            "--query",
            "-query",
            "_query",
            "query_",
            "query-",
            "(query)",
            "a(query)",
            "qu ery",
            "q u e r y",
            "qu\u{b}ery",
            "qu\"ery",
            "qu!ery",
            "queryé",
            "équery",
            "%71uery",
            "qu%65ry",
            "query%20",
            "query%0B",
            "query%00",
            "a/query",
            "a@query",
            "a:query",
            "é.query",
            "a..query",
            "query\t",
            "x query",
        ];
        for key in documents {
            let mutation = format!("{key}=mutation{{y}}");
            for args in [
                vec![
                    "api",
                    "-X",
                    "GET",
                    "graphql",
                    "-f",
                    &mutation,
                    "-f",
                    "query=query{x}",
                ],
                vec!["api", "graphql", "-f", "query=query{x}", "-f", &mutation],
            ] {
                assert_eq!(cls_argv(&args).class, Class::Write, "field {key:?}");
            }
            for endpoint in [
                format!("graphql?{key}=mutation{{y}}"),
                format!("graphql;{key}=mutation{{y}}"),
                format!("graphql/{key}=mutation{{y}}"),
            ] {
                let c = cls_argv(&["api", "-X", "GET", &endpoint, "-f", "query=query{x}"]);
                assert_eq!(c.class, Class::Write, "{endpoint:?}: {c:?}");
            }
            // The benign spelling is a document in its own right,
            // not a write for want of a query somebody recognised.
            let benign = format!("{key}=query{{z}}");
            let c = cls_argv(&["api", "-X", "GET", "graphql", "-f", &benign]);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "benign {key:?}: {c:?}");
        }
        // Nesting and unreadable names fail closed on every route,
        // the benign query beside them included.
        for key in [
            "query.x",
            "nested[query]",
            "query[x]",
            "query[]",
            "[query]",
            "query[",
            "query.é",
            "query..x",
            "query[x].y",
            "query/x",
            "qu ery.x",
            "nested[qu ery]",
            "é",
            "!!!",
            "...",
            "",
        ] {
            let field = format!("{key}=query{{y}}");
            assert_eq!(
                cls_argv(&["api", "graphql", "-f", &field, "-f", "query=query{x}"]).class,
                Class::Write,
                "field {key:?}"
            );
            if !key.is_empty() {
                for endpoint in [
                    format!("graphql?{key}=query{{y}}"),
                    format!("graphql;{key}=query{{y}}"),
                ] {
                    assert_eq!(
                        cls_argv(&["api", "-X", "GET", &endpoint, "-f", "query=query{x}"]).class,
                        Class::Write,
                        "{endpoint:?}"
                    );
                }
            }
        }
        // Letters that say something else stay ordinary data at
        // cost one, in a field and on the endpoint alike. A
        // persisted-query or document id isn't a document either,
        // since nothing here has evidence GitHub honours one.
        for key in [
            "myquery",
            "querystring",
            "x-query",
            "query-x",
            "123query",
            "query123",
            "document",
            "documentId",
            "doc_id",
            "id",
            "operationName",
            "extensions",
            "café",
            "123",
            "qu/ery",
            "qu@ery",
            "QUéRY",
            "per_page",
        ] {
            let field = format!("{key}=mutation{{y}}");
            let c = cls_argv(&[
                "api",
                "-X",
                "GET",
                "graphql",
                "-f",
                "query=query{x}",
                "-f",
                &field,
            ]);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "field {key:?}: {c:?}");
            let endpoint = format!("graphql?{key}=x");
            let c = cls_argv(&["api", "-X", "GET", &endpoint, "-f", "query=query{x}"]);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "{endpoint:?}: {c:?}");
        }
    }

    /// An input key answers through the same reader at any depth,
    /// so escaping the mutation word can't save a spelling the raw
    /// text happened to catch before.
    #[test]
    fn an_input_query_key_answers_at_any_depth() {
        let dir = std::env::temp_dir().join(format!("gh-paced-ccb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("in.json");
        let class = |text: &str| {
            std::fs::write(&input, text).unwrap();
            cls_argv(&["api", "graphql", "--input", &input.display().to_string()])
        };
        for text in [
            r#"{"Query":"\u006dutation{y}","query":"query{x}"}"#,
            r#"{"query ":"\u006dutation{y}","query":"query{x}"}"#,
            r#"{"nested":{"query":"\u006dutation{y}"},"query":"query{x}"}"#,
            r#"{"a.query":"mutation{y}","query":"query{x}"}"#,
            r#"{"a/query":"mutation{y}","query":"query{x}"}"#,
            r#"{"qu ery":"mutation{y}","query":"query{x}"}"#,
            r#"{"--query":"mutation{y}","query":"query{x}"}"#,
            r#"{"query[x]":"query{y}","query":"query{x}"}"#,
            r#"{"query":"query{x}","variables":{"query":"mutation{y}"}}"#,
            r#"{"query":"query{x}","variables":{"query":123}}"#,
            r#"{"query":"query{x}","variables":{"query":""}}"#,
            r#"{"query":"query{x}","é":1}"#,
            r#"{"query":"query{x}","":1}"#,
            r#"{"query":"query{x}","!!!":1}"#,
            r#"{"query":"mutation{y}","query":"query{x}"}"#,
            r#"{"query":"query{x}","a":[{"query":"mutation{y}"}]}"#,
            r#"{"query":"query{x}","variables":"query=mutation{y}"}"#,
            r#"{"nested":{"query":"query{x}"}}"#,
            r#"{"query":null}"#,
            r#"{"query":123}"#,
        ] {
            assert_eq!(class(text).class, Class::Write, "{text}");
        }
        let stringified = serde_json::json!({
            "query": "query{x}",
            "data": serde_json::json!({"query": "mutation{y}"}).to_string(),
        })
        .to_string();
        assert_eq!(class(&stringified).class, Class::Write);
        // Ordinary variables keep reading at cost one, the word
        // `mutation` in a string included however it's escaped.
        for text in [
            r#"{"query":"query{x}","variables":{"s":"mutation","name":"x","n":1}}"#,
            r#"{"query":"query{x}","variables":{"s":"\u006dutation"}}"#,
            r#"{"query":"query{x}","variables":{"é":1}}"#,
            r#"{"query":"query{x}","café":1,"123":1}"#,
            r#"{"Query":"query{x}"}"#,
            r#"{"a.query":"query{x}"}"#,
            r#"{"query":"query{x}","myquery":"mutation{y}","x-query":"mutation{y}"}"#,
            r#"{"query":"query{x}","extensions":{"persistedQuery":{"sha256Hash":"abc"}},"operationName":"mutation"}"#,
        ] {
            let c = class(text);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "{text}: {c:?}");
        }
        // A typed file under any document name is read, and stdin
        // or a missing file under another name is the same doubt.
        let mutation = dir.join("m.graphql");
        std::fs::write(&mutation, "mutation{y}").unwrap();
        let benign = dir.join("q.graphql");
        std::fs::write(&benign, "query{x}").unwrap();
        for key in ["Query", "a.query", "qu ery"] {
            let field = format!("{key}=@{}", mutation.display());
            assert_eq!(
                cls_argv(&["api", "graphql", "-F", &field, "-f", "query=query{x}"]).class,
                Class::Write,
                "{key:?}"
            );
        }
        let field = format!("query=@{}", benign.display());
        assert_eq!(
            cls_argv(&["api", "graphql", "-F", &field]).class,
            Class::Read
        );
        for field in ["x=@-", "x=@/nonexistent-xyz/file"] {
            assert_eq!(
                cls_argv(&["api", "graphql", "-F", field, "-f", "query=query{x}"]).class,
                Class::Write,
                "{field}"
            );
        }
        std::fs::write(&input, r#"{"query":"query{x}"}"#).unwrap();
        assert_eq!(
            cls_argv(&[
                "api",
                "graphql",
                "--input",
                &input.display().to_string(),
                "-f",
                "Query=mutation{y}",
            ])
            .class,
            Class::Write
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The superset charges for its reach, and the charges are the
    /// ones the documents have to state: a colon assignment, a
    /// valueless `query` in the middle of a document, and a
    /// mutation word whose price depends on the order the caller
    /// spelled.
    #[test]
    fn the_superset_prices_are_exactly_the_ones_it_charges() {
        let read = |args: &[&str]| {
            let c = cls_argv(args);
            assert_eq!(
                (c.class, c.cost, c.refusal.is_none()),
                (Class::Read, 1, true),
                "{args:?}: {c:?}"
            );
        };
        let write = |args: &[&str]| assert_eq!(cls_argv(args).class, Class::Write, "{args:?}");
        // A colon assigns where the name is shaped like one.
        for endpoint in [
            "graphql;query:mutation{x}",
            "graphql?query:mutation{x}",
            "graphql;Query:mutation{x}",
            "graphql;nested[query]:mutation{x}",
            "graphql;qu ery:mutation{x}",
            "graphql/query%0B:mutation{x}",
            "graphql/query%0C=mutation{x}",
            "graphql/query%1F=mutation{x}",
            "graphql/query%7F=mutation{x}",
            "graphql/query%FF=mutation{x}",
        ] {
            write(&["api", "-X", "GET", endpoint, "-f", "query=query{x}"]);
        }
        for endpoint in [
            "user;_method:DELETE",
            "user?_method:DELETE",
            "user/_method:DELETE",
            "user/_method%0B=DELETE",
        ] {
            assert!(cls_argv(&["api", endpoint]).refusal.is_some(), "{endpoint}");
        }
        assert!(cls_argv(&["api", "user", "-f", "a._method=DELETE"])
            .refusal
            .is_some());
        // A colon's ordinary jobs stay ordinary, and so do the
        // documents a URL query really carries.
        read(&["api", "-X", "GET", "graphql;query:query{x}"]);
        read(&["api", "repos/o/r/actions/runs?created=2020-01-01T00:00:00Z"]);
        read(&["api", "https://api.github.com:8443/user"]);
        read(&[
            "api",
            "graphql?query=query{a(b:1,c:\"x\")}&variables=%7B%22n%22%3A1%7D",
        ]);
        read(&["api", "graphql?query=query{x@include(if:true)}"]);
        read(&["api", "graphql?query=query{a:viewer{login}}"]);
        read(&["api", "graphql?query=query+Q+{+viewer+{+login+}+}"]);
        read(&[
            "api",
            "graphql?query=query{x(s:\"https://example.com/a?b=1\")}",
        ]);
        // A valueless `query` in the middle of a URL document is an
        // empty query parameter to the superset, in a string as
        // much as in the selection set. The same name at the end,
        // and the field spelling anywhere, read.
        for endpoint in [
            "graphql?query=query{a,query,b}",
            "graphql?query=query{x(s:\"a,query,b\")}",
            "graphql?query=query{x(s:\"a;query;b\")}",
            "graphql?query=query{a%2Cquery%2Cb}",
        ] {
            write(&["api", "-X", "GET", endpoint]);
        }
        read(&["api", "-X", "GET", "graphql?query=query{a,query}"]);
        read(&["api", "graphql", "-f", "query=query{a,query,b}"]);
        assert!(
            cls_argv(&["api", "graphql?query=query{x(s:\"a,_method=DELETE\")}"])
                .refusal
                .is_some()
        );
        // The tail behind a URL query carries the mutation word in
        // the variables or the operation name, so the price depends
        // on order: behind the query it writes, before it — and in
        // a field either way — it reads.
        write(&["api", "graphql?query=query{x}&variables=mutation"]);
        write(&["api", "graphql?query=query{x}&operationName=mutation"]);
        read(&["api", "graphql?variables=mutation&query=query{x}"]);
        read(&["api", "graphql;variables=mutation;query=query{x}"]);
        read(&["api", "graphql?operationName=mutation&query=query{x}"]);
        read(&[
            "api",
            "graphql",
            "-f",
            "query=query{x}",
            "-f",
            "variables=mutation",
        ]);
        read(&[
            "api",
            "graphql",
            "-f",
            "variables=mutation",
            "-f",
            "query=query{x}",
        ]);
        // What a query-shaped name in the variables still does,
        // beside the ordinary data that doesn't pay.
        write(&[
            "api",
            "graphql",
            "-f",
            "query=query{x}",
            "-f",
            "variables={\"query\":\"mutation{y}\"}",
        ]);
        write(&[
            "api",
            "graphql",
            "-f",
            "query=query{x}",
            "-f",
            "x=query=mutation{y}",
        ]);
        read(&[
            "api",
            "graphql",
            "-f",
            "query=query{x}",
            "-f",
            "variables={\"s\":\"mutation\"}",
        ]);
        read(&[
            "api",
            "graphql",
            "-f",
            "query=query{x}",
            "-f",
            "x=the query is slow",
        ]);
        read(&["api", "graphql", "-f", "query=subscription{x}"]);
        read(&["api", "graphql", "-f", "query=MUTATION{x}"]);
        // Empty and unreadable names on the endpoint itself, and
        // the comma document and pooling that already held.
        for endpoint in [
            "graphql;query=",
            "graphql;=x",
            "graphql?=x",
            "graphql;!!!=x",
            "graphql?é=1",
        ] {
            write(&["api", "-X", "GET", endpoint, "-f", "query=query{x}"]);
        }
        read(&["api", "graphql?x==1", "-f", "query=query{x}"]);
        write(&[
            "api",
            "graphql?query=query+Q{x},mutation+M{y}&operationName=M",
        ]);
        read(&["api", "graphql?query=query{a,b,c}"]);
        write(&[
            "api",
            "graphql?query=mutation{y}",
            "user",
            "-f",
            "query=query{x}",
        ]);
        write(&[
            "api",
            "user?query=mutation{y}",
            "graphql",
            "-f",
            "query=query{x}",
        ]);
    }

    /// A documented search variable is ordinary data, whichever
    /// word order the caller spells. The nested-string scan used to
    /// hand a body string to the endpoint superset unchanged, so
    /// `q=repo:o/r slow query` held a valueless `query` parameter
    /// and wrote, and pagination then priced the call past the
    /// default write burst. Only assignments speak for a string
    /// now, at any depth and behind any separator its prose uses.
    #[test]
    fn ordinary_variables_read_in_either_word_order() {
        let priced = |args: &[&str], class: Class, cost: u32| {
            let c = cls_argv(args);
            assert_eq!(
                (c.class, c.cost, c.refusal.is_none()),
                (class, cost, true),
                "{args:?}: {c:?}"
            );
        };
        let search = "query=query($q:String!){search(query:$q){nodes{id}}}";
        for variable in [
            "q=repo:o/r slow query",
            "q=the query is slow",
            "q=query performance",
            "q=is:issue label:bug slow query",
            "q=label:priority:high slow query",
        ] {
            // Both word orders inside the string, and both field
            // orders on the line.
            priced(
                &["api", "graphql", "-f", search, "-f", variable],
                Class::Read,
                1,
            );
            priced(
                &["api", "graphql", "-f", variable, "-f", search],
                Class::Read,
                1,
            );
            priced(
                &["api", "graphql", "--paginate", "-f", search, "-f", variable],
                Class::Read,
                10,
            );
        }
        priced(
            &[
                "api",
                "graphql",
                "--slurp",
                "-f",
                "q=repo:o/r slow query",
                "-f",
                search,
            ],
            Class::Read,
            10,
        );
        // Every separator prose may put around the word, the shapes
        // a nested name would take if an assignment followed it,
        // and escaped spellings of the same text.
        let mut variables: Vec<String> = [
            "q=fix query, then ship",
            "title=My query",
            "title=My query:",
            "q=a slow QUERY.",
            "q=the \"query\"",
            "q=(query)",
            "q=[query]",
            "q=see query.x",
            "q=see nested[query]",
            "q=see query[x]",
            "q=see qu ery",
            "q=a %71uery",
            "q=a%20query",
            "q=a%2Cquery",
            "q=café query",
            "q=x=1 query",
            "q=query x=1",
            "q=query=",
            "q=query=;y",
            r#"variables={"q":"slow \u0071uery"}"#,
            r#"variables={"a":[[["slow query"]]],"b":{"c":"fix query, then ship"}}"#,
            r#"variables=["slow query","the query is slow"]"#,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        for separator in [" ", ",", ";", "|", "&", "?", "#"] {
            variables.push(format!("q=a{separator}query{separator}b"));
            variables.push(format!("q=fix query{separator}then ship"));
        }
        // Stringified levels keep the answer, since each level is
        // a body string again rather than a parameter list.
        let mut stringified = "slow query".to_string();
        for _ in 0..3 {
            stringified = serde_json::json!({ "s": stringified }).to_string();
            variables.push(format!("x={stringified}"));
        }
        for variable in &variables {
            priced(
                &["api", "graphql", "-f", "query=query{x}", "-f", variable],
                Class::Read,
                1,
            );
        }
        // Assignments still speak: a query-shaped one carries its
        // tail, a nested one can't be inspected, and an empty one
        // answers for a mutation behind its separator without
        // sinking a benign query on its own. A real key standing
        // empty at depth stays uninspectable beside them.
        for variable in [
            "x=query=mutation{y}",
            "x=a qu ery=mutation{y}",
            "x=a%20query%3Dmutation{y}",
            "q=query: mutation mentioned",
            "q=slow query a=mutation",
            "q=query=;mutation{y}",
            "q=query:;mutation{y}",
            "q=see query.x=1",
            "q=a nested[query]=1",
            "q=query[x]=1",
            r#"variables={"s":"query=\u006dutation{y}"}"#,
            r#"variables={"a":[[[{"query":"mutation{y}"}]]]}"#,
            r#"variables={"a":[[[{"query":""}]]]}"#,
        ] {
            priced(
                &["api", "graphql", "-f", "query=query{x}", "-f", variable],
                Class::Write,
                1,
            );
        }
        // The endpoint keeps its own answers, because it really is
        // a parameter list: a valueless query in the middle of a
        // document or standing where a parameter would writes,
        // while the named exotics and the end of a selection set
        // read. URL variables spelled as JSON read too, since the
        // quoted word doesn't stand as a parameter there.
        for endpoint in [
            "graphql?query=query{a,query,b}",
            "graphql?query=query{x(s:\"a;query;b\")}",
            "graphql?query=query{x}&q=slow+query",
            "graphql;x query;",
            "graphql;qu ery;",
        ] {
            priced(
                &["api", "-X", "GET", endpoint, "-f", "query=query{x}"],
                Class::Write,
                1,
            );
        }
        for endpoint in [
            "graphql?query=query{a,query}",
            "graphql;query x;",
            "graphql;query x",
            "graphql;qu ery x;",
            "graphql?query=query{x}&variables={\"q\":\"slow query\"}",
            "graphql?variables={\"q\":\"slow query\"}&query=query{x}",
        ] {
            priced(
                &["api", "-X", "GET", endpoint, "-f", "query=query{x}"],
                Class::Read,
                1,
            );
        }
        // Typed files and inputs carry the same string, paginated
        // included.
        let dir = std::env::temp_dir().join(format!("gh-paced-variables-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let slow = dir.join("slow.txt");
        std::fs::write(&slow, "slow query").unwrap();
        let field = format!("x=@{}", slow.display());
        priced(
            &["api", "graphql", "-F", &field, "-f", "query=query{x}"],
            Class::Read,
            1,
        );
        let input = dir.join("in.json");
        std::fs::write(
            &input,
            r#"{"query":"query($q:String!){search(query:$q){nodes{id}}}","variables":{"q":"is:issue slow query","a":[["fix query, then ship"]]}}"#,
        )
        .unwrap();
        let input = input.display().to_string();
        priced(&["api", "graphql", "--input", &input], Class::Read, 1);
        priced(
            &["api", "graphql", "--paginate", "--input", &input],
            Class::Read,
            10,
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Free text before a qualifier isn't that qualifier's name.
    /// Skipping valueless names in a body string left anything with
    /// an assignment behind it going through the endpoint's wide
    /// reading, so the only assignment in `q=query.py is:issue`
    /// inherited the whole search string and wrote as a nested
    /// query, refusing at 75 once it was paginated. The qualifiers
    /// in the test above all stand before the word, which is why
    /// none of this showed.
    #[test]
    fn a_filename_before_a_qualifier_is_ordinary_data() {
        let priced = |args: &[&str], class: Class, cost: u32| {
            let c = cls_argv(args);
            assert_eq!(
                (c.class, c.cost, c.refusal.is_none()),
                (class, cost, true),
                "{args:?}: {c:?}"
            );
        };
        let search = "query=query($q:String!){search(query:$q){nodes{id}}}";
        let ordinary = [
            "query.py is:issue",
            "query.js is:open",
            "query.rs language:Rust",
            "query.sql is:issue label:bug",
            "filename:query.py is:issue",
            "repo:o/r query.py is:issue",
            "is:issue query.py label:bug",
            "query 3.5s is:issue",
            "query v1.2 is:issue",
            "query 1.2.3 label:bug",
            "query example.com is:issue",
            "query/results is:issue",
            "query [perf] is:issue",
            "query @octocat is:issue",
            "query. is:issue",
            "query.py timeout=30",
            "Fix the query. status: open",
            "Slow query. priority: high",
            "query is:issue mutation",
            "query label:bug mutation slow",
            "slow query is:issue, mutation",
            "query.x is:issue",
            "nested[query] is:issue",
            "docs/query/ is:issue",
            "query took 3.5s timeout: 30",
        ];
        for text in ordinary {
            for field in [format!("q={text}"), format!("title={text}")] {
                priced(
                    &["api", "graphql", "-f", search, "-f", &field],
                    Class::Read,
                    1,
                );
            }
        }
        // Representative strings through every route a body string
        // travels, typed files and deep inputs included, since each
        // level is a body string again rather than a parameter list.
        let dir = std::env::temp_dir().join(format!("gh-paced-filename-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (at, text) in [
            "query.py is:issue",
            "query 3.5s is:issue",
            "query [perf] is:issue",
            "Fix the query. status: open",
            "query is:issue mutation",
        ]
        .iter()
        .enumerate()
        {
            let field = format!("q={text}");
            let variables = format!("variables={}", serde_json::json!({ "q": text }));
            let array = format!(
                "variables={}",
                serde_json::json!({ "a": [1, [text], { "b": text }] })
            );
            let mut stringified = text.to_string();
            for _ in 0..2 {
                stringified = serde_json::json!({ "s": stringified }).to_string();
            }
            let stringified = format!("x={stringified}");
            let typed = dir.join(format!("typed{at}.txt"));
            std::fs::write(&typed, text).unwrap();
            let typed = format!("q=@{}", typed.display());
            let typed_json = dir.join(format!("typed{at}.json"));
            std::fs::write(&typed_json, serde_json::json!({ "q": text }).to_string()).unwrap();
            let typed_json = format!("variables=@{}", typed_json.display());
            let input = dir.join(format!("input{at}.json"));
            std::fs::write(
                &input,
                serde_json::json!({
                    "query": "query($q:String!){search(query:$q){nodes{id}}}",
                    "variables": { "a": [[[{ "q": text }]]] },
                })
                .to_string(),
            )
            .unwrap();
            let input = input.display().to_string();
            for args in [
                vec!["api", "graphql", "-f", search, "-f", &field],
                vec!["api", "graphql", "-f", search, "-F", &field],
                vec!["api", "graphql", "-f", search, "-f", &variables],
                vec!["api", "graphql", "-f", search, "-f", &array],
                vec!["api", "graphql", "-f", search, "-f", &stringified],
                vec!["api", "graphql", "-f", search, "-F", &typed],
                vec!["api", "graphql", "-f", search, "-F", &typed_json],
                vec!["api", "graphql", "--input", &input],
            ] {
                priced(&args, Class::Read, 1);
            }
            for flags in [&["--paginate"][..], &["--paginate", "--slurp"][..]] {
                let mut args = vec!["api", "graphql"];
                args.extend(flags);
                args.extend(["-f", search, "-f", &field]);
                priced(&args, Class::Read, 10);
            }
            priced(
                &["api", "graphql", "--paginate", "--input", &input],
                Class::Read,
                10,
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
        // The assignments the guide names keep their prices. A word
        // behind an unrelated assignment answers through the value
        // glued to it, so the mutation that's a value writes where
        // the one that's another search term above reads, and a
        // comma with no word boundary writes again. Spaced and
        // nested names are the assignment's own, in every spelling
        // whitespace can stand inside one.
        for text in [
            "slow query a=mutation",
            "slow query a= mutation",
            "slow query a=1,mutation",
            "query: mutation mentioned",
            "query is:issue,mutation",
            "query.py timeout=mutation",
            "a qu ery=mutation{y}",
            "qu ery.x=1",
            "a qu ery.x=1",
            "qu ery[x]=1",
            "nested[qu ery]=1",
            "q u e r y=mutation{y}",
            "query [x]=1",
            "query .x=1",
            "query /x=1",
            "query[ x]=1",
            "qu ery .x=1",
            "query.x=1",
            "nested[query]=1",
            "query/x=1",
            "query.py:12",
            "query=;mutation{y}",
            "a qu ery=;mutation{y}",
            "query{a(b:1)} mutation",
            "qu%20ery.x=1",
            "qu ery%3Dmutation",
        ] {
            let field = format!("x={text}");
            let variables = format!("variables={}", serde_json::json!({ "s": text }));
            priced(
                &["api", "graphql", "-f", "query=query{x}", "-f", &field],
                Class::Write,
                1,
            );
            priced(
                &["api", "graphql", "-f", "query=query{x}", "-f", &variables],
                Class::Write,
                1,
            );
        }
        // A space after the joining punctuation is a sentence or a
        // path rather than a name, which is the stated price of the
        // distinction, and a benign spaced name still vouches.
        for text in ["query. x=1", "query/ x=1", "query a .x=1"] {
            let field = format!("x={text}");
            priced(
                &["api", "graphql", "-f", "query=query{x}", "-f", &field],
                Class::Read,
                1,
            );
        }
        priced(
            &["api", "graphql", "-f", "x=a qu ery=query{y}"],
            Class::Read,
            1,
        );
        priced(
            &["api", "graphql", "-f", "q=query.py is:issue"],
            Class::Write,
            1,
        );
        // The endpoint didn't loosen at all, because it really is a
        // parameter list: the same search text in a segment, a
        // valueless name and the bracket shapes keep their answers.
        for endpoint in [
            "graphql;z=query.py is:issue",
            "graphql;z=query [perf] is:issue",
            "graphql;z=query is:issue mutation",
            "graphql;query. x=1",
            "graphql;query.x;",
            "graphql;nested[query];",
            "graphql?query=query{x}&q=slow+query",
        ] {
            priced(
                &["api", "-X", "GET", endpoint, "-f", "query=query{x}"],
                Class::Write,
                1,
            );
        }
        priced(
            &[
                "api",
                "-X",
                "GET",
                "graphql;a[ perf=1",
                "-f",
                "query=query{x}",
            ],
            Class::Read,
            1,
        );
        priced(
            &["api", "search/issues?q=query.py+is:issue"],
            Class::Search,
            1,
        );
    }

    /// A space in front of a closing bracket used to hide a nested
    /// mutation on every body route, because the narrow key stopped
    /// at that space and the guard in front of the name reader
    /// discarded an unreadable `]` as data. The same name as a real
    /// key or on an endpoint wrote every time. The segment answers
    /// now, a nested name wins over a narrow document one, and a
    /// colon assigns even where its key is punctuation alone.
    #[test]
    fn an_unreadable_narrow_key_doesnt_discard_the_segment() {
        let priced = |args: &[&str], class: Class, cost: u32| {
            let c = cls_argv(args);
            assert_eq!(
                (c.class, c.cost, c.refusal.is_none()),
                (class, cost, true),
                "{args:?}: {c:?}"
            );
        };
        let search = "query=query($q:String!){search(query:$q){nodes{id}}}";
        let writes = [
            "query[ x ]=mutation{y}",
            "query[x ]=mutation{y}",
            "query [x ]=1",
            "query [ x ]=mutation{y}",
            "nested[query ]=mutation{y}",
            "nested[ query ]=1",
            // A narrow `query]` discarded just as much: this one
            // counted as a document rather than a nested name.
            "nested[ query]=1",
            "query[ 0 ]=1",
            "query[0 ]=1",
            "query[ ]=mutation{y}",
            "query[ ]=1",
            "query[ x ]:mutation{y}",
            "query[x ]:mutation{y}",
            "nested[ query ]:1",
            "query _=mutation{y}",
            "query -=mutation{y}",
            "query ..=mutation{y}",
            "query .x .=mutation{y}",
            "query .x .=1",
            "query (=mutation{y}",
            "query(=mutation{y}",
            "query{=mutation{y}",
            "query<=mutation{y}",
            "!!!=mutation{y}",
            "=mutation{y}",
            "query _ :mutation{y}",
            "query -:mutation{y}",
            "query ..:mutation{y}",
            "query (:mutation{y}",
            "!!!:mutation{y}",
            ":mutation{y}",
            "..:mutation{y}",
            // Every position, and every spacing ASCII knows.
            "a=1 query[ x ]=mutation{y}",
            "is:issue query[ x ]=mutation{y}",
            "query[ x ]=mutation{y} a=1",
            "query[ x ]=1 is:issue",
            "query[x\t]=mutation{y}",
            "query[x\n]=mutation{y}",
            "query[x\u{b}]=mutation{y}",
            "query[x\u{c}]=mutation{y}",
            "query[x\r\n]=mutation{y}",
            "query[x\u{7f}]=mutation{y}",
            "query[x%00]=mutation{y}",
            "query%5B%20x%20%5D=mutation{y}",
            // The neighbours one character away: punctuation in the
            // middle of a name, a bracket standing alone, and an
            // unreadable tail behind a nested name.
            "query.x _=1",
            "query[x] _=1",
            "query _ .x=1",
            "query - [x]=1",
            "qu - ery.x=1",
            "qu _ ery=mutation{y}",
            "[ query]=1",
            "a [ query]=1",
            "query[ - x ]=1",
            "nested[ - query - ]=1",
            "query _ _ .x=1",
            "query[ a x]=1",
            "nested[ a query]=1",
            "query[[ a ] x]=1",
            "é=mutation{y}",
            "ｑｕｅｒｙ=mutation{y}",
            "...=mutation{y}",
            "!!!=1,mutation",
            "!!!=;mutation",
            "!!!= mutation",
            "=;mutation{y}",
            "query is _=mutation{y}",
            // An opening bracket joins unconditionally, which is a
            // stated price rather than an accident.
            "query[ is:issue",
            "query [ is:issue",
            "nested[ query:1",
        ];
        for text in writes {
            for field in [
                format!("x={text}"),
                format!("variables={}", serde_json::json!({ "s": text })),
            ] {
                priced(
                    &["api", "graphql", "-f", search, "-f", &field],
                    Class::Write,
                    1,
                );
            }
        }
        // Representative strings through every route a body string
        // travels, typed files, stringified levels and deep inputs
        // included, since the guard discarded the segment on all of
        // them alike.
        let dir = std::env::temp_dir().join(format!("gh-paced-unreadable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (at, (text, class)) in [
            ("query[ x ]=mutation{y}", Class::Write),
            ("nested[ query]=1", Class::Write),
            ("query _=mutation{y}", Class::Write),
            ("!!!=mutation{y}", Class::Write),
            ("query[ x ]:mutation{y}", Class::Write),
            ("!!!=1", Class::Read),
            ("query. x=1", Class::Read),
            // A bracketed time or address is ordinary on every
            // route, paginated included, while a mutation glued to
            // its colon and a bracket closed before one still
            // write.
            ("query [::1] is:issue", Class::Read),
            ("query [12:30] is:issue", Class::Read),
            ("query [12:mutation]", Class::Write),
            ("query [x]:1", Class::Write),
        ]
        .iter()
        .enumerate()
        {
            let field = format!("q={text}");
            let variables = format!("variables={}", serde_json::json!({ "q": text }));
            let array = format!(
                "variables={}",
                serde_json::json!({ "a": [1, [text], { "b": text }] })
            );
            let mut stringified = text.to_string();
            for _ in 0..2 {
                stringified = serde_json::json!({ "s": stringified }).to_string();
            }
            let stringified = format!("x={stringified}");
            let typed = dir.join(format!("typed{at}.txt"));
            std::fs::write(&typed, text).unwrap();
            let typed = format!("q=@{}", typed.display());
            let typed_json = dir.join(format!("typed{at}.json"));
            std::fs::write(&typed_json, serde_json::json!({ "q": text }).to_string()).unwrap();
            let typed_json = format!("variables=@{}", typed_json.display());
            let input = dir.join(format!("input{at}.json"));
            std::fs::write(
                &input,
                serde_json::json!({
                    "query": "query($q:String!){search(query:$q){nodes{id}}}",
                    "variables": { "a": [[[{ "q": text }]]] },
                })
                .to_string(),
            )
            .unwrap();
            let input = input.display().to_string();
            for args in [
                vec!["api", "graphql", "-f", search, "-f", &field],
                vec!["api", "graphql", "-f", search, "-F", &field],
                vec!["api", "graphql", "-f", search, "-f", &variables],
                vec!["api", "graphql", "-f", search, "-f", &array],
                vec!["api", "graphql", "-f", search, "-f", &stringified],
                vec!["api", "graphql", "-f", search, "-F", &typed],
                vec!["api", "graphql", "-f", search, "-F", &typed_json],
                vec!["api", "graphql", "--input", &input],
            ] {
                priced(&args, *class, 1);
            }
            for flags in [&["--paginate"][..], &["--paginate", "--slurp"][..]] {
                let mut args = vec!["api", "graphql"];
                args.extend(flags);
                args.extend(["-f", search, "-f", &field]);
                priced(&args, *class, 10);
            }
            priced(
                &["api", "graphql", "--paginate", "--input", &input],
                *class,
                10,
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
        // Route agreement where the routes owe the same answer. A
        // nested name writes whatever its value says, in a body
        // string with either assignment character, as a real field
        // key, as a JSON key in the variables or at the top of an
        // input, and on an endpoint behind `;` or `?`.
        let dir = std::env::temp_dir().join(format!("gh-paced-agreement-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (at, key) in [
            "query[ x ]",
            "query[x ]",
            "nested[ query]",
            "nested[query ]",
            "query .x .",
            "query[ ]",
            "query[ 0 ]",
        ]
        .iter()
        .enumerate()
        {
            for value in ["mutation{y}", "1"] {
                let field = format!("{key}={value}");
                let body = format!("x={key}={value}");
                let colon = format!("x={key}:{value}");
                let vars = dir.join(format!("vars{at}.json"));
                std::fs::write(
                    &vars,
                    serde_json::json!({"query": "query{x}", "variables": {*key: value}})
                        .to_string(),
                )
                .unwrap();
                let vars = vars.display().to_string();
                let top = dir.join(format!("top{at}.json"));
                std::fs::write(
                    &top,
                    serde_json::json!({"query": "query{x}", *key: value}).to_string(),
                )
                .unwrap();
                let top = top.display().to_string();
                for args in [
                    vec!["api", "graphql", "-f", search, "-f", &field],
                    vec!["api", "graphql", "-f", search, "-f", &body],
                    vec!["api", "graphql", "-f", search, "-f", &colon],
                    vec!["api", "graphql", "--input", &vars],
                    vec!["api", "graphql", "--input", &top],
                ] {
                    priced(&args, Class::Write, 1);
                }
                for endpoint in [
                    format!("graphql;{key}={value}"),
                    format!("graphql?{key}={value}"),
                    format!("graphql;{key}:{value}"),
                ] {
                    priced(
                        &["api", "-X", "GET", &endpoint, "-f", "query=query{x}"],
                        Class::Write,
                        1,
                    );
                }
            }
        }
        // The disagreements that stay, stated exactly. A name with
        // punctuation hanging off the word is a document in a field
        // and in a body string, so `query _=1` reads in both and its
        // mutation writes, while an endpoint's unreadable narrow key
        // and a non-string JSON value fail closed either way. An
        // unreadable assignment whose value says nothing is data in
        // a body string and in the variables, where a real field key
        // and a top-level input key write. A brace inside the word
        // still reads in a body string and behind `;`.
        for key in [
            "query _", "query -", "query ..", "query (", "query{", "query<",
        ] {
            for (value, class) in [("mutation{y}", Class::Write), ("1", Class::Read)] {
                let field = format!("{key}={value}");
                let body = format!("x={key}={value}");
                priced(&["api", "graphql", "-f", search, "-f", &field], class, 1);
                priced(&["api", "graphql", "-f", search, "-f", &body], class, 1);
            }
            let endpoint = format!("graphql;{key}=1");
            priced(
                &["api", "-X", "GET", &endpoint, "-f", "query=query{x}"],
                Class::Write,
                1,
            );
        }
        for (at, key) in ["!!!", "", "é"].iter().enumerate() {
            let field = format!("{key}=1");
            priced(
                &["api", "graphql", "-f", search, "-f", &field],
                Class::Write,
                1,
            );
            let body = format!("x={key}=1");
            priced(
                &["api", "graphql", "-f", search, "-f", &body],
                Class::Read,
                1,
            );
            let vars = dir.join(format!("data{at}.json"));
            std::fs::write(
                &vars,
                serde_json::json!({"query": "query{x}", "variables": {*key: 1}}).to_string(),
            )
            .unwrap();
            priced(
                &["api", "graphql", "--input", &vars.display().to_string()],
                Class::Read,
                1,
            );
            let top = dir.join(format!("own{at}.json"));
            std::fs::write(
                &top,
                serde_json::json!({"query": "query{x}", *key: 1}).to_string(),
            )
            .unwrap();
            priced(
                &["api", "graphql", "--input", &top.display().to_string()],
                Class::Write,
                1,
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
        for text in ["x=qu{ery}=mutation{y}", "qu{ery}=mutation{y}"] {
            let field = format!("q={text}");
            priced(
                &["api", "graphql", "-f", search, "-f", &field],
                Class::Read,
                1,
            );
        }
        priced(
            &[
                "api",
                "graphql",
                "-f",
                "qu{ery}=mutation{y}",
                "-f",
                "query=query{x}",
            ],
            Class::Write,
            1,
        );
        // Ordinary code, times and the hard-segment boundary of the
        // glued value don't move. The glued value answers only for
        // the first unrelated assignment in the same hard segment,
        // so an intervening qualifier, a comma or another hard
        // separator, a time, a URL or whitespace in front of the
        // mutation all leave it another search term.
        for text in [
            "query[0] is:issue",
            "query[] is:issue",
            "query[ key] is:issue",
            "query[perf is:issue",
            "query.py - is:issue",
            "query - is:issue",
            "query . x=1",
            "count -= 1",
            "count -=mutation",
            // A readable word in the segment is a name, so these
            // aren't the unreadable family however little the
            // narrow key says.
            "a=1 !!!=mutation{y}",
            "is:issue !!!=mutation{y}",
            "slow ..=mutation{y}",
            "slow _=mutation{y}",
            "a <= b",
            "===",
            "_=1",
            "12:30 is:issue",
            "query 12:30 is:issue",
            "::1 is:issue",
            // The same colons inside brackets, which is how a log
            // time and an IPv6 literal are normally written. The
            // narrow key often names a field here (`[fe80`,
            // `[perf`, `[C`), so the bracket its own word opened is
            // what settles those, and a digit colon the name reader
            // joined covers the unbracketed spellings beside them.
            "query [::1] is:issue",
            "query [12:30] is:issue",
            "query [16:9] is:issue",
            "query [1:2:3] is:issue",
            "query [2020-01-01T00:00:00Z] is:issue",
            "query [T00:00] is:issue",
            "query [2001:db8::1] is:issue",
            "query [fe80::1ff:fe23:4567:890a] is:issue",
            "query [::ffff:192.168.0.1] is:issue",
            r"query [C:\x] is:issue",
            "query [perf:slow] is:issue",
            "query [bug:123] is:issue",
            "query [src/main.rs:12] is:issue",
            "query [a/b:c] is:issue",
            "query [a@b:c] is:issue",
            "query.py [::1] is:issue",
            "qu ery [::1] is:issue",
            "query - [12:30] is:issue",
            "query _ [12:30] is:issue",
            "query [perf: slow] is:issue",
            "query [perf :slow] is:issue",
            "query [ ::1 ] is:issue",
            "query [[12:30]] is:issue",
            "query [a][b:c] is:issue",
            "query [::1]:8080 is:issue",
            "query [12:30] mutation",
            "query [::1] timeout=mutation",
            "query [12:30] a=mutation{y}",
            "query .12:30 is:issue",
            "query /12:30 is:issue",
            "query @12:30 is:issue",
            r"query \12:30 is:issue",
            "query ..12:30 is:issue",
            "query[ 1:2",
            "{x=mutation",
            "12:mutation",
            "query is:issue a=mutation{y}",
            "query.py is:issue timeout=mutation{y}",
            "query, a=mutation{y}",
            "query; a=mutation{y}",
            "query & a=mutation{y}",
            "query | a=mutation{y}",
            "query ? a=mutation{y}",
            "query # a=mutation{y}",
            "query 12:30 a=mutation{y}",
            "query T00:00 a=mutation{y}",
            "query https://example.com a=mutation{y}",
            "query. x=; mutation{y}",
            "query. x=, mutation{y}",
            "query a=1 mutation{y}",
            // A colon's ordinary jobs stay ordinary in either
            // spelling, bracketed name included.
            "query[x]://mutation{y}",
            "query[ x ]://mutation{y}",
            "query[x]:8443/x",
            "query.py:8443/x",
            "query https:mutation",
        ] {
            let field = format!("q={text}");
            priced(
                &["api", "graphql", "-f", search, "-f", &field],
                Class::Read,
                1,
            );
        }
        // The hostile neighbours in both directions. A mutation
        // glued to an ordinary colon still writes through its
        // value, a bracket closed before the colon names a nested
        // component even where the component is digits, a word
        // that itself carries `query` stays nested, and a spaced
        // bracket whose colon names a field keeps its join. `=`
        // didn't move at all.
        for text in [
            "query. x=mutation{y}",
            "query. x=;mutation",
            "query.py:12",
            "query [12:mutation]",
            "query [::mutation]",
            "query [perf:mutation]",
            "query [perf: mutation]",
            "query [a/b:mutation]",
            "query .12:mutation",
            "query [12:30],mutation",
            "query [12:30]=mutation{y}",
            "query[ 1:mutation]",
            "query [x]:1",
            "query [x ]:1",
            "query [12]:1",
            "query[ 12]:1",
            "query [0]:1",
            "query [x].y:1",
            "query [[x]:1",
            "query .x:1",
            "query /x:1",
            "query .perf:slow",
            "query ]12:30 is:issue",
            "query[ x ] -:1",
            "query[ x ] (:1",
            "query[12:30]",
            "query[::1] is:issue",
            "query [query:1]",
            "query [qu!ery:1]",
            "query [src/query.py:12]",
            "query/[x:1]",
            "query [qu ery:1]",
            "query[ label:bug",
            "query [x]=1",
            "query [12]=1",
            "query .12=1",
            "query [x=1] is:issue",
        ] {
            let field = format!("q={text}");
            priced(
                &["api", "graphql", "-f", search, "-f", &field],
                Class::Write,
                1,
            );
        }
        // An ordinary colon can't supply the query a request was
        // missing, and it doesn't loosen a real key or an endpoint,
        // where the text really is a name or a parameter list.
        for field in ["x=query [12:30]", "x=query [12:query{y}]"] {
            priced(&["api", "graphql", "-f", field], Class::Write, 1);
        }
        for field in ["query [12=1", "query [::1=1", "query [perf=1"] {
            priced(
                &["api", "graphql", "-f", search, "-f", field],
                Class::Write,
                1,
            );
        }
        for endpoint in [
            "graphql;query [::1] is:issue",
            "graphql;query [12:30]",
            "graphql?query=query{x}&q=query+[::1]",
        ] {
            priced(
                &["api", "-X", "GET", endpoint, "-f", "query=query{x}"],
                Class::Write,
                1,
            );
        }
        // A benign spaced name still vouches, and the shapes the
        // reader adds cost their length: many punctuation words,
        // many colons and many unreadable assignments answer at the
        // class their short spellings get.
        priced(
            &["api", "graphql", "-f", "x=query _=query{y}"],
            Class::Read,
            1,
        );
        for (text, class) in [
            (
                format!("query {}.x=1", "- _ ( . ] ".repeat(10_000)),
                Class::Write,
            ),
            (
                format!("{}=mutation{{y}}", "- _ ( ".repeat(20_000)),
                Class::Write,
            ),
            (
                format!("{}query.py is:issue", "12:30 ".repeat(10_000)),
                Class::Read,
            ),
            ("_ =x ".repeat(10_000), Class::Read),
            (
                format!("query {}x ]=mutation{{y}}", "[ ".repeat(20_000)),
                Class::Write,
            ),
            (format!("query{} ]=1", "[a".repeat(20_000)), Class::Write),
            (
                format!("query {}is:issue", "[12:30] ".repeat(10_000)),
                Class::Read,
            ),
            (format!("query [{}:1]", "a/".repeat(20_000)), Class::Read),
        ] {
            let field = format!("q={text}");
            priced(&["api", "graphql", "-f", search, "-f", &field], class, 1);
        }
        // The colon's new parameters don't charge an admin entry
        // for a time, while punctuation alone still sends something
        // nobody can name.
        let cfg = cfg_allow("POST repos/o/r/hooks fields=name\n");
        for (endpoint, admitted) in [
            ("repos/o/r/hooks?name=12:30", true),
            ("repos/o/r/hooks?name=2020-01-01T00:00:00Z", true),
            ("repos/o/r/hooks;:x", true),
            ("https://[::1]:8443/repos/o/r/hooks", true),
            ("repos/o/r/hooks;private[ x ]:1", false),
            ("repos/o/r/hooks;private[ x ]=1", false),
            ("repos/o/r/hooks;private\u{a0}=1", false),
        ] {
            let c = classify(
                &[
                    "api".into(),
                    "-X".into(),
                    "POST".into(),
                    endpoint.into(),
                    "-f".into(),
                    "name=x".into(),
                ],
                &cfg,
            );
            assert_eq!(c.refusal.is_none(), admitted, "{endpoint:?}: {c:?}");
        }
    }

    /// A non-breaking space pasted into a filename search brought
    /// the refusal back exactly, because the word splitter knew
    /// ASCII bytes alone and the narrow key ran back over the space.
    /// Unicode spacing becomes a space for every parameter and name
    /// reader now, so the ordinary case reads and the joins keep
    /// writing.
    #[test]
    fn unicode_spacing_separates_words_without_loosening_joins() {
        let priced = |args: &[&str], class: Class, cost: u32| {
            let c = cls_argv(args);
            assert_eq!(
                (c.class, c.cost, c.refusal.is_none()),
                (class, cost, true),
                "{args:?}: {c:?}"
            );
        };
        // The set's size is pinned where its definition lives:
        // 460 points named outright, 65 controls, and the 19
        // White_Space points that aren't controls. Unassigned
        // neighbours, visible blank symbols, lost Egyptian signs
        // and phonetic combining marks stay outside it.
        assert_eq!(
            (0..=0x10ffffu32)
                .filter_map(char::from_u32)
                .filter(|c| unicode_spacing(*c))
                .count(),
            544
        );
        for c in [
            '\u{2065}',
            '\u{fff0}',
            '\u{e0000}',
            '\u{2422}',
            '\u{fffc}',
            '\u{13443}',
            '\u{13447}',
            '\u{94d}',
            '\u{301}',
            '\u{2d70}',
        ] {
            assert!(!unicode_spacing(c), "{c:?}");
        }
        let search = "query=query($q:String!){search(query:$q){nodes{id}}}";
        // The Unicode White_Space property, and beside it the
        // zero-width, bidi and blank characters pasted text carries
        // although Unicode won't call them whitespace.
        let spaces = [
            '\u{a0}',
            '\u{1680}',
            '\u{2000}',
            '\u{2003}',
            '\u{2009}',
            '\u{200a}',
            '\u{2028}',
            '\u{2029}',
            '\u{202f}',
            '\u{205f}',
            '\u{3000}',
            '\u{85}',
            '\u{200b}',
            '\u{200c}',
            '\u{200d}',
            '\u{2060}',
            '\u{feff}',
            '\u{ad}',
            '\u{61c}',
            '\u{180e}',
            // The Mongolian free variation selectors around it
            // render as nothing, so they separate words the same
            // way and keep every hostile join below.
            '\u{180b}',
            '\u{180c}',
            '\u{180d}',
            '\u{180f}',
            '\u{34f}',
            '\u{200e}',
            '\u{202b}',
            '\u{2069}',
            '\u{2800}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{e0020}',
            '\u{80}',
            '\u{2063}',
            // The astral edges: the full Egyptian format range
            // and its mirror and blanks, then the fillers and
            // spaces the other scripts name.
            '\u{13430}',
            '\u{13439}',
            '\u{1343f}',
            '\u{13440}',
            '\u{13441}',
            '\u{13442}',
            '\u{a8f9}',
            '\u{10af6}',
            '\u{1144e}',
            '\u{11945}',
            '\u{11c44}',
            '\u{11c45}',
            '\u{11f48}',
            '\u{16fe4}',
            '\u{303f}',
            '\u{1da7f}',
            '\u{1da80}',
        ];
        for u in spaces {
            for (text, class, cost) in [
                (format!("query.py{u}is:issue"), Class::Read, 1),
                (format!("Fix the query.{u}status: open"), Class::Read, 1),
                (format!("query{u}is:issue{u}mutation"), Class::Read, 1),
                // A space after the joining punctuation keeps its
                // stated price in every spelling of the space.
                (format!("query.{u}x=1"), Class::Read, 1),
                (format!("qu{u}ery=mutation{{y}}"), Class::Write, 1),
                (format!("query.{u}x=mutation{{y}}"), Class::Write, 1),
                (format!("query[{u}x{u}]=mutation{{y}}"), Class::Write, 1),
                (format!("query[ x{u}]=1"), Class::Write, 1),
                (format!("query{u}.x=1"), Class::Write, 1),
                (format!("query{u}_=mutation{{y}}"), Class::Write, 1),
                (format!("query[ x{u}]:mutation{{y}}"), Class::Write, 1),
            ] {
                let field = format!("q={text}");
                priced(&["api", "graphql", "-f", search, "-f", &field], class, cost);
            }
            let field = format!("q=query.py{u}is:issue");
            priced(
                &["api", "graphql", "--paginate", "-f", search, "-f", &field],
                Class::Read,
                10,
            );
        }
        // Mixed spacing, CRLF, percent escapes at two depths and
        // the marks that aren't letters: an em dash or an emoji
        // divides pieces the way ASCII punctuation does, while a
        // letter in any alphabet stays one.
        for (text, class) in [
            ("query.py \u{a0}\tis:issue", Class::Read),
            ("query.py\r\nis:issue", Class::Read),
            ("query.py\u{a0}\r\n\u{2003}is:issue", Class::Read),
            ("qu\u{a0}e\u{2003}ry=mutation{y}", Class::Write),
            ("query[\u{a0}x ]=1", Class::Write),
            ("query.py%C2%A0is:issue", Class::Read),
            ("query.py%25C2%25A0is:issue", Class::Read),
            ("qu%C2%A0ery=mutation{y}", Class::Write),
            ("query.py%E2%80%8Bis:issue", Class::Read),
            ("query.py\u{a0}is:issue\u{a0}mutation", Class::Read),
            ("slow\u{a0}query\u{a0}a=mutation", Class::Write),
            ("query\u{a0}a=1\u{a0}mutation", Class::Read),
            ("query[ \u{a0}]=1", Class::Write),
            ("query[\u{200b}]=1", Class::Write),
            ("_\u{a0}=mutation{y}", Class::Write),
            ("\u{a0}=1", Class::Read),
            ("query\u{2014}x=mutation{y}", Class::Write),
            ("query\u{1f600}x=mutation{y}", Class::Write),
            ("qu\u{2019}ery=mutation{y}", Class::Write),
            ("query.py \u{2014} is:issue", Class::Read),
            ("query\u{2011}x=mutation{y}", Class::Write),
            ("café is:issue", Class::Read),
            ("query.é=1", Class::Write),
            ("QUéRY=mutation{y}", Class::Read),
            // Compatibility and lookalike spellings aren't folded:
            // a fullwidth dot is soft punctuation, so its mutation
            // writes and its `=1` reads, and a Cyrillic letter in
            // the word says something else.
            ("query\u{ff0e}x=mutation{y}", Class::Write),
            ("query\u{ff0e}x=1", Class::Read),
            ("qu\u{435}ry=mutation{y}", Class::Read),
        ] {
            let field = format!("q={text}");
            priced(&["api", "graphql", "-f", search, "-f", &field], class, 1);
        }
        // Real keys and endpoints meet the same marks, which is
        // what keeps a pasted space in a field name from answering
        // differently from one in a string. The endpoint didn't
        // loosen: the same search text there still writes.
        for key in [
            "qu\u{a0}ery",
            "query\u{a0}x",
            "x\u{a0}query",
            "query.\u{a0}x",
            "query[\u{a0}x\u{a0}]",
            "query\u{2014}x",
        ] {
            let field = format!("{key}=mutation{{y}}");
            priced(
                &["api", "graphql", "-f", search, "-f", &field],
                Class::Write,
                1,
            );
            let endpoint = format!("graphql;{key}=mutation{{y}}");
            priced(
                &["api", "-X", "GET", &endpoint, "-f", "query=query{x}"],
                Class::Write,
                1,
            );
        }
        for endpoint in [
            "graphql;query.py\u{a0}is:issue",
            "graphql?qu\u{a0}ery=mutation{x}",
            "graphql\u{a0};query=mutation{x}",
            "graphql;12:30",
        ] {
            let class = if endpoint.contains("12:30") {
                Class::Read
            } else {
                Class::Write
            };
            priced(
                &["api", "-X", "GET", endpoint, "-f", "query=query{x}"],
                class,
                1,
            );
        }
        // A JSON escape carries the same character as a pasted one,
        // in a string and in a key alike, and many unicode words
        // still cost their length.
        let dir = std::env::temp_dir().join(format!("gh-paced-unicode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (at, (raw, class)) in [
            (
                r#"{"query":"query{x}","variables":{"q":"query.py\u00a0is:issue"}}"#,
                Class::Read,
            ),
            (
                r#"{"query":"query{x}","variables":{"q":"query.py\u200bis:issue"}}"#,
                Class::Read,
            ),
            (
                r#"{"query":"query{x}","variables":{"q":"qu\u00a0ery=mutation{y}"}}"#,
                Class::Write,
            ),
            (
                r#"{"query":"query{x}","variables":{"qu\u00a0ery":"mutation{y}"}}"#,
                Class::Write,
            ),
        ]
        .iter()
        .enumerate()
        {
            let input = dir.join(format!("in{at}.json"));
            std::fs::write(&input, raw).unwrap();
            priced(
                &["api", "graphql", "--input", &input.display().to_string()],
                *class,
                1,
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
        priced(
            &["api", "graphql", "-f", "x=qu\u{a0}ery=query{y}"],
            Class::Read,
            1,
        );
        for (text, class) in [
            (
                format!("{}query.py\u{a0}is:issue", "a\u{a0}".repeat(30_000)),
                Class::Read,
            ),
            (
                format!("query {}is:issue", "\u{1f600} ".repeat(10_000)),
                Class::Read,
            ),
        ] {
            let field = format!("q={text}");
            priced(&["api", "graphql", "-f", search, "-f", &field], class, 1);
        }
    }

    /// A wide segment charges for its tail without supplying the
    /// query a request was missing. Truncating a name at its first
    /// brace protects an ordinary directive, but that same
    /// truncation let an argument colon in `z=query{a(b:1)}` vouch
    /// for a read at cost one, mutation in front of the colon and
    /// all. A segment now vouches only when it ends in the word.
    #[test]
    fn a_wide_segment_charges_without_vouching() {
        let read = |args: &[&str]| {
            let c = cls_argv(args);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "{args:?}: {c:?}");
        };
        let write = |args: &[&str]| assert_eq!(cls_argv(args).class, Class::Write, "{args:?}");
        // No query key stands in any of these, whether the pieces
        // behind the word are a brace, an argument, a closed
        // selection set or plain prose, and whether the assignment
        // that follows is a colon or an `=`.
        for endpoint in [
            "graphql;z=query{a(b:1)}",
            "graphql?z=query{a(b:1)}",
            "graphql;z=query{mutation a(b:1)}",
            "graphql;z=query{mutation{y} a(b:1)}",
            "graphql;z=query{a:viewer}",
            "graphql;z=query{a=b}",
            "graphql;z=query a(b:1)",
            "graphql;z=query x=1",
            "graphql;z=slow query a=1",
            "graphql;z=query{x} a(b:1)",
            "graphql;z=query{x}a=1",
            "graphql;z=query{x}.y=1",
            "graphql;query{a(b:1)}",
            "graphql;query{x}=query{y}",
            "graphql;query x=query{y}",
            "graphql;qu ery x=query{y}",
        ] {
            write(&["api", "-X", "GET", endpoint]);
        }
        for field in [
            "x=query{a(b:1)}",
            "x=query{mutation a(b:1)}",
            "x=z query{a(b:1)}",
            "x=query x=1",
            r#"variables={"s":"query{a(b:1)}"}"#,
        ] {
            write(&["api", "graphql", "-f", field]);
        }
        let c = cls_argv(&["api", "-X", "GET", "graphql;z=query{a(b:1)}", "--paginate"]);
        assert_eq!((c.class, c.cost), (Class::Write, 10), "{c:?}");
        // The tail still answers, so a mutation behind the
        // assignment writes beside a benign query and an empty
        // endpoint tail fails closed. A snippet in a body string
        // is data beside that query when its tail says nothing.
        for endpoint in [
            "graphql;query{x}=mutation{y}",
            "graphql;query x=mutation{y}",
            "graphql;query{x}=",
            "graphql;query{x}=;mutation{y}",
            "graphql;z=query{a(b:mutation)}",
            "graphql;z=query{a:b} mutation{y}",
            "graphql;z=query.x{a:b}",
        ] {
            write(&["api", "-X", "GET", endpoint, "-f", "query=query{x}"]);
        }
        for field in ["x=query{a(b:1)}", "x=query{mutation a(b:1)}"] {
            read(&["api", "graphql", "-f", field, "-f", "query=query{x}"]);
        }
        write(&[
            "api",
            "graphql",
            "-f",
            "x=query{a(b:mutation)}",
            "-f",
            "query=query{x}",
        ]);
        // A segment that ends in the word is a name a caller
        // scattered soft marks through, and it vouches exactly as
        // the narrow spelling does. A query-shaped assignment
        // standing in the text vouches too, since its narrow key
        // is the word itself.
        for endpoint in [
            "graphql;qu ery=query{y}",
            "graphql;a.qu ery=query{y}",
            "graphql;qu ery]=query{y}",
            "graphql;q u e r y=query{y}",
            "graphql;x qu ery=query{y}",
            "graphql;z=query{a qu ery=1}",
            "graphql;z={query:1}",
        ] {
            read(&["api", "-X", "GET", endpoint]);
        }
        read(&["api", "graphql", "-f", "x=qu ery=query{y}"]);
        // Real keys aren't segments, so the benign exotic names
        // above keep reading in a field, and the documents the
        // brace rule exists for keep reading in a URL.
        read(&["api", "graphql", "-f", "query{x}=query{y}"]);
        read(&["api", "graphql", "-f", "query x=query{y}"]);
        for endpoint in [
            "graphql?query=query{x@include(if:true)}",
            "graphql?query=query{a(b:1)@include(if:true),c(d:2)}",
            "graphql?query=query{a:viewer(b:1){login}}",
            "graphql?query=query{search(query:\"a:b;c,d\",first:10){nodes{id}}}",
        ] {
            read(&["api", "-X", "GET", endpoint]);
        }
        // The two named exotic disagreements don't move, and
        // neither do a mutation in the variables in either order
        // or a colon assignment.
        read(&[
            "api",
            "-X",
            "GET",
            "graphql;qu{ery}=mutation{y}",
            "-f",
            "query=query{x}",
        ]);
        write(&[
            "api",
            "graphql",
            "-f",
            "qu{ery}=mutation{y}",
            "-f",
            "query=query{x}",
        ]);
        read(&[
            "api",
            "-X",
            "GET",
            "graphql;query x;",
            "-f",
            "query=query{x}",
        ]);
        write(&["api", "graphql?query=query{x}&variables=mutation"]);
        read(&["api", "graphql?variables=mutation&query=query{x}"]);
        write(&["api", "graphql;query:mutation{x}", "-f", "query=query{x}"]);
        read(&["api", "-X", "GET", "graphql;query:query{x}"]);
    }

    /// Digits are a port only where a path follows them. Ending the
    /// text counted too, so `hooks;private:1` rode an entry that
    /// named `name` alone while `private:1;z=2` refused, and a
    /// dotted name kept the same exemption at a separator. The
    /// comment beside the rule claimed the opposite.
    #[test]
    fn digits_without_a_path_assign_instead_of_naming_a_port() {
        let cfg = cfg_allow("POST repos/o/r/hooks fields=name\n");
        let hooks = |endpoint: &str, field: bool| {
            let mut args: Vec<String> = ["api", "-X", "POST", endpoint]
                .iter()
                .map(|s| s.to_string())
                .collect();
            if field {
                args.push("-f".into());
                args.push("name=x".into());
            }
            classify(&args, &cfg)
        };
        for endpoint in [
            "repos/o/r/hooks;private:1",
            "repos/o/r/hooks?private:1",
            "repos/o/r/hooks;private:0",
            "repos/o/r/hooks;private:123",
            "repos/o/r/hooks;private:1;z=2",
            "repos/o/r/hooks;private:1,z=2",
            "repos/o/r/hooks;private:1|z=2",
            "repos/o/r/hooks;private:1]",
            "repos/o/r/hooks;a.private:8443",
            "repos/o/r/hooks?a.private:8443&name=x",
            "repos/o/r/hooks;private:/true",
            "repos/o/r/hooks;priority:high",
            "repos/o/r/hooks?name=api.example.com:8443",
            "repos/o/r/hooks?name=localhost:8443",
            "repos/o/r/hooks?name=custom:/x",
            "repos/o/r/hooks?name=T00:00",
        ] {
            let c = hooks(endpoint, !endpoint.contains("?name="));
            assert!(c.refusal.is_some(), "{endpoint:?}: {c:?}");
            assert!(c.admin_allow.is_none(), "{endpoint:?}: {c:?}");
        }
        // The refusal names every name the entry would need, where a
        // name is one the reader will show. A host and port stands
        // whole and under its last dotted piece, so listing only
        // `api.example.com` meets a second refusal for `com`, and
        // listing both admits the classification. A real run of that
        // exact example still refuses before gh, because the target
        // check reads `?name=api.example.com:8443` as a credential
        // in the query; `classify` can't see that check.
        let refusal = hooks("repos/o/r/hooks?name=api.example.com:8443", false)
            .refusal
            .unwrap();
        assert!(refusal.contains("\"api.example.com,com\""), "{refusal}");
        for (fields, admitted) in [
            ("name,api.example.com", false),
            ("name,api.example.com,com", true),
        ] {
            let cfg = cfg_allow(&format!("POST repos/o/r/hooks fields={fields}\n"));
            let c = classify(
                &[
                    "api".into(),
                    "-X".into(),
                    "POST".into(),
                    "repos/o/r/hooks?name=api.example.com:8443".into(),
                ],
                &cfg,
            );
            assert_eq!(c.refusal.is_none(), admitted, "{fields}: {c:?}");
            assert_eq!(c.admin_allow.is_some(), admitted, "{fields}: {c:?}");
        }
        // An override spelled with digits refuses for its own
        // reason, and listing the field admits the assignment.
        assert!(hooks("repos/o/r/hooks;_method:1", true).refusal.is_some());
        let listed = cfg_allow("POST repos/o/r/hooks fields=name,priority,private\n");
        for endpoint in ["repos/o/r/hooks;private:1", "repos/o/r/hooks;priority:high"] {
            let c = classify(
                &[
                    "api".into(),
                    "-X".into(),
                    "POST".into(),
                    endpoint.into(),
                    "-f".into(),
                    "name=x".into(),
                ],
                &listed,
            );
            assert!(c.refusal.is_none(), "{endpoint:?}: {c:?}");
            assert!(c.admin_allow.is_some(), "{endpoint:?}: {c:?}");
        }
        // A path behind the digits is an authority in every shape
        // gh spells one, and a colon's other ordinary jobs don't
        // name a field either. `?private:1/x` and `?private://true`
        // are the stated limits of reading those shapes: nobody
        // here has a convention that assigns with a colon at all,
        // and an authority can't be told from a name in front of
        // one. An empty colon name stays unread beside them, since
        // `::1` has to keep running.
        for endpoint in [
            "https://api.github.com:8443/repos/o/r/hooks",
            "https://localhost:8443/repos/o/r/hooks",
            "https://[::1]:8443/repos/o/r/hooks",
            "https://[::1]/repos/o/r/hooks",
            "repos/o/r/hooks?private:1/x",
            "repos/o/r/hooks?private://true",
            "repos/o/r/hooks;:x",
            "repos/o/r/hooks?name=a:8443/x",
            "repos/o/r/hooks?name=custom://x",
            "repos/o/r/hooks?name=https:example.com/x",
            "repos/o/r/hooks?name=12:30",
            "repos/o/r/hooks?name=2020-01-01T00:00:00Z",
            "repos/o/r/hooks?name=16:9",
        ] {
            let c = hooks(endpoint, !endpoint.contains("?name="));
            assert!(c.refusal.is_none(), "{endpoint:?}: {c:?}");
            assert!(c.admin_allow.is_some(), "{endpoint:?}: {c:?}");
        }
        // The same reader prices GraphQL and search, so a colon
        // assignment doesn't disappear there for ending in digits
        // or standing in front of one slash.
        let c = cls_argv(&[
            "api",
            "-X",
            "GET",
            "graphql;query:/mutation{x}",
            "-f",
            "query=query{x}",
        ]);
        assert_eq!(c.class, Class::Write, "{c:?}");
        let c = cls_argv(&[
            "api",
            "-X",
            "GET",
            "graphql;a.query:8443&mutation",
            "-f",
            "query=query{x}",
        ]);
        assert_eq!(c.class, Class::Write, "{c:?}");
        for args in [
            &["api", "-X", "GET", "graphql;query:1"][..],
            &[
                "api",
                "-X",
                "GET",
                "https://api.github.com:8443/graphql?query=query{x}",
            ][..],
            &[
                "api",
                "-X",
                "GET",
                "https://localhost:8443/graphql?query=query{x}",
            ][..],
        ] {
            let c = cls_argv(args);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "{args:?}: {c:?}");
        }
        // The port and scheme limits, priced as they stand.
        for endpoint in ["graphql;query:1/mutation{x}", "graphql;query://mutation{x}"] {
            let c = cls_argv(&["api", "-X", "GET", endpoint, "-f", "query=query{x}"]);
            assert_eq!((c.class, c.cost), (Class::Read, 1), "{endpoint:?}: {c:?}");
        }
        let c = cls_argv(&["api", "search/issues?q=repo:o/r+label:priority:high"]);
        assert_eq!((c.class, c.cost), (Class::Search, 1), "{c:?}");
    }

    /// A preview name is a shape and nothing more. The exact limits
    /// stand here so a document can't promise that a token can't
    /// stand where a name belongs: a short hyphenated secret has
    /// the shape, and it reads at cost one.
    #[test]
    fn a_preview_shape_is_all_the_checker_proves() {
        for value in [
            "hunter2",
            "abcd1234-efgh5678-ijkl9012",
            "a",
            "v2",
            "abcdefghijklmno",
            "abcdefghijklmnopqrs",
            "aaaaaaaaaa-bbbbbbbbbb-cccccccccc",
            "a0123456789abcd",
            "inertia-preview, nebula",
        ] {
            let c = cls_argv(&["api", "user", "--preview", value]);
            assert_eq!(
                (c.class, c.cost, c.refusal.is_none()),
                (Class::Read, 1, true),
                "{value:?}: {c:?}"
            );
        }
        for value in [
            "",
            "inertia,",
            ",inertia",
            "inertia,,nebula",
            "inertia,  nebula",
            "1inertia",
            "Inertia",
            "a0123456789abcde",
            "abcdefghijklmnopqrst",
            "aaaaaaaaaa-bbbbbbbbbb-ccccccccccc",
            "api-key",
            "token",
            "inertia_preview",
            "inertia\u{7f}",
        ] {
            assert!(
                cls_argv(&["api", "user", "--preview", value])
                    .refusal
                    .is_some(),
                "{value:?}"
            );
            assert!(
                cls_argv(&["api", "user", "-p", "inertia", "--preview", value])
                    .refusal
                    .is_some(),
                "second {value:?}"
            );
        }
    }

    /// Ranges, not copies: the structural half of the long-endpoint
    /// story, since a wall clock on a hot machine can't gate it. The
    /// first superset stored the tail behind every `=` and a legal
    /// 120 KB endpoint took nearly 7 GB; here the text stands once
    /// and every parameter is a few ranges into it, however many
    /// assignments, separators or marks the endpoint spells.
    #[test]
    fn a_long_endpoint_keeps_its_text_once() {
        let endpoint = format!("user?{}", "a=".repeat(60_000));
        let read = decoded_endpoint_parameters(&endpoint).unwrap();
        assert_eq!(read.text.len(), endpoint.len());
        assert_eq!(read.parameters.len(), 60_000);
        let keys: usize = read.parameters.iter().map(|p| p.key.len()).sum();
        assert!(keys <= read.text.len(), "{keys}");
        // One parameter is ranges alone, so sixty thousand of them
        // are megabytes at most rather than the suffix behind each.
        assert!(std::mem::size_of::<EndpointParameter>() <= 80);
        assert!(read.parameters.len() * std::mem::size_of::<EndpointParameter>() < 5_000_000);
        assert!(read
            .parameters
            .iter()
            .all(|p| p.rest.as_ref().is_some_and(|r| r.end == read.text.len())));
        // The shapes with the largest constant are one enormous
        // name rather than many parameters, so they stand as one
        // set of ranges into one text however long the name is.
        // The scrubber beside this scan is where their time goes,
        // which is why ruling out a credential call no longer pays
        // for a classification of one.
        for endpoint in [
            format!("graphql;{}query]=mutation{{x}}", "a[".repeat(59_000)),
            format!("graphql;{}query=mutation{{x}}", "a.".repeat(59_000)),
            format!("graphql;{}query=mutation{{x}}", "a-".repeat(59_000)),
        ] {
            let read = decoded_endpoint_parameters(&endpoint).unwrap();
            assert_eq!(read.text.len(), endpoint.len());
            assert_eq!(read.parameters.len(), 1, "{} bytes", endpoint.len());
            let parameter = &read.parameters[0];
            assert!(parameter.key.len() <= read.text.len());
            assert!(parameter.wide_key.len() <= read.text.len());
            assert_eq!(
                parameter.rest.as_ref().map(|rest| rest.end),
                Some(read.text.len())
            );
        }
        // Every shape that used to grow a copy per occurrence still
        // answers, at the class its short spelling gets.
        for (endpoint, class) in [
            (format!("user?{}", "a=".repeat(60_000)), Class::Read),
            (format!("graphql?{}", "a=".repeat(60_000)), Class::Write),
            (
                format!("graphql?{}", "query=a&".repeat(15_000)),
                Class::Read,
            ),
            (
                format!("graphql?{}=mutation{{x}}", "?a".repeat(40_000)),
                Class::Write,
            ),
            (
                format!("graphql{}query=query{{x}}", "?".repeat(120_000)),
                Class::Read,
            ),
            (format!("graphql{}", ";a".repeat(60_000)), Class::Write),
            (format!("graphql?{}", "=".repeat(120_000)), Class::Write),
            (format!("graphql?x{}", ":a".repeat(60_000)), Class::Write),
            (
                format!("graphql?{}query=mutation{{x}}", "a.".repeat(60_000)),
                Class::Write,
            ),
            (format!("{}user", "api/".repeat(30_000)), Class::Read),
            (format!("user/{}2f", "%25".repeat(40_000)), Class::Read),
            (
                format!("graphql;qu{}ery=mutation{{x}}", " ".repeat(60_000)),
                Class::Write,
            ),
            (format!("graphql;{}", "a ".repeat(30_000)), Class::Write),
            // Many assignments and one long bracketed name, at the
            // classes their short spellings get. Both were squares
            // in the scrubber the scan runs beside this one: a scan
            // of the suffix behind every colon, and a copy of the
            // remainder behind every component of the name. The
            // suite's own runtime holds them, since a clock on a
            // hot machine can't.
            (
                format!("graphql;{}query=query{{x}}", "12:30;".repeat(8_000)),
                Class::Read,
            ),
            (
                format!("graphql;{}query=query{{x}}", "token=expired;".repeat(4_000)),
                Class::Read,
            ),
            (
                format!("graphql;{}query]=mutation{{x}}", "a[".repeat(8_000)),
                Class::Write,
            ),
            (
                format!("graphql;query{}", "\"".repeat(60_000)),
                Class::Write,
            ),
        ] {
            let c = cls_argv(&["api", &endpoint]);
            assert_eq!(c.class, class, "{} bytes: {c:?}", endpoint.len());
        }
        // Many fields and many endpoints are linear in the same way.
        let mut args: Vec<String> = vec!["api".into(), "graphql".into()];
        for at in 0..5_000 {
            args.push("-f".into());
            args.push(format!("x{at}=1"));
        }
        args.push("-f".into());
        args.push("query=query{x}".into());
        assert_eq!(classify(&args, &Config::default()).class, Class::Read);
        // A body string's words are the same question. The name
        // reader walks a segment's words once and each glued value
        // ends at the whitespace the next such assignment needs, so
        // many words, many qualifiers and many bracket tags answer
        // at the class their short spellings get.
        for (text, class) in [
            (
                format!("{}query.py is:issue", "a ".repeat(30_000)),
                Class::Read,
            ),
            ("query is:issue ".repeat(8_000), Class::Read),
            ("query a=1 ".repeat(8_000), Class::Read),
            (
                format!("query {}is:issue", "[a] ".repeat(20_000)),
                Class::Read,
            ),
            (format!("query {}=1", ".a ".repeat(20_000)), Class::Write),
            (
                format!("{}qu ery=mutation{{y}}", "a ".repeat(30_000)),
                Class::Write,
            ),
        ] {
            let field = format!("q={text}");
            let c = cls_argv(&["api", "graphql", "-f", "query=query{x}", "-f", &field]);
            assert_eq!(c.class, class, "{} bytes: {c:?}", text.len());
        }
    }

    /// A long endpoint is linear with a large constant, and the
    /// wrapper used to pay that constant three times on an ordinary
    /// call: the credential check before alias resolution, the
    /// pre-snapshot reading, and the snapshot reading that has to
    /// decide. The count stands here rather than a clock, since a
    /// hot machine can't gate a duration and the work is the point.
    #[test]
    fn an_ordinary_line_is_not_classified_to_rule_out_a_credential() {
        let calls = || CLASSIFY_CALLS.with(|calls| calls.get());
        let reset = || CLASSIFY_CALLS.with(|calls| calls.set(0));
        let cfg = Config::default();
        reset();
        let endpoint = format!("graphql;{}query]=mutation{{x}}", "a[".repeat(59_000));
        assert!(!is_git_credential(
            &["api".into(), "-X".into(), "GET".into(), endpoint],
            &cfg
        ));
        assert_eq!(calls(), 0, "an ordinary endpoint was classified");
        // A name that merely holds the word isn't the command word.
        assert!(!is_git_credential(
            &["api".into(), "repos/o/git-credential".into()],
            &cfg
        ));
        assert_eq!(calls(), 0);
        // Where the word stands, the classifier still decides: a
        // credential call is one, and a store or an endpoint that
        // happens to carry the word as its own argument isn't.
        assert!(is_git_credential(
            &[
                "auth".into(),
                "git-credential".into(),
                "--help=false".into(),
                "get".into()
            ],
            &cfg
        ));
        assert_eq!(calls(), 1);
        assert!(!is_git_credential(
            &["auth".into(), "git-credential".into(), "store".into()],
            &cfg
        ));
        assert!(!is_git_credential(
            &["api".into(), "git-credential".into()],
            &cfg
        ));
        assert_eq!(calls(), 3);
    }

    /// The stack that decodes a segment reaches the fixed point the
    /// naive whole-string rounds reached, over generated spellings
    /// rather than the few somebody thought of.
    #[test]
    fn a_decoded_segment_matches_the_naive_rounds() {
        fn naive(segment: &str) -> Vec<u8> {
            let mut current = segment.as_bytes().to_vec();
            loop {
                let mut next = Vec::new();
                let mut at = 0;
                while at < current.len() {
                    if current[at] == b'%' {
                        if let Some(byte) = hex_byte(&current[at + 1..]) {
                            next.push(byte);
                            at += 3;
                            continue;
                        }
                    }
                    next.push(current[at]);
                    at += 1;
                }
                if next == current {
                    return current;
                }
                current = next;
            }
        }
        let pieces = [
            "%", "%2", "%25", "%32", "%66", "2f", "%2f", "a", "%%", "%zz", "5", "%252f", "query",
            "%00", "é",
        ];
        let mut state = 0x1234_5678u32;
        let mut next = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as usize
        };
        for _ in 0..2_000 {
            let segment: String = (0..next() % 12)
                .map(|_| pieces[next() % pieces.len()])
                .collect();
            assert_eq!(
                fully_decoded_segment(&segment),
                naive(&segment),
                "{segment:?}"
            );
        }
        for segment in ["%25%32%66", "%%32f", "%2%66", "%2525252f", "graphq%6c", "%"] {
            assert_eq!(
                fully_decoded_segment(segment),
                naive(segment),
                "{segment:?}"
            );
        }
        // The overlapping suffixes of a standard key answer as the
        // exact-component reading of each suffix on its own does.
        for text in [
            "a?query",
            "query.x",
            "a.query[",
            "qu ery",
            "x/query/y",
            "é.query",
            "query.é",
            "a...query",
            "!!!",
            "123query",
            "a@query",
            "query]",
        ] {
            let keys = SuffixKeys::new(text);
            for start in 0..=text.len() {
                if !text.is_char_boundary(start) {
                    continue;
                }
                let suffix = &text[start..];
                let components: Vec<&str> = suffix
                    .split([
                        '.', '[', ']', '/', '\\', '@', ':', ';', ',', '|', '&', '?', '#', '=',
                    ])
                    .collect();
                let want = query_key_from(
                    components.iter().any(|c| component_is_query(c)),
                    suffix.contains('['),
                    components
                        .iter()
                        .rev()
                        .find(|c| component_material(c))
                        .is_some_and(|c| component_is_query(c)),
                    suffix.bytes().any(|b| b.is_ascii_alphanumeric()),
                );
                assert_eq!(keys.at(start), want, "{text:?} at {start}");
            }
        }
    }

    /// One inventory, checked against the commands the classifier
    /// itself prices. A read added to `read_subs` without a line in
    /// the priced table would quietly get the broad table back, and
    /// a letter listed there that the broad table doesn't give the
    /// command would stop the priced scan at a letter the target
    /// parser reads as a boolean.
    #[test]
    fn the_priced_inventory_covers_every_priced_command() {
        let mut priced: Vec<String> = [
            "browse",
            "credits",
            "status",
            "extension search",
            "skill search",
            "codespace ports",
            "issue artifact list",
            "issue artifact view",
            "issue artifact download",
            "repo autolink list",
            "repo autolink view",
            "repo deploy-key list",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        for family in ROOT {
            for sub in read_subs(family.name) {
                priced.push(format!("{} {sub}", family.name));
            }
        }
        priced.sort();
        priced.dedup();
        let mut listed: Vec<String> = crate::guard::PRICED_SHORT_VALUES
            .iter()
            .map(|(c, _)| c.to_string())
            .collect();
        listed.sort();
        assert_eq!(listed, priced);
        for command in &priced {
            let c = cls(command);
            assert_eq!(&c.command, command, "{command}: {c:?}");
            let letters =
                crate::guard::priced_short_values(&c).expect("a priced command is listed");
            for letter in letters.chars() {
                assert!(
                    crate::guard::short_takes_value(&c, letter),
                    "{command}: -{letter} stops the priced scan but the broad table doesn't give it a value"
                );
            }
        }
        // The search family answers as a family, and a write has no
        // priced inventory at all.
        assert_eq!(
            crate::guard::priced_short_values(&cls("search issues x")),
            Some("Lqt")
        );
        assert_eq!(crate::guard::priced_short_values(&cls("pr create")), None);
    }
}
