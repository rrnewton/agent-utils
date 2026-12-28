//! Solo: this login runs one named agent, and `agentctl` brings up no other.
//!
//! The setting is one file for the whole login, not for a registry, so a
//! second registry is no way around it. Whoever wants helpers asks the one
//! agent, which starts them as subagents inside its own session. A file that
//! exists and cannot be used refuses every start: it says somebody wanted
//! the limit. Processes started without `agentctl` are not stopped here.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const SCHEMA: &str = "agentctl-machine/v1";
const MAX_BYTES: u64 = 65_536;

/// The one agent of this login.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Solo {
    /// Its registered name.
    pub agent: String,
    /// The registry it is registered in.
    pub registry: PathBuf,
}

/// Where the setting may stand. Both places are read when they differ, so
/// changing `XDG_CONFIG_HOME` for one command does not hide it.
fn files() -> Vec<PathBuf> {
    let place = |name: &str, below: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.join(below).join("agentctl/machine.json"))
    };
    let mut files: Vec<PathBuf> = [place("HOME", ".config"), place("XDG_CONFIG_HOME", "")]
        .into_iter()
        .flatten()
        .collect();
    files.dedup();
    files
}

fn read(path: &Path) -> Result<Value, String> {
    let fail = |why: String| format!("{} {why}", path.display());
    match std::fs::metadata(path) {
        // A link that leads nowhere is not an absent file.
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(path).is_err() =>
        {
            return Ok(json!({"schema": SCHEMA}));
        }
        Err(error) => return Err(fail(format!("cannot be read: {error}"))),
        Ok(found) if !found.is_file() || found.len() > MAX_BYTES => {
            return Err(fail("is not a small regular file".to_owned()));
        }
        Ok(_) => {}
    }
    let text =
        std::fs::read_to_string(path).map_err(|error| fail(format!("cannot be read: {error}")))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|error| fail(format!("is not JSON: {error}")))?;
    if value["schema"] != SCHEMA {
        return Err(fail(format!("does not say schema {SCHEMA:?}")));
    }
    Ok(value)
}

fn parse(path: &Path) -> Result<Option<Solo>, String> {
    let value = read(path)?;
    let solo = &value["solo"];
    if solo.is_null() {
        return Ok(None);
    }
    match (solo["agent"].as_str(), solo["registry"].as_str()) {
        (Some(agent), Some(registry)) if !agent.is_empty() && registry.starts_with('/') => {
            Ok(Some(Solo {
                agent: agent.to_owned(),
                registry: PathBuf::from(registry),
            }))
        }
        _ => Err(format!(
            "{} names no solo agent and absolute registry",
            path.display()
        )),
    }
}

fn load_from(files: &[PathBuf]) -> Result<Option<Solo>, String> {
    let mut found: Option<Solo> = None;
    for path in files {
        match (parse(path)?, &found) {
            (Some(solo), Some(other)) if solo != *other => {
                return Err(format!(
                    "{} and another machine.json name different solo agents",
                    path.display()
                ));
            }
            (Some(solo), _) => found = Some(solo),
            (None, _) => {}
        }
    }
    Ok(found)
}

#[cfg(test)]
thread_local! {
    /// What [`load`] answers in unit tests, never the developer's own file.
    pub(crate) static PRETEND: std::cell::RefCell<Result<Option<Solo>, String>> =
        const { std::cell::RefCell::new(Ok(None)) };
}

/// The solo setting of this login; `Err` when a file stands and is unusable.
pub fn load() -> Result<Option<Solo>, String> {
    #[cfg(test)]
    return PRETEND.with(|value| value.borrow().clone());
    #[cfg(not(test))]
    load_from(&files())
}

/// Whether both paths lead to one place.
pub(crate) fn same_place(left: &Path, right: &Path) -> bool {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    real(left) == real(right)
}

/// Whether `name` of `registry` is the one agent.
#[must_use]
pub fn covers(solo: &Solo, registry: &Path, name: &str) -> bool {
    solo.agent == name && same_place(&solo.registry, registry)
}

/// Why `what` must not bring up `name` from `registry`, or `None`.
#[must_use]
pub fn refusal(registry: &Path, name: &str, what: &str) -> Option<String> {
    match load() {
        Ok(None) => None,
        Ok(Some(solo)) if covers(&solo, registry, name) => None,
        Ok(Some(solo)) => Some(format!(
            "{what} refused: this login is solo and runs only agent {:?} of {}; for helpers, that agent \
             uses subagents inside its own session. Nothing was created",
            solo.agent,
            solo.registry.display()
        )),
        Err(why) => Some(format!(
            "{what} refused: the solo setting cannot be judged, because {why}; repair or remove \
             that file. Nothing was created"
        )),
    }
}

/// Write the setting (`None` clears it); returns the file written.
///
/// # Errors
///
/// When no configuration directory is known, a standing file is unusable, or
/// a write fails.
pub fn store(solo: Option<&Solo>) -> Result<PathBuf, String> {
    let files = files();
    let Some(first) = files.first() else {
        return Err("neither HOME nor XDG_CONFIG_HOME is an absolute path".to_owned());
    };
    // Every place that holds the setting, so none contradicts the new one.
    for path in &files {
        if path != first && !path.exists() {
            continue;
        }
        let mut value = match (read(path), solo) {
            (Ok(value), _) => value,
            // Clearing repairs a broken file; setting must not hide one.
            (Err(_), None) => json!({"schema": SCHEMA}),
            (Err(why), Some(_)) => return Err(why),
        };
        value["solo"] = solo.map_or(
            Value::Null,
            |solo| json!({"agent": solo.agent, "registry": solo.registry}),
        );
        write(path, &value).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(first.clone())
}

fn write(path: &Path, value: &Value) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let parent = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".machine.json.{}", std::process::id()));
    let _ = std::fs::remove_file(&temporary);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(format!("{value:#}\n").as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unusable_or_contradicting_setting_is_an_error_never_off() {
        let root = std::env::temp_dir().join(format!("agentctl-solo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let (one, two) = (root.join("one.json"), root.join("two.json"));
        let load = || load_from(&[one.clone(), two.clone()]);
        assert_eq!(load(), Ok(None), "absent is off");
        for text in [
            "",
            "[]",
            "{}",
            r#"{"schema": "agentctl-machine/v2"}"#,
            r#"{"schema": "agentctl-machine/v1", "solo": true}"#,
            r#"{"schema": "agentctl-machine/v1", "solo": {"agent": "a"}}"#,
            r#"{"schema": "agentctl-machine/v1", "solo": {"agent": "", "registry": "/r"}}"#,
            r#"{"schema": "agentctl-machine/v1", "solo": {"agent": "a", "registry": "r"}}"#,
        ] {
            std::fs::write(&two, text).expect("write");
            assert!(load().is_err(), "{text}");
        }
        let solo = |agent: &str| {
            format!(
                r#"{{"schema": "agentctl-machine/v1", "solo": {{"agent": "{agent}", "registry": "/r"}}}}"#
            )
        };
        std::fs::write(&two, solo("a")).expect("write");
        assert_eq!(load().expect("one").expect("solo").agent, "a");
        std::fs::write(&one, solo("b")).expect("write");
        assert!(load().is_err(), "two files disagree");
        std::fs::remove_file(&one).expect("remove");
        std::os::unix::fs::symlink(root.join("nowhere"), &one).expect("link");
        assert!(load().is_err(), "a dangling link is not absent");
        let _ = std::fs::remove_dir_all(&root);
    }
}
