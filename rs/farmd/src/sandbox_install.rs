//! Per-user installs that landed inside a packaged Windows app.
//!
//! An installer started from a packaged (MSIX) app, such as a desktop chat
//! client, has its writes to `%LOCALAPPDATA%\farmd` redirected to
//! `%LOCALAPPDATA%\Packages\<package>\LocalCache\Local\farmd`. An installer
//! outside that app doesn't see the copy in the usual place, so an upgrade
//! would leave it behind with its own tray. This module finds those copies;
//! the installer takes over their connection and removes them.

use crate::install;
use std::path::{Path, PathBuf};

/// One farmd install, by the folders that hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserInstall {
    pub(crate) prefix: PathBuf,
    pub(crate) config_dir: PathBuf,
    pub(crate) units_dir: PathBuf,
}

impl UserInstall {
    /// The install's connection settings, if it was ever configured.
    pub(crate) fn client(&self) -> Option<install::Client> {
        install::load_client(&self.config_dir.join("client.json"))
            .ok()
            .map(|c| c.client)
    }

    /// Where the credential really is. A sandboxed `client.json` names the
    /// path that the packaged app saw, which elsewhere is another file or
    /// none, so the copy beside this binary comes first.
    pub(crate) fn token_file(&self) -> PathBuf {
        let beside = self.prefix.join("credentials").join("client.token");
        if beside.is_file() {
            return beside;
        }
        self.client().and_then(|c| c.token_file).unwrap_or(beside)
    }

    pub(crate) fn token(&self) -> Option<String> {
        crate::read_token_file(&self.token_file()).ok()
    }
}

