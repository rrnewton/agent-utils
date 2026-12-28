//! `agentctl --on MACHINE COMMAND ...`: look at an agent on a machine added
//! with `agent-teams machine add`, or interrupt it, over the owner's own ssh
//! access. The command runs there, now. It is no message: a screen is true
//! only for a moment, so it is never queued, repeated or sent to an agent.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

use crate::lean::shell_quote;

/// What may run there. Everything else is done on the machine itself, and
/// text to an agent goes with `agent-teams send`.
const COMMANDS: [&str; 7] = [
    "read",
    "status",
    "list",
    "tree",
    "receipt",
    "attach",
    "interrupt",
];

/// Exit status when the machine does not answer: try again later.
const UNREACHABLE: i32 = 75;

/// The machine and the command line of `--on MACHINE ...`, when it is one.
fn split(arguments: &[OsString]) -> Option<Result<(String, Vec<String>), String>> {
    let first = arguments.first()?.to_str()?;
    let (name, rest) = match first.strip_prefix("--on=") {
        Some(name) => (Some(name), &arguments[1..]),
        None if first == "--on" => (
            arguments.get(1).and_then(|name| name.to_str()),
            arguments.get(2..).unwrap_or_default(),
        ),
        None => return None,
    };
    let usage = || {
        format!(
            "usage: agentctl --on MACHINE COMMAND [ARGUMENT]..., COMMAND one of {}",
            COMMANDS.join(", ")
        )
    };
    let plain = |name: &&str| {
        !name.is_empty()
            && !name.starts_with(['-', '.'])
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    };
    let Some(name) = name.filter(plain) else {
        return Some(Err(usage()));
    };
    let Some(words) = rest
        .iter()
        .map(|word| word.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
    else {
        return Some(Err("an argument is not UTF-8".to_owned()));
    };
    if !words
        .first()
        .is_some_and(|word| COMMANDS.contains(&word.as_str()))
    {
        return Some(Err(usage()));
    }
    Some(Ok((name.to_owned(), words)))
}

/// The ssh call for `words` on the machine of `record`.
fn call(record: &Value, words: &[String]) -> Option<Command> {
    let target = record["ssh"]
        .as_str()
        .filter(|target| !target.is_empty() && !target.starts_with('-'))?;
    let registry = record["registry"].as_str()?;
    let mut line = format!(
        "PATH=\"$HOME/.local/bin:$PATH\"; export PATH; exec agentctl --registry {}",
        shell_quote(registry)
    );
    for word in words {
        line.push(' ');
        line.push_str(&shell_quote(word));
    }
    let mut ssh = Command::new("ssh");
    if let Some(config) = record["ssh_config"].as_str() {
        ssh.args(["-F", config]);
    }
    // Quiet: its own errors name the machine's address.
    ssh.args(["-q", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
    ssh.args(["-o", "ServerAliveInterval=15", "-o", "ForwardAgent=no"]);
    ssh.args(["-o", "ForwardX11=no", "-o", "ClearAllForwardings=yes"]);
    ssh.arg(if words[0] == "attach" { "-t" } else { "-T" });
    ssh.args(["--", target, &line]);
    Some(ssh)
}

/// Run `--on ...` when `arguments` begin with it; its exit status.
pub(crate) fn run(arguments: &[OsString], teams_state: &Path) -> Option<i32> {
    let (name, words) = match split(arguments)? {
        Ok(parts) => parts,
        Err(message) => {
            eprintln!("agentctl: {message}");
            return Some(2);
        }
    };
    let path = teams_state.join("machines").join(format!("{name}.json"));
    let record: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    if record.is_null() {
        eprintln!(
            "agentctl: no machine {name} is set up on this host; see `agent-teams machine list`"
        );
        return Some(2);
    }
    let Some(mut ssh) = call(&record, &words) else {
        eprintln!(
            "agentctl: the setup of {name} does not name its registry; run `agent-teams machine add {name} ...` again"
        );
        return Some(2);
    };
    let code = match ssh.status() {
        Ok(status) => status.code().unwrap_or(255),
        Err(error) => {
            eprintln!("agentctl: ssh does not run: {error}");
            return Some(1);
        }
    };
    if code == 255 {
        eprintln!(
            "agentctl: machine {name} is unreachable. This says nothing about its agents. \
             `agent-teams machine check {name}` tells more"
        );
        return Some(UNREACHABLE);
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(words: &[&str]) -> Option<Result<(String, Vec<String>), String>> {
        split(&words.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn only_looking_and_interrupting_goes_to_a_machine() {
        assert_eq!(of(&["read", "cl-a"]), None);
        assert_eq!(of(&["send", "cl-a", "--on"]), None);
        let read = Some(Ok((
            "burst-1".to_owned(),
            vec!["read".to_owned(), "cl-a".to_owned()],
        )));
        assert_eq!(of(&["--on", "burst-1", "read", "cl-a"]), read);
        assert_eq!(of(&["--on=burst-1", "read", "cl-a"]), read);
        for words in [
            &["--on"][..],
            &["--on", "burst-1"],
            &["--on", "burst-1", "send", "cl-a", "x"],
            &["--on", "burst-1", "stop", "cl-a"],
            &["--on", "burst-1", "--registry", "/r", "read"],
            &["--on", "../x", "read"],
            &["--on", "-oProxyCommand=x", "read"],
        ] {
            assert!(matches!(of(words), Some(Err(_))), "{words:?}");
        }
    }
}
