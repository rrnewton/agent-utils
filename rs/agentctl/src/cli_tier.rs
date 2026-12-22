//! The `adv` tier: one table, and the prescan that canonicalises it.
//!
//! The parser still owns every command exactly where it always did.
//! Nesting the moved commands for real would mean splitting enums
//! whose irregularities matter — clap's global propagation beside
//! `restore-teams`' repeatable local `--registry`, bare `tabs` with
//! flags and verbs on one command, `services`' own globals, `chat`
//! with its help subcommand disabled and a real `help` verb, and
//! `alarm`'s positional verbs. A prescan after `-C` keeps one parser,
//! which is also what makes the old spellings trivially keep working:
//! `adv ops watch` becomes `watch` before anything else reads it, and
//! `watch` itself passes through untouched.
//!
//! The table below drives the prescan, the `adv` listings and prefix
//! matching, and a CLI test holds it to the real parser, so a new
//! command fails that test until somebody decides which tier it
//! belongs to. Internal readers of somebody else's command line —
//! the lock report, services discovery, a headless unit a relaunch
//! would preserve — canonicalise through this same table rather than keeping a second copy of it. The lean hook
//! deliberately doesn't: prefixes don't belong in a security hook,
//! so it names the two exact `adv` forms it allows.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt as _;

/// One `adv` group: its name, its heading and summary, and its
/// verbs in display order. The chat group's verbs are chat
/// subcommands; every other group's are top-level commands.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct TierGroup {
    pub(crate) name: &'static str,
    pub(crate) heading: &'static str,
    pub(crate) summary: &'static str,
    pub(crate) verbs: &'static [&'static str],
}

/// The five groups, in the order `agentctl adv` lists them. They start
/// with different letters, so one letter names a group today, but
/// nothing here depends on that.
pub(crate) const TIERS: &[TierGroup] = &[
    TierGroup {
        name: "delivery",
        heading: "Delivery evidence",
        summary: "Delivery evidence: where a sent prompt ended, and the queues behind it.",
        verbs: &[
            "failed", "queue", "receipt", "prompts", "answer", "cancel", "requests", "pacing",
        ],
    },
    TierGroup {
        name: "session",
        heading: "Naming internals",
        summary: "Naming internals: pinning an agent to its pane, session, profile and slot.",
        verbs: &[
            "anchor",
            "promote",
            "bind-session",
            "bind-profile",
            "rebind-slot",
        ],
    },
    TierGroup {
        name: "ops",
        heading: "Operations",
        summary: "Operations: watchers, tabs, services, units and the running host.",
        verbs: &[
            "watch",
            "watch-agents",
            "tabs",
            "health",
            "services",
            "install-units",
            "turnover",
            "run-headless",
            "shutdown",
            "redact",
            "kill-pid",
            "migrate",
            "migrate-layout",
            "retire-stale-registration",
            "strict-check",
            "strict-resume",
            "trampoline",
        ],
    },
    TierGroup {
        name: "recovery",
        heading: "Recovery",
        summary: "Recovery: bringing teams and agents back after an outage.",
        verbs: &[
            "restore",
            "restore-teams",
            "team",
            "recovery",
            "start-recovery",
            "takeover",
            "handback",
            "handover",
            "reset",
            "repair",
        ],
    },
    TierGroup {
        name: "chat",
        heading: "Chat administration",
        summary: "Chat administration: the bridge service, its grants, bindings and recovery.",
        verbs: &[
            "init",
            "grant",
            "grants",
            "revoke",
            "grant-limit",
            "retry-checkpoint-gap",
            "retry-boundary-gap",
            "accept-checkpoint-boundary",
            "repoint",
            "health",
            "latency",
            "jam",
            "inspect",
            "stranded",
            "settle",
            "retire",
            "late-blocks",
            "held",
            "alarm",
            "publish",
            "open-thread",
            "bindings",
            "unbind",
            "rebind-thread",
            "binding-health",
            "tick",
            "run",
            "migrate-state",
            "deregister",
            "launch",
        ],
    },
];