fn plain_dir(path: &Path) -> bool {
    // An elevated installer deletes files here, so a junction or symlink
    // that points somewhere else must not be followed.
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Installs redirected into any packaged app under `local_app_data`.
pub(crate) fn find(local_app_data: &Path) -> Vec<UserInstall> {
    let Ok(packages) = std::fs::read_dir(local_app_data.join("Packages")) else {
        return Vec::new();
    };
    let binary = if cfg!(windows) { "farmd.exe" } else { "farmd" };
    let mut found: Vec<UserInstall> = packages
        .flatten()
        .filter(|p| plain_dir(&p.path()))
        .filter_map(|package| {
            let cache = package.path().join("LocalCache");
            let local = cache.join("Local");
            let prefix = local.join("farmd");
            if ![&cache, &local, &prefix].into_iter().all(|d| plain_dir(d)) {
                return None;
            }
            let install = UserInstall {
                config_dir: prefix.join("config"),
                units_dir: cache
                    .join("Roaming")
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup"),
                prefix,
            };
            (install.prefix.join("bin").join(binary).is_file()
                || install.config_dir.join("client.json").is_file())
            .then_some(install)
        })
        .collect();
    found.sort_by(|a, b| a.prefix.cmp(&b.prefix));
    found
}

/// Whether two paths reach the same folder. An installer that itself runs
/// inside the packaged app sees its own new install at both, and must not
/// "migrate" it away.
pub(crate) fn same_folder(a: &Path, b: &Path) -> bool {
    let name = format!(".farmd-same-{}-{}", std::process::id(), crate::now_ms());
    let probe = a.join(&name);
    if std::fs::write(&probe, b"").is_err() {
        // Unprovable counts as the same: leaving a duplicate is recoverable,
        // deleting the live install is not.
        return a.exists();
    }
    let same = b.join(&name).exists();
    let _ = std::fs::remove_file(&probe);
    same
}

/// Release keys to pin after an install. A connection code's own keys win.
/// Without any, an upgrade keeps the keys already pinned for the same farm
/// server, since dropping them would silently end automatic updates.
pub(crate) fn carried_release_keys(
    requested: &[String],
    server_key: Option<&str>,
    existing: &[install::Client],
) -> Vec<String> {
    if !requested.is_empty() {
        return requested.to_vec();
    }
    existing
        .iter()
        .find(|c| {
            !c.release_keys.is_empty()
                && server_key.is_some()
                && c.server_key.as_deref() == server_key
        })
        .map(|c| c.release_keys.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("farmd-sandbox-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn client(server_key: &str, release_keys: &[String], token_file: &Path) -> install::Client {
        serde_json::from_value(serde_json::json!({
            "server": "https://farm.example/farm-api/v1",
            "server_key": server_key,
            "token_file": token_file,
            "backend_config": null,
            "worker_config": null,
            "release_keys": release_keys,
        }))
        .unwrap()
    }

    fn sandboxed(local: &Path, package: &str) -> PathBuf {
        let prefix = local
            .join("Packages")
            .join(package)
            .join("LocalCache")
            .join("Local")
            .join("farmd");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        std::fs::create_dir_all(prefix.join("config")).unwrap();
        std::fs::create_dir_all(prefix.join("credentials")).unwrap();
        prefix
    }

    #[test]
    fn finds_redirected_installs_and_their_real_credential() {
        let tmp = Tmp::new("find");
        assert!(find(&tmp.0).is_empty());
        let prefix = sandboxed(&tmp.0, "Vendor.App_abc123");
        assert!(find(&tmp.0).is_empty(), "empty folders are no install");

        let binary = if cfg!(windows) { "farmd.exe" } else { "farmd" };
        std::fs::write(prefix.join("bin").join(binary), b"x").unwrap();
        let key = "a".repeat(64);
        let original_token = tmp.0.join("redirected/away/client.token");
        let config = install::ClientConfig {
            schema: install::CLIENT_SCHEMA.into(),
            client: client(&key, &["b".repeat(64)], &original_token),
        };
        std::fs::write(
            prefix.join("config").join("client.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        // Another app without farmd is left alone.
        std::fs::create_dir_all(tmp.0.join("Packages/Other_1/LocalCache/Local")).unwrap();

        let found = find(&tmp.0);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].prefix, prefix);
        assert_eq!(
            found[0].client().unwrap().server_key.as_deref(),
            Some(&*key)
        );
        let token = prefix.join("credentials").join("client.token");
        assert_ne!(
            found[0].client().unwrap().token_file.as_deref(),
            Some(&*token)
        );
        assert_eq!(found[0].token_file(), original_token);
        std::fs::write(&token, b"secret\n").unwrap();
        assert_eq!(found[0].token_file(), token);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_package_is_not_followed_and_an_alias_is_recognised() {
        let tmp = Tmp::new("link");
        let victim = tmp.0.join("victim");
        std::fs::create_dir_all(victim.join("bin")).unwrap();
        std::fs::write(victim.join("bin").join("farmd"), b"x").unwrap();
        let local = tmp.0.join("Packages/Evil_1/LocalCache/Local");
        std::fs::create_dir_all(&local).unwrap();
        std::os::unix::fs::symlink(&victim, local.join("farmd")).unwrap();
        assert!(find(&tmp.0).is_empty());

        assert!(same_folder(&victim, &local.join("farmd")));
        assert!(!same_folder(&victim, &local));
        assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 1, "no residue");
    }

    #[test]
    fn an_upgrade_keeps_the_pinned_release_keys_only_for_the_same_farm() {
        let (farm, other) = ("a".repeat(64), "c".repeat(64));
        let pinned = vec!["b".repeat(64)];
        let fresh = vec!["d".repeat(64)];
        let token = std::env::temp_dir().join("client.token");
        let old = [client(&farm, &[], &token), client(&farm, &pinned, &token)];
        assert_eq!(carried_release_keys(&[], Some(&farm), &old), pinned);
        assert_eq!(carried_release_keys(&fresh, Some(&farm), &old), fresh);
        assert!(carried_release_keys(&[], Some(&other), &old).is_empty());
        assert!(carried_release_keys(&[], None, &old).is_empty());
    }
}
