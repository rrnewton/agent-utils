//! Explicit GitHub identity for one paced call.
//!
//! The account name alone proves nothing, because gh would otherwise use an
//! ambient token or whichever login happens to be active on the machine. For
//! every non-local call the wrapper therefore asks the real gh for the stored
//! token of the configured account on the configured host, with
//! `--no-refresh`, before admission and before the rate-limit refresh. That
//! read is local: it consults gh's credential store and doesn't contact
//! GitHub, and `--no-refresh` matters because gh would otherwise refresh an
//! expired or near-expiry token over the network. The wrapper then gives gh
//! that token and no other real credential. A missing login refuses instead
//! of falling back, and identity is never discovered from GitHub itself —
//! there's no `api user`, no `auth status` probe and no active-login guess
//! anywhere in this path.
//!
//! This proves which stored credential gh receives. It doesn't prove GitHub
//! still accepts it, since only the paced call itself can learn that, and a
//! suspended or revoked login fails there rather than quietly becoming
//! somebody else.

/// Host used when neither `--hostname` nor `$GH_HOST` names one.
pub const DEFAULT_HOSTNAME: &str = "github.com";

/// Every variable gh reads a token from, in gh's own precedence order within
/// each host family. The wrapper removes all four from a paced child and then
/// sets exactly the one the configured host uses, beside
/// [`NO_OTHER_HOST_TOKEN`] in the other family's variable.
pub const TOKEN_VARIABLES: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// Placeholder for the host family the call isn't configured for.
///
/// An empty variable counts as unset to gh, which would then fall back to a
/// stored login when a repository remote or an extension points it at
/// another host. A plainly fake value closes that fallback: such a call
/// fails authentication instead of running as another account. Explicit
/// targets the wrapper can read are refused before anything runs, so this
/// is only the backstop for a target gh infers itself.
pub const NO_OTHER_HOST_TOKEN: &str = "gh-paced-no-credential-for-another-host";

/// Longest stored token accepted. Real tokens are far shorter; anything
/// larger is a broken credential store or a program that isn't gh.
pub const MAX_TOKEN_BYTES: usize = 4096;

/// Seconds the local credential-store read may take. A locked keyring must
/// refuse the call rather than hold every agent behind a prompt nobody can
/// see. A git-credential call gets only what's left of its own bound.
pub const IDENTITY_TIMEOUT_SECS: f64 = 10.0;

/// Whether `host` is a hostname gh could be configured for: dot-separated
/// labels of letters, digits and interior hyphens, with an optional port.
/// Schemes, paths, userinfo and whitespace aren't hostnames, and accepting
/// one would let a configured value smuggle a different target past the
/// comparisons below.
pub fn valid_hostname(host: &str) -> bool {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (name, Some(port))
        }
        _ => (host, None),
    };
    if port.is_some_and(|p| p.parse::<u32>().map_or(true, |n| n == 0 || n > 65535)) {
        return false;
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// The hostname in the form comparisons and gh both see: lower case, with no
/// trailing dot. The port stays, because another port is another target.
pub fn normalize_hostname(host: &str) -> String {
    let host = host.trim().to_ascii_lowercase();
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{}:{port}", name.strip_suffix('.').unwrap_or(name))
        }
        _ => host.strip_suffix('.').unwrap_or(&host).to_string(),
    }
}

/// Whether two hostnames name the same target.
pub fn same_hostname(a: &str, b: &str) -> bool {
    normalize_hostname(a) == normalize_hostname(b)
}

/// The variable gh reads the token from for `host`, following `gh help
/// environment`: `github.com`, a subdomain of `ghe.com` and
/// `github.localhost` take `GH_TOKEN`, and everything else is an Enterprise
/// Server host taking `GH_ENTERPRISE_TOKEN`. A port doesn't change the
/// family.
pub fn token_variable(host: &str) -> &'static str {
    let host = normalize_hostname(host);
    let name = host.split(':').next().unwrap_or(&host);
    if name == "github.com" || name == "github.localhost" || name.ends_with(".ghe.com") {
        "GH_TOKEN"
    } else {
        "GH_ENTERPRISE_TOKEN"
    }
}