/// The chat verbs that stay in `chat --help`: the reply loop and the
/// reads around it, the real `help` command, and the guides. A guide
/// you have to know `adv` to find isn't a guide.
pub(crate) const CHAT_TOP: &[&str] = &[
    "reply",
    "sent",
    "thread",
    "status",
    "history",
    "context",
    "close",
    "help",
    "quickstart",
    "userguide",
];

/// The summary the top level shows for `adv`, which the parser has no
/// subcommand to take one from.
pub(crate) const ADV_SUMMARY: &str =
    "Advanced commands in five groups: delivery, session, ops, recovery and chat administration.";

/// The group `name` names exactly, if any.
pub(crate) fn group(name: &str) -> Option<&'static TierGroup> {
    TIERS.iter().find(|tier| tier.name == name)
}

/// Whether the parser would read `value` as an option rather than a
/// value. There's no negative-number option here, so `-1` is a value
/// the other edition accepts, and it's one these scans accept too.
pub(crate) fn option_like(value: &[u8]) -> bool {
    let negative = value.first() == Some(&b'-')
        && (value.get(1).is_some_and(u8::is_ascii_digit)
            || (value.get(1) == Some(&b'.') && value.get(2).is_some_and(u8::is_ascii_digit)));
    value.len() > 1 && value[0] == b'-' && !negative
}

/// What the prescan made of a command line (the program name isn't in
/// it). Anything the scan can't place passes through, so the parser
/// reports it itself rather than the scan guessing.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Scan {
    /// Run the line as written, with a deprecation note when it used
    /// an old spelling the scan could place.
    Pass(Option<String>),
    /// Run this line instead: an `adv` command, or a `help adv …`
    /// target, spelled the way the parser already owns it.
    Rewrite(Vec<OsString>),
    /// Print a listing and exit 0: every group, or one group by name.
    /// `globals` are the globals that stood before `adv` (or before
    /// `help`), kept so the caller can hold them to the real parser
    /// first; a listing is no reason to accept a global clap refuses.
    Listing {
        group: Option<&'static str>,
        globals: Vec<OsString>,
    },
    /// A usage error inside `adv`, exit 2, with nothing on standard
    /// output. The text is the whole line, `agentctl:` included.
    Error(String),
}

/// The alias note to print, if any. It goes to standard error and
/// only when that's a terminal, because callers that capture both
/// streams would break on a note they never asked for. Standard
/// output never carries anything extra, terminal or not.
pub(crate) fn note_to_print(note: Option<&str>, stderr_is_terminal: bool) -> Option<&str> {
    note.filter(|_| stderr_is_terminal)
}

/// The command word at or after `start`, with the known globals
/// before it kept exactly as they stood. `None` when the scan can't
/// place the command: help, version or `--userguide` standing first,
/// an unknown option, a value that's missing, `-C` where only
/// globals may stand, or a `--` where a command would go. That last
/// one matters: clap refuses a double dash with no positional to
/// take what follows, so dropping it here would run `-- adv ops
/// watch` while `-- watch` still earned clap's error. The whole
/// line goes to clap instead, `adv`, `help adv` and aliases alike,
/// which is what the other edition's scan does with it too.
fn placed_command(
    arguments: &[OsString],
    mut index: usize,
    top_level: bool,
) -> Option<(usize, Vec<OsString>)> {
    let value_options: Vec<&str> = crate::cli::GLOBAL_VALUE_OPTIONS
        .iter()
        .copied()
        .filter(|option| top_level || *option != "--chdir")
        .collect();
    let mut kept = Vec::new();
    while index < arguments.len() {
        let token = arguments[index].to_str()?;
        if token == "--" {
            return None;
        }
        if matches!(token, "-h" | "--help" | "-V" | "--version" | "--userguide") {
            // The parser answers these itself and never reaches a
            // command behind one, so the scan doesn't either.
            return None;
        }
        if token == "--show-tokens" {
            kept.push(arguments[index].clone());
            index += 1;
            continue;
        }
        if top_level && token == "-C" {
            let value = arguments.get(index + 1)?;
            if option_like(value.as_os_str().as_bytes()) {
                return None;
            }
            kept.extend_from_slice(&arguments[index..index + 2]);
            index += 2;
            continue;
        }
        if top_level && token.starts_with("-C") && token.len() > 2 {
            // `-CDIR` and `-C=DIR` carry the directory in the token.
            kept.push(arguments[index].clone());
            index += 1;
            continue;
        }
        if value_options.contains(&token) {
            let value = arguments.get(index + 1)?;
            if option_like(value.as_os_str().as_bytes()) {
                return None;
            }
            kept.extend_from_slice(&arguments[index..index + 2]);
            index += 2;
            continue;
        }
        if token
            .split_once('=')
            .is_some_and(|(name, _)| value_options.contains(&name))
        {
            kept.push(arguments[index].clone());
            index += 1;
            continue;
        }
        if token.starts_with('-') && token != "-" {
            return None;
        }
        return Some((index, kept));
    }
    None
}