/// The stored token in gh's answer, or why the answer can't be one.
///
/// gh prints the token and a newline. Anything else — an empty answer, a
/// second line, whitespace inside the value, bytes that aren't UTF-8 — is
/// refused by shape, and the value itself never appears in the reason.
pub fn parse_stored_token(stdout: &[u8], cut: bool) -> Result<String, String> {
    if cut || stdout.len() > MAX_TOKEN_BYTES + 2 {
        return Err("the stored token is implausibly long".to_string());
    }
    let text =
        std::str::from_utf8(stdout).map_err(|_| "the stored token isn't UTF-8".to_string())?;
    let token = text.strip_suffix('\n').unwrap_or(text);
    let token = token.strip_suffix('\r').unwrap_or(token);
    if token.is_empty() {
        return Err("gh has no stored token for it".to_string());
    }
    if token.len() > MAX_TOKEN_BYTES || token.chars().any(char::is_whitespace) {
        return Err("the stored token has a shape no token has".to_string());
    }
    Ok(token.to_string())
}

/// The environment a paced child gets on top of the removal of
/// [`TOKEN_VARIABLES`]: the configured host, the configured account's stored
/// token in the variable that host uses, and the fake placeholder in the
/// other family's variable.
pub fn identity_env(host: &str, token: &str) -> Vec<(String, String)> {
    let selected = token_variable(host);
    let other = if selected == "GH_TOKEN" {
        "GH_ENTERPRISE_TOKEN"
    } else {
        "GH_TOKEN"
    };
    vec![
        ("GH_HOST".to_string(), normalize_hostname(host)),
        (selected.to_string(), token.to_string()),
        (other.to_string(), NO_OTHER_HOST_TOKEN.to_string()),
    ]
}

/// The host a `[HOST/]OWNER/REPO` repository value names, when it names one.
///
/// Two parts are an owner and a repository on the configured host. Three
/// parts name a host outright. Anything else is gh's to reject, and this
/// returns `None` rather than guessing at it.
pub fn repository_host(value: &str) -> Option<String> {
    let parts: Vec<&str> = value.trim().split('/').collect();
    match parts.as_slice() {
        [host, owner, repo] if !owner.is_empty() && !repo.is_empty() => {
            Some(normalize_hostname(host))
        }
        _ => None,
    }
}

/// The GitHub host a full `gh api` URL targets, when the endpoint is one.
///
/// The API host isn't always the configured host: `github.com` serves its
/// API from `api.github.com` (and uploads from `uploads.github.com`), and a
/// `ghe.com` tenant does the same under its own name. Those map back to the
/// host a login is stored for. An Enterprise Server serves `/api/v3` from
/// its own name, so it needs no mapping. Userinfo, when present, is dropped
/// before the host is read, exactly as a URL parser would read it.
pub fn api_url_host(endpoint: &str) -> Option<String> {
    let rest = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        return None;
    }
    let host = normalize_hostname(host);
    for prefix in ["api.", "uploads."] {
        if let Some(base) = host.strip_prefix(prefix) {
            let name = base.split(':').next().unwrap_or(base);
            if name == "github.com" || name.ends_with(".ghe.com") {
                return Some(base.to_string());
            }
        }
    }
    Some(host)
}

/// The host a git credential request names, from its `host=` line.
///
/// Git sends `protocol=`, `host=` and sometimes `path=` and `username=`,
/// one per line. A request with no host line is gh's to reject — it exits
/// without a credential — so absence isn't a refusal here. A second host
/// line is, because git sends one and the wrapper shouldn't have to decide
/// which one gh would honour.
pub fn credential_host(request: &[u8]) -> Result<Option<String>, String> {
    let text = String::from_utf8_lossy(request);
    let mut host: Option<String> = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("host=") {
            if host.is_some() {
                return Err("the git credential request names two hosts".to_string());
            }
            host = Some(normalize_hostname(value));
        }
    }
    Ok(host.filter(|h| !h.is_empty()))
}