/// What a token named at one level of `adv`, when it named nothing
/// the scan may act on.
#[derive(Debug, Eq, PartialEq)]
enum Unresolved<'a> {
    Ambiguous(Vec<&'a str>),
    Unknown,
}

/// The name `token` names among `names`, by exact name or by
/// unambiguous prefix. An exact name always wins over a longer name
/// it prefixes — `watch`, `migrate`, `restore`, `grant` and `retire`
/// all sit beside longer siblings, and a rule that made `adv ops
/// watch` ambiguous would punish the person who typed the whole word.
/// Candidates keep table order, so an error lists them the way the
/// listing does.
fn resolve<'a>(token: &str, names: &[&'a str]) -> Result<&'a str, Unresolved<'a>> {
    if let Some(name) = names.iter().find(|name| **name == token) {
        return Ok(name);
    }
    let candidates: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| name.starts_with(token))
        .collect();
    match candidates.as_slice() {
        [name] => Ok(name),
        [] => Err(Unresolved::Unknown),
        _ => Err(Unresolved::Ambiguous(candidates)),
    }
}

/// The group `word` names by exact name or unambiguous prefix, for
/// a reader that has to look inside `adv` before the prescan runs:
/// the refusal lists, whose names the parser doesn't have and the
/// tier table therefore can't list either.
pub(crate) fn resolved_group(word: &str) -> Option<&'static TierGroup> {
    let names: Vec<&str> = TIERS.iter().map(|tier| tier.name).collect();
    group(resolve(word, &names).ok()?)
}

fn ambiguous(token: &str, scope: &str, candidates: &[&str]) -> Scan {
    Scan::Error(format!(
        "agentctl: ambiguous adv prefix '{token}' in '{scope}': {}",
        candidates.join(", ")
    ))
}

fn unexpected(token: &str, scope: &str) -> Scan {
    Scan::Error(format!(
        "agentctl: unexpected '{token}' inside '{scope}'; global options go before 'adv' or \
         after the full command"
    ))
}

/// The word inside `adv` at `index`, or the scan that ends the line
/// there: nothing, a help flag, or an option in the middle. Globals
/// work before `adv` and after the full verb, as they work before and
/// after a command today; the middle isn't a third position, because
/// a shape the scan can't place must reach an error rather than
/// running from the wrong registry.
fn adv_word(
    arguments: &[OsString],
    index: usize,
    scope: &str,
    listing: Option<&'static str>,
    globals: &[OsString],
) -> Result<String, Scan> {
    let listed = || Scan::Listing {
        group: listing,
        globals: globals.to_vec(),
    };
    let Some(word) = arguments.get(index) else {
        return Err(listed());
    };
    let word = word.to_string_lossy().into_owned();
    if word == "-h" || word == "--help" {
        // As the parser has it, the help flag answers where it
        // stands, whatever follows it.
        return Err(listed());
    }
    if word.starts_with('-') && word != "-" {
        return Err(unexpected(&word, scope));
    }
    Ok(word)
}

/// An `adv` command with `prefix` already kept before it: the group,
/// then the verb inside that group, each by exact name or prefix,
/// then the tail exactly as written. The tail is never read here, so
/// a verb's own options, a `--` and prompt text spelling `adv` all
/// reach the parser untouched. `globals` is `prefix` without a
/// `help` word, for a listing to be judged against.
fn adv_command(
    arguments: &[OsString],
    index: usize,
    mut prefix: Vec<OsString>,
    globals: &[OsString],
) -> Scan {
    let word = match adv_word(arguments, index, "adv", None, globals) {
        Ok(word) => word,
        Err(scan) => return scan,
    };
    let names: Vec<&str> = TIERS.iter().map(|tier| tier.name).collect();
    let name = match resolve(&word, &names) {
        Ok(name) => name,
        Err(Unresolved::Ambiguous(candidates)) => return ambiguous(&word, "adv", &candidates),
        Err(Unresolved::Unknown) => {
            return Scan::Error(format!(
                "agentctl: unknown adv group '{word}' (groups: {})",
                names.join(", ")
            ));
        }
    };
    let tier = group(name).expect("a resolved group is in the table");
    let scope = format!("adv {}", tier.name);
    let word = match adv_word(arguments, index + 1, &scope, Some(tier.name), globals) {
        Ok(word) => word,
        Err(scan) => return scan,
    };
    let verb = match resolve(&word, tier.verbs) {
        Ok(verb) => verb,
        Err(Unresolved::Ambiguous(candidates)) => return ambiguous(&word, &scope, &candidates),
        Err(Unresolved::Unknown) => {
            return Scan::Error(format!(
                "agentctl: unknown adv command '{word}' in '{scope}' (run 'agentctl {scope}' to \
                 list its commands)"
            ));
        }
    };
    if tier.name == "chat" {
        prefix.push(OsString::from("chat"));
    }
    prefix.push(OsString::from(verb));
    prefix.extend_from_slice(&arguments[index + 2..]);
    Scan::Rewrite(prefix)
}

fn alias_note(old: &str, new: &str) -> String {
    format!(
        "agentctl: note: 'agentctl {old}' is now 'agentctl {new}'; the old spelling still works"
    )
}

/// The note an old top-level spelling earns, when `command` moved.
/// Chat verbs aren't top-level names, so `health` here is the
/// operations command and never the bridge read.
fn top_level_note(command: &str) -> Option<String> {
    TIERS
        .iter()
        .filter(|tier| tier.name != "chat")
        .find(|tier| tier.verbs.contains(&command))
        .map(|tier| alias_note(command, &format!("adv {} {command}", tier.name)))
}

/// The note an old `chat <verb>` spelling earns. Globals may stand
/// between `chat` and its verb where the parser allows them there, so
/// the scan walks past those and no further: `chat help health` names
/// a topic rather than running health, and a shape it can't place
/// earns nothing, because the parser is about to refuse it itself.
fn chat_note(arguments: &[OsString], index: usize) -> Option<String> {
    let (index, _) = placed_command(arguments, index, false)?;
    let verb = arguments[index].to_str()?;
    group("chat")
        .expect("the chat group")
        .verbs
        .contains(&verb)
        .then(|| alias_note(&format!("chat {verb}"), &format!("adv chat {verb}")))
}

/// Read one command line, without its program name, after `-C` has
/// run. Only the command word is ever judged here, which is what
/// keeps a value spelling `adv`, prompt text after `--` and `-C adv`
/// out of the tier's reach: none of those words stands where a
/// command stands. Prefixes work inside `adv` and nowhere else, so a
/// top-level prefix reaches the parser's own refusal as it does
/// today, and hidden protocol doesn't move at all.
pub(crate) fn scan(arguments: &[OsString]) -> Scan {
    let Some((index, prefix)) = placed_command(arguments, 0, true) else {
        return Scan::Pass(None);
    };
    let Some(command) = arguments[index].to_str() else {
        return Scan::Pass(None);
    };
    match command {
        "adv" => adv_command(arguments, index + 1, prefix.clone(), &prefix),
        "help" => {
            // Clap's help subcommand knows no `adv`, so the target is
            // canonicalised the same way a command is: a listing for
            // a bare group, and the parser's own help for a verb.
            // Only an `adv` standing immediately after `help` is this
            // scan's, though, because clap treats every remaining
            // token as a subcommand name. Skipping globals here made
            // `help --registry /r adv ops` a listing while the same
            // line with a verb still errored; both are clap's now.
            // Any other target is clap's too, an old spelling
            // included, and asking for help earns no deprecation note.
            if arguments.get(index + 1).and_then(|word| word.to_str()) != Some("adv") {
                return Scan::Pass(None);
            }
            let mut rewritten = prefix.clone();
            rewritten.push(OsString::from("help"));
            adv_command(arguments, index + 2, rewritten, &prefix)
        }
        "chat" => Scan::Pass(chat_note(arguments, index + 1)),
        _ => Scan::Pass(top_level_note(command)),
    }
}