/// Why an explicit target can't run under the configured identity, when it
/// names another host. `what` says where the target stood, so the refusal
/// points at the argument to change.
pub fn other_host_refusal(
    what: &str,
    target: &str,
    configured: &str,
    account: &str,
) -> Option<String> {
    if same_hostname(target, configured) {
        return None;
    }
    Some(format!(
        "{what} names {}, while this call is configured for {account} on {}; \
         gh-paced won't run it as another host's login, and it doesn't ask GitHub who that \
         would be. Configure that host outright with --hostname if it's the one you mean",
        normalize_hostname(target),
        normalize_hostname(configured)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostname_is_a_host_and_nothing_else() {
        for host in [
            "github.com",
            "GitHub.COM.",
            "tenant.ghe.com",
            "ghe.example.invalid",
            "ghe.example.invalid:8443",
            "github.localhost",
            "localhost",
        ] {
            assert!(valid_hostname(host), "{host}");
        }
        for host in [
            "",
            ".",
            "https://github.com",
            "github.com/repos",
            "user@github.com",
            "github..com",
            "-github.com",
            "github-.com",
            "github.com:0",
            "github.com:65536",
            "github.com:",
            "git hub.com",
            "github.com?x=1",
        ] {
            assert!(!valid_hostname(host), "{host:?}");
        }
        assert!(same_hostname("GitHub.com.", "github.com"));
        assert!(!same_hostname(
            "ghe.example.invalid",
            "ghe.example.invalid:8443"
        ));
    }

    #[test]
    fn the_token_variable_follows_ghs_own_host_families() {
        assert_eq!(token_variable("github.com"), "GH_TOKEN");
        assert_eq!(token_variable("tenant.ghe.com"), "GH_TOKEN");
        assert_eq!(token_variable("github.localhost"), "GH_TOKEN");
        assert_eq!(token_variable("ghe.com"), "GH_ENTERPRISE_TOKEN");
        assert_eq!(
            token_variable("ghe.example.invalid:8443"),
            "GH_ENTERPRISE_TOKEN"
        );
        // The child gets one real credential and a fake for the other family,
        // because an empty variable would let gh fall back to a stored login.
        let env = identity_env("GitHub.com.", "stored");
        assert_eq!(
            env,
            vec![
                ("GH_HOST".into(), "github.com".into()),
                ("GH_TOKEN".into(), "stored".into()),
                ("GH_ENTERPRISE_TOKEN".into(), NO_OTHER_HOST_TOKEN.into()),
            ]
        );
        let env = identity_env("ghe.example.invalid", "stored");
        assert_eq!(env[1].0, "GH_ENTERPRISE_TOKEN");
        assert_eq!(env[2], ("GH_TOKEN".into(), NO_OTHER_HOST_TOKEN.into()));
    }

    #[test]
    fn only_one_plain_stored_token_is_accepted() {
        assert_eq!(parse_stored_token(b"abc123\n", false).unwrap(), "abc123");
        assert_eq!(parse_stored_token(b"abc123", false).unwrap(), "abc123");
        for answer in [
            &b""[..],
            b"\n",
            b"one\ntwo\n",
            b"has space\n",
            b"\xff\n",
            b"trailing \n",
        ] {
            let why = parse_stored_token(answer, false).unwrap_err();
            assert!(!why.contains("one"), "{why}");
        }
        assert!(parse_stored_token(b"abc", true).is_err());
    }

    #[test]
    fn explicit_targets_name_their_host() {
        assert_eq!(repository_host("owner/repo"), None);
        assert_eq!(
            repository_host("GHE.example.invalid/owner/repo").as_deref(),
            Some("ghe.example.invalid")
        );
        assert_eq!(repository_host("a/b/c/d"), None);
        assert_eq!(api_url_host("repos/o/r"), None);
        assert_eq!(
            api_url_host("https://api.github.com/repos/o/r").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            api_url_host("https://uploads.tenant.ghe.com/x").as_deref(),
            Some("tenant.ghe.com")
        );
        assert_eq!(
            api_url_host("https://user:pw@ghe.example.invalid/api/v3/x").as_deref(),
            Some("ghe.example.invalid")
        );
        // An Enterprise host that merely starts with api. isn't github.com.
        assert_eq!(
            api_url_host("https://api.example.invalid/x").as_deref(),
            Some("api.example.invalid")
        );
        assert_eq!(
            credential_host(b"protocol=https\nhost=GitHub.com\n\n").unwrap(),
            Some("github.com".into())
        );
        assert_eq!(credential_host(b"").unwrap(), None);
        assert!(credential_host(b"host=a.invalid\nhost=b.invalid\n").is_err());
        let why = other_host_refusal("`--repo`", "ghe.example.invalid", "github.com", "octocat")
            .expect("another host refuses");
        assert!(why.contains("octocat on github.com"), "{why}");
        assert!(other_host_refusal("`--repo`", "GitHub.com.", "github.com", "octocat").is_none());
    }
}