/// One line somebody else's argv carries, canonicalised for a reader
/// that classifies it rather than running it: the lock report,
/// services discovery, and the proof of a headless unit a relaunch
/// would preserve. `None` for a listing or a usage error, because
/// neither ran a command, and a prefixed spelling either comes back
/// whole or names nothing — an unproved token is never echoed.
pub(crate) fn canonical_arguments(arguments: &[String]) -> Option<Vec<String>> {
    let words: Vec<OsString> = arguments.iter().map(OsString::from).collect();
    let line = match scan(&words) {
        Scan::Pass(_) => return Some(arguments.to_vec()),
        Scan::Rewrite(line) => line,
        Scan::Listing { .. } | Scan::Error(_) => return None,
    };
    line.into_iter()
        .map(|word| word.into_string().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanned(arguments: &[&str]) -> Scan {
        let words: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        scan(&words)
    }

    fn rewritten(arguments: &[&str]) -> Vec<String> {
        match scanned(arguments) {
            Scan::Rewrite(line) => line
                .iter()
                .map(|word| word.to_string_lossy().into_owned())
                .collect(),
            other => panic!("{arguments:?} did not rewrite: {other:?}"),
        }
    }

    fn words(arguments: &[&str]) -> Vec<String> {
        arguments.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn an_exact_name_wins_and_a_prefix_never_guesses() {
        // Every name that prefixes a sibling, typed whole.
        for (arguments, expected) in [
            (vec!["adv", "ops", "watch"], vec!["watch"]),
            (
                vec!["adv", "ops", "migrate", "lane"],
                vec!["migrate", "lane"],
            ),
            (vec!["adv", "recovery", "restore"], vec!["restore"]),
            (vec!["adv", "chat", "grant"], vec!["chat", "grant"]),
            (vec!["adv", "chat", "retire"], vec!["chat", "retire"]),
            // `retire` is exact in chat and a plain prefix in ops,
            // where nothing else starts that way.
            (
                vec!["adv", "ops", "retire"],
                vec!["retire-stale-registration"],
            ),
        ] {
            assert_eq!(rewritten(&arguments), words(&expected), "{arguments:?}");
        }
        // One ambiguous prefix in each group, candidates in table
        // order, and the group level itself.
        for (arguments, expected) in [
            (
                vec!["adv", "delivery", "r"],
                "agentctl: ambiguous adv prefix 'r' in 'adv delivery': receipt, requests",
            ),
            (
                vec!["adv", "session", "b"],
                "agentctl: ambiguous adv prefix 'b' in 'adv session': bind-session, bind-profile",
            ),
            (
                vec!["adv", "ops", "w"],
                "agentctl: ambiguous adv prefix 'w' in 'adv ops': watch, watch-agents",
            ),
            (
                vec!["adv", "rec", "res"],
                "agentctl: ambiguous adv prefix 'res' in 'adv recovery': restore, restore-teams, reset",
            ),
            (
                vec!["adv", "chat", "gra"],
                "agentctl: ambiguous adv prefix 'gra' in 'adv chat': grant, grants, grant-limit",
            ),
            (
                vec!["adv", "bogus"],
                "agentctl: unknown adv group 'bogus' (groups: delivery, session, ops, recovery, chat)",
            ),
            (
                vec!["adv", "recovery", "bogus"],
                "agentctl: unknown adv command 'bogus' in 'adv recovery' (run 'agentctl adv recovery' to list its commands)",
            ),
            // A command that stayed at the top isn't in a group, and
            // neither is hidden protocol.
            (
                vec!["adv", "ops", "status"],
                "agentctl: unknown adv command 'status' in 'adv ops' (run 'agentctl adv ops' to list its commands)",
            ),
            (
                vec!["adv", "chat", "graceful-stop-main"],
                "agentctl: unknown adv command 'graceful-stop-main' in 'adv chat' (run 'agentctl adv chat' to list its commands)",
            ),
        ] {
            assert_eq!(
                scanned(&arguments),
                Scan::Error(expected.to_owned()),
                "{arguments:?}"
            );
        }
        // The five groups can't collide today, so the group level's
        // ambiguity is proved on names that do.
        assert_eq!(
            resolve("re", &["recovery", "reports"]),
            Err(Unresolved::Ambiguous(vec!["recovery", "reports"]))
        );
    }

    #[test]
    fn bare_groups_and_help_flags_list_the_same_thing() {
        // A listing carries only the globals that stood before `adv`
        // or before `help`, since those still have to meet the real
        // parser; the `help` word itself isn't one of them.
        for (arguments, group, globals) in [
            (vec!["adv"], None, vec![]),
            (vec!["adv", "-h"], None, vec![]),
            (vec!["adv", "--help"], None, vec![]),
            (vec!["adv", "ops"], Some("ops"), vec![]),
            (vec!["adv", "ops", "--help"], Some("ops"), vec![]),
            (vec!["adv", "r"], Some("recovery"), vec![]),
            (vec!["adv", "c"], Some("chat"), vec![]),
            (
                vec!["--registry", "/r", "adv"],
                None,
                vec!["--registry", "/r"],
            ),
            (
                vec!["--term-backend", "bogus", "adv", "ops", "--help"],
                Some("ops"),
                vec!["--term-backend", "bogus"],
            ),
            (vec!["help", "adv"], None, vec![]),
            (vec!["help", "adv", "ops"], Some("ops"), vec![]),
            (vec!["help", "adv", "o", "--help"], Some("ops"), vec![]),
            (
                vec!["--registry", "/r", "help", "adv", "ops"],
                Some("ops"),
                vec!["--registry", "/r"],
            ),
        ] {
            assert_eq!(
                scanned(&arguments),
                Scan::Listing {
                    group,
                    globals: globals.iter().map(OsString::from).collect(),
                },
                "{arguments:?}"
            );
        }
        // A verb under `help` becomes the parser's own help target,
        // prefixes and deeper verbs included.
        for (arguments, expected) in [
            (vec!["help", "adv", "ops", "watch"], vec!["help", "watch"]),
            (
                vec!["help", "adv", "recovery", "team", "act"],
                vec!["help", "team", "act"],
            ),
            (
                vec!["help", "adv", "c", "hea"],
                vec!["help", "chat", "health"],
            ),
            (
                vec!["--registry", "/r", "help", "adv", "ops", "tabs"],
                vec!["--registry", "/r", "help", "tabs"],
            ),
        ] {
            assert_eq!(rewritten(&arguments), words(&expected), "{arguments:?}");
        }
    }

    #[test]
    fn globals_keep_their_positions_and_the_tail_is_never_read() {
        for (arguments, expected) in [
            // Before `adv`, in every spelling the parser takes there,
            // and after the full verb.
            (
                vec!["--registry", "/r", "adv", "ops", "watch", "--once"],
                vec!["--registry", "/r", "watch", "--once"],
            ),
            (
                vec!["adv", "ops", "watch", "--registry", "/r", "--once"],
                vec!["watch", "--registry", "/r", "--once"],
            ),
            (
                vec![
                    "--show-tokens",
                    "--tmux-socket=s",
                    "adv",
                    "chat",
                    "run",
                    "--state",
                    "/s",
                ],
                vec![
                    "--show-tokens",
                    "--tmux-socket=s",
                    "chat",
                    "run",
                    "--state",
                    "/s",
                ],
            ),
            (
                vec!["-C", "adv", "adv", "ops", "watch"],
                vec!["-C", "adv", "watch"],
            ),
            // The families, intact: bare tabs with its flags, services'
            // own globals after services, repeatable registry filters,
            // team act two levels down, alarm's positional.
            (
                vec!["adv", "ops", "tabs", "--dry-run"],
                vec!["tabs", "--dry-run"],
            ),
            (
                vec![
                    "adv",
                    "ops",
                    "services",
                    "--root",
                    "/root",
                    "--systemctl",
                    "/bin/s",
                    "list",
                ],
                vec![
                    "services",
                    "--root",
                    "/root",
                    "--systemctl",
                    "/bin/s",
                    "list",
                ],
            ),
            (
                vec![
                    "adv",
                    "recovery",
                    "restore-teams",
                    "--registry",
                    "/a",
                    "--registry",
                    "/b",
                ],
                vec!["restore-teams", "--registry", "/a", "--registry", "/b"],
            ),
            (
                vec!["adv", "recovery", "team", "act", "--incident", "i", "facts"],
                vec!["team", "act", "--incident", "i", "facts"],
            ),
            (
                vec!["adv", "chat", "alarm", "ack"],
                vec!["chat", "alarm", "ack"],
            ),
            // A tail that spells the tier is text, not a command.
            (
                vec!["adv", "delivery", "cancel", "lane", "adv"],
                vec!["cancel", "lane", "adv"],
            ),
        ] {
            assert_eq!(rewritten(&arguments), words(&expected), "{arguments:?}");
        }
        // The middle isn't a third position for a global.
        for (arguments, expected) in [
            (
                vec!["adv", "--registry", "/r", "ops", "watch"],
                "agentctl: unexpected '--registry' inside 'adv'; global options go before 'adv' or after the full command",
            ),
            (
                vec!["adv", "ops", "--registry", "/r", "watch"],
                "agentctl: unexpected '--registry' inside 'adv ops'; global options go before 'adv' or after the full command",
            ),
            (
                vec!["adv", "ops", "-C", "/other", "watch"],
                "agentctl: unexpected '-C' inside 'adv ops'; global options go before 'adv' or after the full command",
            ),
            (
                vec!["help", "adv", "--registry", "/r"],
                "agentctl: unexpected '--registry' inside 'adv'; global options go before 'adv' or after the full command",
            ),
        ] {
            assert_eq!(
                scanned(&arguments),
                Scan::Error(expected.to_owned()),
                "{arguments:?}"
            );
        }
    }

    #[test]
    fn only_the_command_word_is_judged() {
        // A value, a directory and prompt text may all spell `adv`,
        // and a shape the scan can't place belongs to the parser.
        for arguments in [
            vec!["--registry", "adv", "list"],
            vec!["--registry=adv", "list"],
            vec!["-C", "adv", "list"],
            vec!["-Cadv", "list"],
            vec!["send", "lane", "--", "adv", "ops", "watch"],
            vec!["send", "adv", "hello"],
            vec!["--help", "adv", "ops", "watch"],
            vec!["-h", "adv"],
            vec!["--version", "adv"],
            vec!["--userguide", "adv", "ops", "watch"],
            vec!["--bogus", "adv", "ops", "watch"],
            vec!["--registry"],
            vec!["--registry", "--help", "adv"],
            vec!["-hC", "adv"],
            vec!["list"],
            vec![],
            // A `--` where a command would go is clap's error to
            // make, for `adv`, a help target and an alias alike, and
            // it earns no note on the way. Between `chat` and its
            // verb it's the same story.
            vec!["--", "adv", "ops", "watch"],
            vec!["--", "adv"],
            vec!["--", "help", "adv", "ops"],
            vec!["--", "watch"],
            vec!["--registry", "/r", "--", "adv", "ops", "watch"],
            vec!["chat", "--", "health"],
            vec!["help", "--", "adv", "ops"],
            // Clap reads every token after `help` as a name, so a
            // global there isn't skipped to find the tier behind it.
            vec!["help", "--registry", "/r", "adv", "ops"],
            vec!["help", "--registry", "/r", "adv", "ops", "watch"],
            vec!["help", "--show-tokens", "adv"],
            vec!["help"],
            // Prefixes never work at the top level or on an old
            // spelling; the parser refuses these as it does today.
            vec!["wat"],
            vec!["watch-a"],
            vec!["chat", "hea"],
            // Hidden protocol, unmoved.
            vec!["lean-hook"],
            vec!["takeover-hold"],
            vec!["chat", "graceful-stop-main"],
        ] {
            assert_eq!(scanned(&arguments), Scan::Pass(None), "{arguments:?}");
        }
    }

    #[test]
    fn old_spellings_pass_untouched_with_one_note() {
        let note = |arguments: &[&str]| match scanned(arguments) {
            Scan::Pass(note) => note,
            other => panic!("{arguments:?} did not pass: {other:?}"),
        };
        assert_eq!(
            note(&["watch", "--once"]).as_deref(),
            Some(
                "agentctl: note: 'agentctl watch' is now 'agentctl adv ops watch'; the old spelling still works"
            )
        );
        assert_eq!(
            note(&["chat", "health"]).as_deref(),
            Some(
                "agentctl: note: 'agentctl chat health' is now 'agentctl adv chat health'; the old spelling still works"
            )
        );
        // Globals before the command, and between chat and its verb,
        // don't hide it; `health` alone is the operations command.
        for arguments in [
            vec!["--registry", "/r", "watch"],
            vec!["--registry=/r", "--show-tokens", "watch"],
            vec!["-C", "team", "watch"],
            vec!["--registry", "adv", "watch"],
        ] {
            assert!(
                note(&arguments).is_some_and(|note| note.contains("adv ops watch")),
                "{arguments:?}"
            );
        }
        assert!(
            note(&["health"]).is_some_and(|note| note.contains("adv ops health")),
            "the top-level health isn't the bridge read"
        );
        for arguments in [
            vec!["chat", "--registry", "/r", "health"],
            vec!["chat", "--show-tokens", "health"],
            vec!["--registry", "/r", "chat", "run", "--state", "/s"],
        ] {
            assert!(note(&arguments).is_some(), "{arguments:?}");
        }
        // A topic, a help target, a verb that stayed and a shape the
        // scan can't place earn nothing.
        for arguments in [
            vec!["chat", "help", "health"],
            vec!["chat", "help", "007"],
            vec!["help", "watch"],
            vec!["help", "chat", "health"],
            vec!["chat", "sent", "007"],
            vec!["chat", "--help", "health"],
            vec!["chat", "-C", "/other", "health"],
            vec!["chat", "--bogus", "health"],
            vec!["--bogus", "watch"],
        ] {
            assert_eq!(note(&arguments), None, "{arguments:?}");
        }
        // The note reaches a terminal and nothing else.
        assert_eq!(note_to_print(Some("note"), true), Some("note"));
        assert_eq!(note_to_print(Some("note"), false), None);
        assert_eq!(note_to_print(None, true), None);
        // Readers of somebody else's argv get the whole name or
        // nothing, never a prefix they might echo.
        assert_eq!(
            canonical_arguments(&words(&["adv", "o", "watch-a", "--x"])),
            Some(words(&["watch-agents", "--x"]))
        );
        assert_eq!(canonical_arguments(&words(&["adv", "ops", "w"])), None);
        assert_eq!(canonical_arguments(&words(&["adv"])), None);
        assert_eq!(
            canonical_arguments(&words(&["watch", "--once"])),
            Some(words(&["watch", "--once"]))
        );
        // A double dash ran no command, and the reader gets the line
        // as written, where its own scan stops at the dashed token.
        assert_eq!(
            canonical_arguments(&words(&["--", "adv", "ops", "watch"])),
            Some(words(&["--", "adv", "ops", "watch"]))
        );
    }
}
