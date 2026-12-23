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

/// Host used when neither `--hostname`, `$GH_HOST` nor `$GH_TEAM_HOST`
/// names one.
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
/// stored login when a repository remote or an extension points it at a
/// host in that family. A plainly fake value closes that fallback. It does
/// nothing for a host in the configured family, because one variable serves
/// the whole family and it holds the real token, so the targets the wrapper
/// can read are refused before anything runs and this is only the backstop
/// for what remains.
pub const NO_OTHER_HOST_TOKEN: &str = "gh-paced-no-credential-for-another-host";

/// Longest stored token accepted. Real tokens are far shorter; anything
/// larger is a broken credential store or a program that isn't gh.
pub const MAX_TOKEN_BYTES: usize = 4096;

/// Seconds the local credential-store read may take. A locked keyring must
/// refuse the call rather than hold every agent behind a prompt nobody can
/// see. It isn't cut by a git-credential call's wait bound, because
/// the read is the call's own work rather than a wait.
pub const IDENTITY_TIMEOUT_SECS: f64 = 10.0;

/// ASCII whitespace only, the set every edition spells the same way:
/// Rust's `trim()` takes a non-breaking space but not `\x1c`, Python's
/// `strip()` takes both, and bash's `[:space:]` follows the locale, so a
/// host that one route trims and another refuses isn't one rule.
pub fn trim_ascii(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
}

/// Whether `host` is a hostname gh could be configured for: dot-separated
/// labels of letters, digits and interior hyphens, with an optional port.
/// Schemes, paths, userinfo and whitespace aren't hostnames, and accepting
/// one would let a configured value smuggle a different target past the
/// comparisons below.
pub fn valid_hostname(host: &str) -> bool {
    // One trailing colon is an empty port, which every route accepts.
    let host = match host.strip_suffix(':') {
        Some(name) if !name.is_empty() && !name.contains(':') => name,
        _ => host,
    };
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
/// trailing dot. A port other than https's own stays, because another port
/// is another target, while `:443` and `:0443` are the bare host spelled
/// out: keeping them refused `--repo github.com:443/o/r` and
/// `api --hostname github.com:443`, lines gh runs on github.com.
///
/// Normalizing is idempotent, and it never makes an invalid host valid or a
/// nonempty one empty. That second half is what a double pass used to lose:
/// one pass turned `github.com..` into `github.com.` and `github.com:443.`
/// into `github.com:443`, and the comparison beside it then read both as
/// github.com, while `.`, `:` and `:443` became the empty string a caller
/// could mistake for "nothing configured". So only a single trailing dot
/// on an otherwise dotted name goes, a dot after a port stays where it
/// makes the port unreadable, and a name with nothing in it keeps the
/// spelling that says so, for [`valid_hostname`] to refuse.
pub fn normalize_hostname(host: &str) -> String {
    let host = trim_ascii(host).to_ascii_lowercase();
    fn bare(name: &str) -> &str {
        // One trailing dot, and only when a name stands before it and no
        // second dot does: `github.com.` is github.com, `github.com..`
        // and `.` aren't anything.
        match name.strip_suffix('.') {
            Some(stripped) if !stripped.is_empty() && !stripped.ends_with('.') => stripped,
            _ => name,
        }
    }
    // An empty port is no port: `https://github.com:/o/r` named another
    // host while the colon stayed attached. A colon with nothing before
    // it isn't an empty port, though, and dropping it would empty the
    // host.
    let host = match host.strip_suffix(':') {
        Some(name) if !name.is_empty() && !name.contains(':') => name.to_string(),
        _ => host,
    };
    match host.rsplit_once(':') {
        Some((name, port))
            if !name.is_empty()
                && !name.contains(':')
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            let name = bare(name);
            match port.parse::<u32>() {
                Ok(443) => name.to_string(),
                Ok(n) => format!("{name}:{n}"),
                Err(_) => format!("{name}:{port}"),
            }
        }
        // A colon that doesn't introduce a port keeps everything around
        // it, trailing dot included, so `github.com:443.` doesn't become
        // a port on a second pass.
        _ if host.contains(':') => host,
        _ => bare(&host).to_string(),
    }
}

/// Whether a variable in the caller's environment might retarget a git
/// subprocess, replace its credential or transport program, or log what
/// it sends, so a paced child mustn't inherit it.
///
/// The rule denies by default, because a list of dangerous names keeps
/// losing to the next name git adds. `GIT_CONFIG_COUNT` and its numbered
/// pairs inject config into every git command gh starts, a
/// `url...insteadOf` or `credential.helper` included, `GIT_EXEC_PATH`
/// replaces `git-remote-https` outright, `GIT_PROXY_COMMAND`,
/// `GIT_SSH_COMMAND`, `GIT_ASKPASS` and `SSH_ASKPASS` name the programs a
/// fetch runs, `GIT_SSL_NO_VERIFY` and `GIT_ALLOW_PROTOCOL` loosen the
/// transport itself, and the trace families log request headers. None of
/// that is a target on the command line, so judging arguments can't see
/// it; the child simply doesn't get `SSH_ASKPASS` or any `GIT_*` name
/// outside the exact list below.
///
/// What rides through is only what a child plausibly needs and can't be
/// retargeted by: which index git uses, where it stood in a tree, how
/// far discovery from the working directory may walk, whether git may
/// prompt on the terminal, and the author and committer a commit
/// records. Exact names matter here, since a prefix is how `GIT_CONFIG`
/// got its reach. `GIT_DIR`, `GIT_COMMON_DIR` and `GIT_WORK_TREE`
/// aren't on the list, however much they look like mere locations: the
/// first two name a repository whose own `.git/config` git then reads,
/// so a prepared directory smuggles a whole configuration —
/// `credential.helper`, `core.sshCommand`, `core.gitProxy` and a
/// `url...insteadOf` — into every command where gh runs git inside a
/// repository, and the third completes that arrangement. Discovery
/// from the working directory doesn't need any of them. The cost is
/// real and worth naming: a hook that exports `GIT_DIR`, and work in a
/// bare repository or a separate git directory named only that way,
/// won't find its repository through the pacer, so run those from the
/// working tree or by hand. `GIT_SSL_CAINFO` and `GIT_SSL_CAPATH`
/// aren't there either, because a caller-chosen certificate authority
/// beside a proxy the caller also sets is a man in the middle with the
/// wrapper's blessing; a standing configuration can still name a CA.
/// `GIT_EDITOR` names a program, so it stays out too; the editor gh
/// itself would use was already captured for the editor guard, so a
/// git subprocess losing the variable doesn't change which editor gh
/// opens. Debugging a clone through the pacer won't trace it either,
/// and that's the same bargain. A global config the owner keeps is
/// still their own, and choosing its home with `HOME` or
/// `XDG_CONFIG_HOME` counts as keeping it.
pub fn retargeting_git_variable(name: &str) -> bool {
    name == "SSH_ASKPASS"
        || (name.starts_with("GIT_")
            && !matches!(
                name,
                "GIT_INDEX_FILE"
                    | "GIT_PREFIX"
                    | "GIT_CEILING_DIRECTORIES"
                    | "GIT_DISCOVERY_ACROSS_FILESYSTEM"
                    | "GIT_TERMINAL_PROMPT"
                    | "GIT_AUTHOR_NAME"
                    | "GIT_AUTHOR_EMAIL"
                    | "GIT_AUTHOR_DATE"
                    | "GIT_COMMITTER_NAME"
                    | "GIT_COMMITTER_EMAIL"
                    | "GIT_COMMITTER_DATE"
            ))
}

/// Whether a variable in the caller's environment chooses something for
/// one call that the wrapper has already settled, so no child may inherit
/// it: the git variables above, a certificate authority or TLS weakening,
/// a GitHub token alias, a debug switch that logs headers, and a program
/// gh would run to show its output.
///
/// The TLS class answers by stack rather than by one name at a time,
/// because removing `GIT_SSL_CAINFO` while `SSL_CERT_FILE` rode through
/// left exactly the caller-chosen authority beside the caller's proxy
/// that the git rule was meant to close — Go's `crypto/x509` reads
/// `SSL_CERT_FILE` and `SSL_CERT_DIR` on Unix, and gh is the program
/// holding the proved token. So the whole `SSL_`, `OPENSSL_`, `CURL_`
/// (`CURL_HOME` included, since a curl config there carries credentials
/// and a CA), `GNUTLS_`, `X509_`, `NODE_TLS_`, `DENO_TLS_`,
/// `PERL_LWP_SSL_`, `CARGO_HTTP_` and `BUN_CONFIG_TLS` prefixes go, the
/// keylog spellings with them, and the named variables the common stacks
/// an extension might use read: `NODE_TLS_REJECT_UNAUTHORIZED` and
/// `PYTHONHTTPSVERIFY` turn verification off outright, `NETRC` and
/// `WGETRC` choose a credential file, `JAVA_TOOL_OPTIONS` and its JDK
/// kin set a truststore or an agent, `DENO_CERT`, `PIP_CERT`,
/// `PIP_TRUSTED_HOST`, `GODEBUG`, and anything ending in `_CA_BUNDLE`,
/// `_CA_CERTS`, `_CA_CERT`, `_CAINFO` or `_CAPATH`
/// (`REQUESTS_CA_BUNDLE` and `NODE_EXTRA_CA_CERTS` among them).
/// `NODE_OPTIONS`, `RUBYOPT` and `PERL5OPT` go with the JVM options,
/// because each one preloads code into a stack an extension might run,
/// which is a transport chosen for one call however it's spelled. A
/// prefix list wasn't the whole class, though: `NPM_CONFIG_STRICT_SSL`
/// turns verification off for npm without standing under any prefix
/// above, so a name carrying an `SSL` or `TLS` component goes wherever
/// the component stands, and `LD_PRELOAD` preloads code into gh itself
/// rather than into some stack beside it. The whole dynamic-loader
/// family goes with it (`LD_`, `DYLD_`), beside the shell and Python
/// startup files (`BASH_ENV`, `ENV`, `PYTHONSTARTUP`). That's a real
/// cost worth naming: a caller who exports `LD_LIBRARY_PATH` so an
/// extension finds its libraries, or names a TLS version their stack
/// should use, doesn't get either through the pacer. A standing
/// configuration can still name an authority, the system store
/// included; what can't is one call. The proxies themselves stay, and
/// they're a named limit rather than part of this class.
///
/// GitHub token aliases answer by meaning rather than by prefix. A
/// name whose components say GitHub — `GH`, `GITHUB`, `GHE`, `GHCR`
/// or `ACTIONS` standing anywhere among them — and whose components
/// also name a credential goes, and so does a glued spelling like
/// `GITHUBTOKEN` or `GHTOKEN`, where what follows the GitHub word is
/// itself a credential key. The prefix reading this replaces let
/// `GHCR_TOKEN`, `GHE_TOKEN`, `GITHUBTOKEN`, `ACTIONS_RUNTIME_TOKEN`,
/// `GH_AUTHENTICATION` and a plain `MY_GITHUB_PAT` ride through, which
/// is the next alias somebody invents arriving early. The rule still
/// stops at GitHub on purpose. A generic `*_TOKEN` or
/// credential-shaped sweep would take `SSH_AUTH_SOCK` and
/// `DBUS_SESSION_BUS_ADDRESS` with it — the keyring gh reads its
/// stored login from needs the second — and a token for some other
/// service is that service's business, not a second GitHub login.
/// [`TOKEN_VARIABLES`] itself is still removed by name wherever a
/// child is spawned, because the settled token goes back into exactly
/// one of them.
///
/// `GH_DEBUG` and its kin go for the reason the git traces do, since
/// they log the request and its headers. `GH_BROWSER`, `BROWSER`,
/// `GH_PAGER`, `PAGER`, `MANPAGER`, `LESSOPEN` and `LESSCLOSE` name a
/// program gh or its pager runs, which is a child program chosen for
/// one call; gh then uses its own defaults, and a caller who wants a
/// particular pager through the pacer doesn't get one. The editor is
/// different and stays: the editor guard already captures it and stands
/// in front of it for a write.
///
/// Two variables deliberately stay. `GH_CONFIG_DIR` chooses gh's
/// configuration — aliases included — but gh-paced reads that same
/// configuration to resolve the call, so dropping it from the child
/// alone would have the pacer judge one config and gh run another. The
/// coherent choices were to ignore it everywhere or to keep it and name
/// it, and the guides name it beside `HOME` and the XDG directories,
/// which are per-invocation variables too and choose the same standing
/// configuration. `SSH_AUTH_SOCK` stays too, because dropping it breaks
/// SSH clones outright; the guides name that limit instead, since an
/// SSH clone authenticates through a key rather than the proved token.
pub fn per_call_child_variable(name: &str) -> bool {
    let parts = key_components(name);
    let github = parts
        .iter()
        .any(|p| matches!(p.as_str(), "gh" | "github" | "ghe" | "ghcr" | "actions"))
        // A glued alias has no component boundary to read, so what
        // follows the GitHub word has to be a credential key itself:
        // `GITHUBTOKEN` and `GHTOKEN` go, while `GHOST` and
        // `GITHUBER` name nothing.
        || ["GITHUB", "GHCR", "GHE", "GH"]
            .iter()
            .any(|word| name.strip_prefix(word).is_some_and(credential_key));
    retargeting_git_variable(name)
        || (github && credential_key(name))
        // `PGSSLMODE` glues the word in, so the component only has
        // to carry it.
        || parts.iter().any(|p| p.contains("ssl") || p.contains("tls"))
        || name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || matches!(
            name,
            "SSLKEYLOGFILE"
                | "KEYLOGFILE"
                | "KEYLOG_FILE"
                | "TLSKEYLOGFILE"
                | "NSS_KEY_LOG_FILE"
                | "GODEBUG"
                | "PYTHONHTTPSVERIFY"
                | "NETRC"
                | "WGETRC"
                | "JAVA_TOOL_OPTIONS"
                | "JDK_JAVA_OPTIONS"
                | "_JAVA_OPTIONS"
                | "NODE_OPTIONS"
                | "RUBYOPT"
                | "PERL5OPT"
                | "DENO_CERT"
                | "PIP_CERT"
                | "PIP_TRUSTED_HOST"
                | "CA_BUNDLE"
                | "GH_BROWSER"
                | "BROWSER"
                | "GH_PAGER"
                | "PAGER"
                | "MANPAGER"
                | "LESSOPEN"
                | "LESSCLOSE"
                | "SUDO_ASKPASS"
                | "SSH_ASKPASS_REQUIRE"
                | "BASH_ENV"
                | "ENV"
                | "PYTHONSTARTUP"
                | "NPM_CONFIG_CAFILE"
                | "NODE_EXTRA_CA_CERTS"
        )
        || [
            "SSL_",
            "OPENSSL_",
            "CURL_",
            "GNUTLS_",
            "X509_",
            "NODE_TLS_",
            "DENO_TLS_",
            "PERL_LWP_SSL_",
            "CARGO_HTTP_",
            "BUN_CONFIG_TLS",
            "GH_DEBUG",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || [
            "_CA_BUNDLE",
            "_CA_CERTS",
            "_CA_CERT",
            "_CAINFO",
            "_CAPATH",
            "_KEYLOG_FILE",
            "_KEY_LOG_FILE",
            "_CAFILE",
            "_CACERT",
            "_CA_STORE",
            "_TRUSTSTORE",
            "_KEYSTORE",
        ]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// Whether two hostnames name the same target.
pub fn same_hostname(a: &str, b: &str) -> bool {
    normalize_hostname(a) == normalize_hostname(b)
}

/// The variable gh reads the token from for a normalized `host`, as gh
/// actually reads it. Any port still standing after normalization means
/// `GH_ENTERPRISE_TOKEN`, so `tenant.ghe.com:8443` and
/// `github.localhost:8080` are enterprise hosts however their names
/// read, while a default `:443` is already gone by then. Without a port,
/// `github.com`, any `*.github.com`, `github.localhost`, any
/// `*.github.localhost` and any `*.ghe.com` take `GH_TOKEN`, and
/// everything else takes `GH_ENTERPRISE_TOKEN`. A configured host is
/// normalized before gh sees it, trailing dot and `:443` included, so
/// this formula only has to answer for the normalized spelling.
pub fn token_variable(host: &str) -> &'static str {
    let host = normalize_hostname(host);
    if !host.contains(':')
        && (host == "github.com"
            || host.ends_with(".github.com")
            || host == "github.localhost"
            || host.ends_with(".github.localhost")
            || host.ends_with(".ghe.com"))
    {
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

/// The environment every child gets on top of the removal of
/// [`TOKEN_VARIABLES`]: the identity this call settled on, in every
/// variable that can name it, and — when a token was proved — that token
/// in the variable the host uses with the fake placeholder in the other
/// family's.
///
/// All three identity variables are rewritten, not just `GH_HOST`,
/// because ambient copies rode through before: an extension calling
/// back through `GH_PATH` could meet a different `GH_PACED_ACCOUNT`
/// than `--account` settled on, or a `GH_TEAM_HOST` that disagrees with
/// the host beside it. A local call and the identity proof itself get
/// the settled names with no token at all, which is what `token: None`
/// says.
pub fn identity_env(account: &str, host: &str, token: Option<&str>) -> Vec<(String, String)> {
    let host = normalize_hostname(host);
    let mut env = vec![
        ("GH_PACED_ACCOUNT".to_string(), account.to_string()),
        ("GH_HOST".to_string(), host.clone()),
        ("GH_TEAM_HOST".to_string(), host.clone()),
    ];
    if let Some(token) = token {
        let selected = token_variable(&host);
        let other = if selected == "GH_TOKEN" {
            "GH_ENTERPRISE_TOKEN"
        } else {
            "GH_TOKEN"
        };
        env.push((selected.to_string(), token.to_string()));
        env.push((other.to_string(), NO_OTHER_HOST_TOKEN.to_string()));
    }
    env
}

/// A normalized host with its scheme's default port dropped. The loose
/// target spellings share this, so `ssh:github.com:22/o/r` names the
/// same host `ssh://git@github.com:22/o/r` does.
fn without_default_port(host: &str, scheme: &str) -> String {
    let default_port = match scheme {
        "https" | "wss" => Some("443"),
        "http" | "ws" => Some("80"),
        "ssh" => Some("22"),
        "git" => Some("9418"),
        "ftp" => Some("21"),
        _ => None,
    };
    match (host.rsplit_once(':'), default_port) {
        (Some((name, port)), Some(default)) if port == default => name.to_string(),
        _ => host.to_string(),
    }
}

/// The scheme, host and path of a value carrying an authority, read the
/// one way every caller in this crate reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority {
    /// The lower-case scheme, or `None` for a protocol-relative `//…`
    /// value, which names a host without saying how gh would reach it.
    pub scheme: Option<String>,
    /// The normalized host, with userinfo and the scheme's default port
    /// already dropped. It's never empty.
    pub host: String,
    /// The path with no leading slash and no query or fragment.
    /// Backslashes become slashes, because a half-spelled endpoint
    /// shouldn't reach the admin check in a shape it can't recognise;
    /// interior and trailing segments stand as they were spelled.
    pub path: String,
}

/// The schemes gh or git might plausibly be handed a GitHub target in.
/// These are the ones allowed to stand half-spelled, with any number of
/// slashes or backslashes after the colon or none at all.
const KNOWN_SCHEMES: &[&str] = &["https", "http", "ssh", "git", "ftp", "file"];

fn valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Split a value's authority from its path, when it carries one.
///
/// This is the one grammar behind judging and normalising alike, because
/// readers that disagreed are what let half-spelled targets through: the
/// repository closure took its scheme from a loose parser and its host
/// from a strict one, so `https:/tenant/o/r`, `https:///tenant/o/r` and
/// `//tenant/o/r` ran, and the endpoint normaliser knew only `http` and
/// `https`, so an `ssh://` endpoint kept its userinfo in the command
/// field. A known scheme ([`KNOWN_SCHEMES`]) may be followed by any
/// number of slashes or backslashes, zero included (`https:tenant` names
/// a host with no path at all); any other valid scheme needs at least
/// two separators after its colon, slashes and backslashes in any mix
/// (`custom:\\tenant\o\r` is the `custom://` spelling with its
/// separators turned around); and a leading run of at least two
/// separators in any mix is protocol-relative, so `\\tenant\o\r` and
/// `\/tenant/o/r` answer as `//tenant/o/r` does. The backslash forms
/// are the same bargain as the half spellings: whether gh resolves one
/// today is gh's habit rather than a promise, and a repository position
/// holding one names a host outright or it's a line nobody meant.
/// Userinfo ends at the last `@` in the authority and is dropped before
/// the host is read, the authority itself ends at a slash, a backslash, a
/// `?` or a `#`, and an empty host isn't an authority at all. Schemes
/// don't care about case, and gh doesn't either.
///
/// What doesn't carry an authority here is just as important: a plain
/// path, `o/r`, the scp-like `git@host:o/r` and a bare `host:o/r` all
/// answer `None`, because reading those as URLs is how a repository
/// position or an api endpoint would lose its first segment.
pub fn split_authority(value: &str) -> Option<Authority> {
    parse_authority(value).map(|(authority, _)| authority)
}

/// [`split_authority`], beside the userinfo it dropped. Only the git
/// credential request may look at that part, and only to compare its
/// username with the configured account; nothing displays it.
fn parse_authority(value: &str) -> Option<(Authority, Option<String>)> {
    let value = value.trim();
    // A run of at least two separators, slashes and backslashes in any
    // mix, with the rest of the value behind it.
    fn authority_run(text: &str) -> Option<&str> {
        let rest = text.trim_start_matches(['/', '\\']);
        (text.len() - rest.len() >= 2).then_some(rest)
    }
    let (scheme, rest) = if let Some(rest) = authority_run(value) {
        (None, rest)
    } else {
        let (scheme, after) = value.split_once(':')?;
        if !valid_scheme(scheme) {
            return None;
        }
        let scheme = scheme.to_ascii_lowercase();
        let rest = if KNOWN_SCHEMES.contains(&scheme.as_str()) {
            after.trim_start_matches(['/', '\\'])
        } else {
            authority_run(after)?
        };
        (Some(scheme), rest)
    };
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    // A `?` or a `#` ends the whole path, not just the authority:
    // `https://tenant?x=/o/r` has no path, whatever its query holds.
    let path = match rest.as_bytes().get(end) {
        Some(b'/' | b'\\') => rest[end..]
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_start_matches(['/', '\\'])
            .replace('\\', "/"),
        _ => String::new(),
    };
    let (userinfo, host) = match authority.rsplit_once('@') {
        Some((userinfo, host)) => (Some(userinfo.to_string()), host),
        None => (None, authority),
    };
    let host = normalize_hostname(host);
    let host = match &scheme {
        Some(scheme) => without_default_port(&host, scheme),
        None => host,
    };
    // A host with nothing alphanumeric in it (`.`, `..`, `:`) isn't a
    // host. Normalizing keeps those spellings now rather than emptying
    // them, so the emptiness test alone doesn't say it any more.
    if !host.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some((Authority { scheme, host, path }, userinfo))
}

/// A key's components: the runs between `_`, `-` and `.`, each split
/// again where a camel-case word begins, all lower case. `GH_TOKEN`,
/// `accessToken`, `X-Api-Key` and `credential.helper` answer as the
/// words they spell, which is what lets one predicate below judge the
/// class instead of a spelling list that the next spelling walks past.
fn key_components(key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for run in key.split(|c: char| !c.is_ascii_alphanumeric()) {
        if run.is_empty() {
            continue;
        }
        let chars: Vec<char> = run.chars().collect();
        let mut start = 0;
        for i in 1..chars.len() {
            let begins_word = chars[i].is_ascii_uppercase()
                && (chars[i - 1].is_ascii_lowercase()
                    || chars[i - 1].is_ascii_digit()
                    || chars.get(i + 1).is_some_and(|c| c.is_ascii_lowercase()));
            if begins_word {
                out.push(
                    chars[start..i]
                        .iter()
                        .collect::<String>()
                        .to_ascii_lowercase(),
                );
                start = i;
            }
        }
        out.push(
            chars[start..]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase(),
        );
    }
    out
}

/// Whether a key names a credential, in a query, a field, a header or
/// free text.
///
/// The key answers by what its components mean, not by a spelling list
/// the next spelling walks past. Components come from separators and
/// camel case first, so `access_token`, `accessToken` and
/// `X-Api-Key` are the words they spell. A joined compound then answers
/// for a credential stem at either end: `accesstoken`, `clientsecret`
/// and `refreshcredential` end in one, while `passwordhash`,
/// `tokenstring`, `authcookie` and `sessionid` begin with one and carry
/// only a suffix that says how the credential is held. A `key` counts
/// only with a modifier that makes it a secret — `privatekey`,
/// `accesskey`, `signing_key`, `encryptionkey` — because GitHub's cache
/// list takes a bare `key`, and `sort_key`, `public_key`, `monkey` and
/// `keyboard` mean something else. A plural is ordinary glue too, so
/// `passwords`, `secrets`, `cookies` and `tokens` answer for their
/// singulars — an earlier reading kept `tokens` benign as a count and
/// let the other plurals through with it, which wasn't a distinction
/// anything could defend. `authentication` and `authorisation` are
/// stems beside `authorization`, since `auth` alone left both
/// spellings carrying a suffix that made another word, and a verifier
/// or an assertion counts wherever it stands, which is what covers
/// `code_verifier` and `client_assertion` without naming OAuth's
/// whole vocabulary one field at a time. `tokenizer`, `secretary`,
/// `author`, `authenticated` and `passenger` still don't count, since
/// none of their components is a credential word; `pass`, `cred`,
/// `creds`, `pat`, `sig`, `pin` and `otp` count only standing alone
/// as a component, which is what keeps those neighbours benign while
/// `passphrase` and `passcode` are stems of their own. A variant
/// nobody enumerated here therefore fails closed whenever it joins a
/// credential stem to ordinary glue, and the price is a metadata name
/// like `token_type`, which refuses beside the token it describes,
/// and a `deploy_key` or `ssh_key` field, which refuses although
/// GitHub's own deploy keys are public halves.
pub(crate) fn credential_key(key: &str) -> bool {
    const STEMS: &[&str] = &[
        "token",
        "secret",
        "password",
        "passwd",
        "passphrase",
        "passcode",
        "pwd",
        "credential",
        "credentials",
        "authorization",
        "authorisation",
        "authentication",
        "cookie",
        "oauth",
        "session",
        "jwt",
        "bearer",
        "signature",
        "extraheader",
        "verifier",
        "assertion",
        "keypair",
        "keystore",
        "connectionstring",
        "auth",
    ];
    const EXACT: &[&str] = &[
        "pass", "cred", "creds", "pat", "sig", "basic", "apikey", "pin", "otp", "totp", "csrf",
        "xsrf", "hmac", "dsn", "pkey", "privkey", "mnemonic",
    ];
    // What may follow a stem in one joined word: how the value is held,
    // an index, or another credential word. `type` is deliberately not
    // here in joined form (`tokentype` is metadata), although a
    // separated `token` component already answers for `token_type`.
    let suffix = |rest: &str| {
        // A plural stands wherever the singular could: `secrets`,
        // `secretvalues` and `tokens2`'s cousins all carry the same
        // glue with an `s` in it.
        let bare = rest.strip_suffix('s').unwrap_or(rest);
        // `passwords2` and `token2` alike: an optional plural, then
        // an index.
        let indexed = rest
            .strip_prefix('s')
            .unwrap_or(rest)
            .bytes()
            .all(|b| b.is_ascii_digit());
        !rest.is_empty()
            && (rest == "s"
                || indexed
                || matches!(
                    bare,
                    "id" | "key"
                        | "value"
                        | "code"
                        | "header"
                        | "string"
                        | "hash"
                        | "digest"
                        | "byte"
                        | "text"
                        | "data"
                        | "material"
                        | "file"
                        | "path"
                        | "list"
                        | "array"
                        | "set"
                )
                || STEMS.iter().any(|stem| {
                    rest == *stem || rest.ends_with(stem) || bare == *stem || bare.ends_with(stem)
                }))
    };
    let key_modifier = |word: &str| {
        [
            "private",
            "access",
            "api",
            "secret",
            "signing",
            "encryption",
            "encrypted",
            "master",
            "client",
            "auth",
            "session",
            "credential",
            "bearer",
            "oauth",
            "ssh",
            "deploy",
            "gpg",
            "pgp",
            "host",
            "ssl",
            "tls",
            "hmac",
            "shared",
            "consumer",
            "service",
            "account",
            "storage",
            "vault",
            "recovery",
            "device",
            "user",
            "certificate",
            "cert",
        ]
        .iter()
        .any(|m| word == *m || word.ends_with(m))
    };
    let parts = key_components(key);
    // A key's modifier usually stands before it. Material, a pair, a
    // store or a file standing after one says the same thing, and a
    // connection string carries its password inside it, so those
    // pairs count in the order they're written.
    if parts.windows(2).any(|w| {
        (matches!(w[1].as_str(), "key" | "keys") && key_modifier(&w[0]))
            || (w[0] == "key"
                && matches!(
                    w[1].as_str(),
                    "material" | "pair" | "store" | "file" | "ring"
                ))
            || (w[0] == "connection" && w[1] == "string")
            || (matches!(
                w[0].as_str(),
                "recovery" | "backup" | "device" | "verification"
            ) && matches!(w[1].as_str(), "code" | "codes"))
    }) {
        return true;
    }
    parts.iter().any(|part| {
        // `creds2` and `pat2` are the exact word with an index.
        EXACT.contains(&part.trim_end_matches(|c: char| c.is_ascii_digit()))
            // A stem anywhere in one joined word counts, whatever
            // glue stands before it, as long as what follows says only
            // how the value is held: `clientsecretstring` and
            // `sessioncredentialbytes` are compounds, while
            // `tokenizer`, `secretary` and `author` carry a suffix
            // that makes another word.
            || STEMS.iter().any(|stem| {
                part.match_indices(stem).any(|(at, _)| {
                    let rest = &part[at + stem.len()..];
                    rest.is_empty() || suffix(rest)
                })
            })
            || part.match_indices("key").any(|(at, _)| {
                let (before, rest) = (&part[..at], &part[at + 3..]);
                (!before.is_empty()
                    && key_modifier(before)
                    && (rest.is_empty() || rest == "s" || suffix(rest)))
                    // `keymaterial` and `keyfile` in joined form.
                    // `keyboard`, `keynote` and `keypath` carry a
                    // suffix that makes another word, so the list
                    // here is narrower than [`suffix`].
                    || (before.is_empty()
                        && matches!(rest, "material" | "file" | "files" | "ring"))
            })
    })
}

/// Most percent-decoding rounds judging or redaction will do. Each
/// round that changes anything shortens the text, so ordinary input
/// reaches a fixed point long before this; a value still changing at
/// the bound was nested on purpose, and the caller fails closed
/// instead of reading a half-decoded spelling as a clean one.
const MAX_PERCENT_ROUNDS: usize = 32;

/// Text with its percent escapes decoded to a fixed point, so a
/// credential spelling can't hide behind `%3D`, `%40` or another round
/// of encoding, or `None` when the nesting outlasts
/// [`MAX_PERCENT_ROUNDS`]. Only judging and redaction read this;
/// nothing sends it.
pub(crate) fn percent_decoded(text: &str) -> Option<String> {
    let mut text = text.to_string();
    for _ in 0..MAX_PERCENT_ROUNDS {
        let decoded = percent_decoded_round(&text);
        if decoded == text {
            return Some(text);
        }
        text = decoded;
    }
    // One more reading decides whether the bound or the text ran out:
    // a value that settled exactly at the bound is still readable.
    (percent_decoded_round(&text) == text).then_some(text)
}

fn percent_decoded_round(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether decoded text carries a named credential anywhere a parameter
/// could stand. Every `=` and `:` answers, with the name read back to
/// the last separator — query, fragment, matrix, comma and pipe lists,
/// a slash, a quote, or an earlier `=` — so `?x=1,token=…`,
/// `user/token=…`, a nested `q=token=…` and a JSON `"token": "…"` are
/// one question rather than four lists. A comma isn't a standard query
/// separator, which doesn't matter here: a front end or a list parser
/// that treats it as one is exactly the habit the wrapper won't lean
/// on. The value has to hold something, so `token=` and `token=&x=1`
/// stay absent, and a colon doing ordinary work (`https:`, a time, a
/// search qualifier like `author:`) names no credential.
fn named_credential(text: &str) -> bool {
    let bytes = text.as_bytes();
    let separator = |b: u8| {
        matches!(
            b,
            b'?' | b'&'
                | b'#'
                | b';'
                | b','
                | b'|'
                | b'/'
                | b'\\'
                | b' '
                | b'\t'
                | b'\n'
                | b'\r'
                | b'('
                | b')'
                | b'{'
                | b'}'
                | b'<'
                | b'>'
                | b'"'
                | b'\''
                | b'`'
                | b'='
                | b':'
        )
    };
    for (i, &b) in bytes.iter().enumerate() {
        if !matches!(b, b'=' | b':') {
            continue;
        }
        // The value, with the spacing and quoting JSON puts around it
        // already gone. Nothing, or another separator, is no value.
        let rest = text[i + 1..].trim_start_matches([' ', '\t', '"', '\'', '`']);
        if rest.is_empty() || rest.starts_with(['&', '#', ';', ',', '|', '?', '}', ']', ')']) {
            continue;
        }
        let mut start = i;
        while start > 0 && !separator(bytes[start - 1]) {
            start -= 1;
        }
        let key = text[start..i].trim_matches([' ', '\t', '"', '\'']);
        if !key.is_empty() && credential_key(key) {
            return true;
        }
    }
    false
}

/// Whether a target's query, fragment or path parameters carry a
/// credential of their own. Every parameter answers, not only
/// `access_token`, and the escapes come off first, since
/// `user%3Faccess_token%3D…` is the same request spelled for a front
/// end that decodes it. Nesting past the decoding bound answers yes,
/// because a value nobody can finish reading isn't a clean one.
fn credential_parameter(value: &str) -> bool {
    percent_decoded(value).is_none_or(|decoded| named_credential(&decoded))
}

/// Whether any segment of `value` holds userinfo with a password: a
/// colon before an `@` in the same slash-, query- or list-cut segment,
/// with the escapes already off when the caller decoded first. This is
/// the shape that can't be a branch, a tag or an email address, unlike
/// a bare `user@host`, so it's what a positional whose place says
/// nothing answers for. The scheme's own colon stands in a segment of
/// its own (`https:`), which is why cutting first doesn't make every
/// URL a password.
fn password_shaped(value: &str) -> bool {
    value
        .split(['/', '\\', '?', '#', ';', ',', '|', ' ', '\t'])
        .any(|segment| {
            segment
                .rsplit_once('@')
                .is_some_and(|(before, host)| !host.is_empty() && before.contains(':'))
        })
}

/// What credential a value carries when only a password or a named
/// parameter counts: the reading for a place that isn't a target, such
/// as a run's positional or a clone's branch. A token-only user name
/// isn't one there, because `user@example.com` and `foo@bar` have the
/// same shape and the place doesn't say a host belongs in it.
pub(crate) fn password_or_parameter_credential(value: &str) -> Option<&'static str> {
    let value = value.trim();
    if credential_parameter(value) {
        return Some("a credential in its query or fragment");
    }
    let decoded = percent_decoded(value);
    if decoded.is_none() {
        return Some("percent-encoding nested too deeply to read");
    }
    if password_shaped(value) || decoded.as_deref().is_some_and(password_shaped) {
        return Some("a password in userinfo");
    }
    None
}

/// A JSON value that keeps every key occurrence, in order.
///
/// `serde_json::Value` keeps the last duplicate key, so
/// `{"token":"…","token":""}` read as a body with no token in it
/// while gh sent the original bytes, and a large first `body` beside
/// a small second one hid from the content guard the same way. Which
/// occurrence GitHub's front end keeps is exactly the habit this
/// wrapper won't lean on, so one reader that loses nothing serves
/// the credential check, the content guard and the admin field set.
#[derive(Debug, Clone)]
pub(crate) enum Json {
    Null,
    Bool,
    Number,
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn parse(bytes: &[u8]) -> Option<Json> {
        serde_json::from_slice(bytes).ok()
    }

    /// Every string under this value, duplicates included.
    pub(crate) fn strings(&self, out: &mut Vec<String>) {
        match self {
            Json::String(s) => out.push(s.clone()),
            Json::Array(items) => items.iter().for_each(|v| v.strings(out)),
            Json::Object(pairs) => pairs.iter().for_each(|(_, v)| v.strings(out)),
            _ => {}
        }
    }

    /// Whether anything material stands here: a non-blank string or a
    /// number, at any depth. `false`, `null`, `[]`, `{}` and `""`
    /// carry no credential however the key above them is named, while
    /// a number can be a PIN, so `{"token":false}` runs and
    /// `{"token":123456}` doesn't.
    fn material(&self) -> bool {
        match self {
            Json::String(s) => !s.trim().is_empty(),
            Json::Number => true,
            Json::Array(items) => items.iter().any(Json::material),
            Json::Object(pairs) => pairs.iter().any(|(_, v)| v.material()),
            Json::Null | Json::Bool => false,
        }
    }
}

impl<'de> serde::Deserialize<'de> for Json {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Json, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Json;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, _: bool) -> Result<Json, E> {
                Ok(Json::Bool)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Json, E> {
                Ok(Json::Number)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Json, E> {
                Ok(Json::Number)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Json, E> {
                Ok(Json::Number)
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::String(v.to_string()))
            }
            fn visit_string<E>(self, v: String) -> Result<Json, E> {
                Ok(Json::String(v))
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_none<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Json, D::Error> {
                <Json as serde::Deserialize>::deserialize(d)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Json::Array(items))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut pairs = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    pairs.push(pair);
                }
                Ok(Json::Object(pairs))
            }
        }
        d.deserialize_any(Visitor)
    }
}

/// Whether a key asks a server to read the call as another method:
/// `_method` in any nesting, or a method-override name. Server
/// support for either spelling is unverified, and refusing the
/// spelling is simpler than pricing a GraphQL POST as a read while
/// an override beside it says DELETE.
pub(crate) fn method_override_key(key: &str) -> bool {
    let Some(decoded) = percent_decoded(key) else {
        return true;
    };
    decoded
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .filter(|s| !s.is_empty())
        .any(|segment| {
            let lower = segment.to_ascii_lowercase();
            lower == "_method" || lower == "_http_method" || method_override_header(segment)
        })
}

/// [`method_override_key`] for a header name, where the override is
/// spelled with hyphens: `X-HTTP-Method-Override`, `X-HTTP-Method`,
/// `X-Method-Override` and their case spellings. A plain `Method`
/// header isn't one, since nothing reads it as an override.
pub(crate) fn method_override_header(name: &str) -> bool {
    let parts = key_components(name.trim());
    parts.iter().any(|p| p == "method")
        && (parts.iter().any(|p| p == "override")
            || parts.iter().any(|p| p == "http")
            || parts.first().is_some_and(|p| p == "x"))
        && parts.len() > 1
}

/// Whether a JSON body carries a credential: a credential-named key
/// with material under it at any depth, every duplicate occurrence
/// counted, or a string that's wholly a credential-bearing value.
/// Prose inside a string stays prose, since a body that mentions a
/// URL in a sentence is a body; the string answers only when the
/// whole of it is the shaped value.
fn json_credential(value: &Json) -> bool {
    match value {
        Json::Object(pairs) => pairs.iter().any(|(key, held)| {
            (percent_decoded(key).is_none_or(|k| credential_key(&k)) && held.material())
                || (method_override_key(key) && held.material())
                || json_credential(held)
        }),
        Json::Array(items) => items.iter().any(json_credential),
        Json::String(s) => field_value_credential(s),
        _ => false,
    }
}

/// Whether one api field or JSON string value is wholly a
/// credential-bearing value, encoded spellings included. Whitespace is
/// what tells a value from prose here: `body=see https://u:pw@… for
/// it` is text gh posts, while the URL standing alone as the value is
/// a target the request carries, and a JSON object or array standing
/// alone gets read as JSON however it's spaced.
fn field_value_credential(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    let Some(decoded) = percent_decoded(value) else {
        return true;
    };
    for candidate in [value, decoded.trim()] {
        if candidate.starts_with(['{', '[']) {
            if let Some(json) = Json::parse(candidate.as_bytes()) {
                if json_credential(&json) {
                    return true;
                }
                continue;
            }
        }
        if candidate.starts_with('<') && xml_credential(candidate) {
            return true;
        }
        let shaped = |text: &str| {
            named_credential(text)
                || password_shaped(text)
                || embedded_url_credential(text)
                || override_parameter(text)
        };
        if !candidate.chars().any(char::is_whitespace) && shaped(candidate) {
            return true;
        }
        // Parameter text on several lines isn't prose for holding
        // newlines: `access_token=…\nx=1` in a field file is a form
        // body, while a paragraph has spaces on its lines.
        let lines: Vec<&str> = candidate
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.len() > 1
            && lines.iter().all(|l| !l.chars().any(char::is_whitespace))
            && lines.iter().any(|l| shaped(l))
        {
            return true;
        }
    }
    false
}

/// Whether text carries a schemeful URL with userinfo of its own,
/// wherever the URL stands. A named-parameter scan can't see
/// `callback=https://u:…@evil.example/x`, because `callback` names
/// no credential and the password isn't a parameter of anything; a
/// token standing where the user name belongs counts too, since it
/// can't be told from somebody else's user name. `git` and
/// `x-access-token` with nothing after them stay, as they do on a
/// target.
fn embedded_url_credential(text: &str) -> bool {
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let after = &rest[at + 3..];
        let end = after
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '"' | '\'' | '<' | '>')
            })
            .unwrap_or(after.len());
        let authority = &after[..end];
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            if userinfo.contains(':') || !matches!(userinfo, "git" | "x-access-token") {
                return true;
            }
        }
        rest = &after[end.min(after.len())..];
        if rest.is_empty() {
            break;
        }
    }
    false
}

/// The credential-named XML elements in `text`, as `(name start,
/// value start)` for each one with material inside it. A namespace
/// prefix isn't part of the name that matters, attributes answer
/// through the named-parameter scan beside this, and an empty or
/// self-closing element carries nothing.
fn xml_credential_elements(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(open) = text[i..].find('<') {
        let start = i + open;
        let Some(close) = text[start..].find('>') else {
            break;
        };
        let tag = &text[start + 1..start + close];
        i = start + close + 1;
        if tag.starts_with(['/', '!', '?']) || tag.trim_end().ends_with('/') {
            continue;
        }
        let name = tag
            .split(|c: char| c.is_whitespace())
            .next()
            .unwrap_or("")
            .rsplit(':')
            .next()
            .unwrap_or("");
        if name.is_empty() || !credential_key(name) {
            continue;
        }
        let value_start = start + close + 1;
        let value = &text[value_start..];
        let end = value.find('<').unwrap_or(value.len());
        if !value[..end].trim().is_empty()
            || value.starts_with("<![CDATA[")
                && value
                    .get(9..)
                    .is_some_and(|v| !v.split("]]>").next().unwrap_or("").trim().is_empty())
        {
            out.push((start, value_start));
        }
    }
    out
}

fn xml_credential(text: &str) -> bool {
    !xml_credential_elements(text).is_empty()
}

/// Whether parameter text carries a method override, in any
/// separator spelling the named-credential scan reads.
fn override_parameter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().any(|(i, &b)| {
        if !matches!(b, b'=' | b':') {
            return false;
        }
        let rest = text[i + 1..].trim_start_matches([' ', '\t', '"', '\'', '`']);
        if rest.is_empty() || rest.starts_with(['&', '#', ';', ',', '|', '?', '}', ']', ')']) {
            return false;
        }
        let mut start = i;
        while start > 0
            && !matches!(
                bytes[start - 1],
                b'?' | b'&'
                    | b'#'
                    | b';'
                    | b','
                    | b'|'
                    | b'/'
                    | b'\\'
                    | b' '
                    | b'\t'
                    | b'\n'
                    | b'\r'
                    | b'('
                    | b')'
                    | b'{'
                    | b'}'
                    | b'<'
                    | b'>'
                    | b'"'
                    | b'\''
                    | b'`'
                    | b'='
                    | b':'
            )
        {
            start -= 1;
        }
        let key = text[start..i].trim_matches([' ', '\t', '"', '\'']);
        !key.is_empty() && method_override_key(key)
    })
}

/// What credential a `gh api` field carries, when it carries one: a
/// credential-named key at any nesting (`token`, `a[access_token]`,
/// `config[secret]`, an escaped spelling) with something under it, or
/// a value that's wholly a credential-bearing URL, parameter string
/// or JSON body.
///
/// A field is the endpoint's query in another spelling — gh moves
/// fields into the URL for a read and beside `--input` — so judging
/// only the endpoint let `api -X GET user -f access_token=…` run the
/// call `api user?access_token=…` refuses. The key answers whatever
/// the method, because which fields GitHub reads as a credential on a
/// write isn't a habit to lean on either; the price is real, since a
/// call that means to send a token as data (checking or revoking one,
/// a webhook's secret) can't run through the pacer. A typed `@file` or
/// `@-` value answers here only for its key, because the wrapper
/// reads the content itself after the snapshot and judges it the way
/// it judges `--input` — an earlier reading stopped at the key, so
/// `-F data=@file` carrying `{"token":"…"}` ran the call the inline
/// spelling refuses.
pub(crate) fn api_field_credential(pair: &str, typed: bool) -> Option<&'static str> {
    let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
    if value.trim().is_empty() {
        return None;
    }
    // A leading dash is pflag's, not the key's: `-f --repo=…` is a field
    // whose key merely looks like a flag, and the dashes carry no meaning.
    let key = key.trim_start_matches('-');
    if percent_decoded(key).is_none_or(|k| credential_key(&k)) {
        return Some("a credential under a credential-named field");
    }
    if method_override_key(key) {
        return Some("a method override");
    }
    if typed && value.starts_with('@') {
        return None;
    }
    field_value_credential(value).then_some("a credential in a field value")
}

/// What credential a request body carries, when it carries one: a
/// `gh api --input` body and the content of a typed `@file` or `@-`
/// field alike, since gh sends both as data and the place a token
/// stood in shouldn't decide whether anyone read it.
///
/// JSON gets read as JSON with every duplicate key kept, so a
/// credential key with material under it refuses at any depth while
/// prose in a body string stays prose and `{"token":false}` carries
/// nothing to refuse. Anything else answers for what it could be: a
/// form-encoded `access_token=…` is the same request without the
/// braces, a URL with userinfo counts wherever it stands
/// (`callback=https://u:…@evil.example/x` named no credential
/// parameter at all), an XML `<token>…</token>` element counts, and
/// a `_method` override refuses in either shape. Raw text stays
/// stricter than a JSON string on purpose, because a `--input` file
/// is the request itself rather than a place for prose: a paragraph
/// mentioning `token=example` refuses there, while the same sentence
/// inside `{"body":"…"}` runs.
pub(crate) fn api_input_credential(bytes: &[u8]) -> Option<&'static str> {
    if let Some(json) = Json::parse(bytes) {
        return json_credential(&json).then_some("a credential in the request body");
    }
    let text = String::from_utf8_lossy(bytes);
    let Some(decoded) = percent_decoded(&text) else {
        return Some("percent-encoding nested too deeply to read in the request body");
    };
    [text.as_ref(), decoded.as_str()]
        .iter()
        .find_map(|candidate| {
            if override_parameter(candidate) {
                Some("a method override in the request body")
            } else if named_credential(candidate)
                || password_shaped(candidate)
                || embedded_url_credential(candidate)
                || xml_credential(candidate)
            {
                Some("a credential in the request body")
            } else {
                None
            }
        })
}

/// What credential the content of a typed `@file` or `@-` field
/// carries. The content is one field value, so it meets the inline
/// value's reading rather than `--input`'s: JSON and XML answer
/// however they're spaced, parameter text and a URL with userinfo
/// answer when they stand as the value, and a Markdown body that
/// mentions `token=example` in a sentence stays the prose it is.
/// That keeps `-F body=@notes.md` and a GraphQL query file running
/// while `-F data=@file` holding `{"token":"…"}` refuses exactly as
/// the inline spelling does.
pub(crate) fn api_field_file_credential(bytes: &[u8]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(bytes);
    if override_parameter(text.trim()) && !text.trim().chars().any(char::is_whitespace) {
        return Some("a method override in a field file");
    }
    field_value_credential(&text).then_some("a credential in a field file")
}

/// The scheme and authority of a value, even when the host after the
/// userinfo is empty. [`parse_authority`] answers `None` there because
/// there's no host to judge, but `https://user:secret@/o/r` still
/// carries the secret, and the credential check has to see it.
fn authority_like(value: &str) -> Option<(Option<String>, &str)> {
    fn authority_run(text: &str) -> Option<&str> {
        let rest = text.trim_start_matches(['/', '\\']);
        (text.len() - rest.len() >= 2).then_some(rest)
    }
    let (scheme, rest) = if let Some(rest) = authority_run(value) {
        (None, rest)
    } else {
        let (scheme, after) = value.split_once(':')?;
        if !valid_scheme(scheme) {
            return None;
        }
        let scheme = scheme.to_ascii_lowercase();
        let rest = if KNOWN_SCHEMES.contains(&scheme.as_str()) {
            after.trim_start_matches(['/', '\\'])
        } else {
            authority_run(after)?
        };
        (Some(scheme), rest)
    };
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    Some((scheme, &rest[..end]))
}

/// What credential a target carries of its own, when it carries one:
/// userinfo that isn't a plain safe user name, or a credential
/// parameter in its query or fragment.
///
/// Judging only the host left the same host wide open. A clone of
/// `https://other:secret@github.com/o/r`, a token standing where the
/// user name belongs, `api user?access_token=…` and the same spellings
/// in `$GH_REPO`, a gist, an extension or a checkout all ran beside the
/// proved token, and whether real gh retains the other credential on
/// every route is exactly the habit this wrapper won't lean on. So a
/// password always refuses, empty userinfo included in the refusal
/// rather than argued over, and a user name alone refuses unless it's
/// one that can't be a token: `git` where SSH or a bare spelling would
/// put it, and the configured account or `x-access-token` with nothing
/// after it elsewhere. That keeps `git@github.com:o/r.git`,
/// `ssh://git@github.com/o/r` and `https://<account>@github.com/o/r`
/// running, while a token-only authority can't be told from somebody
/// else's user name and goes with it.
///
/// A bare value counts only when what stands after the `@` looks like a
/// host — a dot, a port, or a path with a repository under it — or a
/// password colon stands before it, because a branch called `foo@bar`
/// is a branch. The value itself never appears in the answer.
pub fn target_credential(value: &str, account: &str) -> Option<&'static str> {
    let value = value.trim();
    if credential_parameter(value) {
        return Some("a credential in its query or fragment");
    }
    let decoded = percent_decoded(value);
    if decoded.is_none() {
        return Some("percent-encoding nested too deeply to read");
    }
    // Both spellings answer. The original catches userinfo an escape
    // disguised (`%67it@…` isn't `git`), and the decoded one catches a
    // password whose `@`, colon or separators were the escaped part,
    // which is how `user:secret%40github.com/o` ran as a bare word.
    target_userinfo(value, account)
        .or_else(|| decoded.as_deref().and_then(|d| target_userinfo(d, account)))
}

/// The userinfo half of [`target_credential`], for one spelling.
fn target_userinfo(value: &str, account: &str) -> Option<&'static str> {
    if password_shaped(value) {
        return Some("userinfo of its own");
    }
    let safe = |userinfo: &str, scheme: Option<&str>, scp: bool| {
        !userinfo.contains(':')
            && if scp || scheme == Some("ssh") {
                userinfo == "git"
            } else {
                userinfo.eq_ignore_ascii_case(account)
                    || matches!(userinfo, "x-access-token" | "git")
            }
    };
    if let Some((scheme, authority)) = authority_like(value) {
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            if !safe(userinfo, scheme.as_deref(), false) {
                return Some("userinfo of its own");
            }
        }
        return None;
    }
    // The scp-like form, read where `repository_target` reads it.
    let scp = value.split(['?', '#']).next().unwrap_or("");
    for (at, _) in scp.match_indices('@').rev() {
        let (user, rest) = (&scp[..at], &scp[at + 1..]);
        if user.is_empty() || user.contains(['/', '\\']) {
            continue;
        }
        if let Some((host, _)) = rest.split_once(':') {
            if !host.is_empty() && !host.contains(['/', '\\', '@']) {
                return (!safe(user, None, true)).then_some("userinfo of its own");
            }
        }
    }
    let parts = bare_parts(value);
    let first = parts.first().copied().unwrap_or("");
    if let Some((userinfo, host)) = first.rsplit_once('@') {
        // The place already says a target belongs here, so userinfo
        // with anything under it counts however the host is spelled:
        // a token before a single-label host (`SECRET@intranet/r`)
        // ran while a dot or a third part was required. A bare
        // `foo@bar` still doesn't, since nothing stands under it.
        let host_shaped = parts.len() >= 2 || host.contains(['.', ':']);
        if host_shaped && !host.is_empty() && !safe(userinfo, None, false) {
            return Some("userinfo of its own");
        }
    }
    None
}

/// Text as a message or a record may show it, with anything
/// credential-shaped taken out and ordinary prose left standing.
///
/// Judging and showing want opposite biases. [`split_authority`] says
/// what gh would read in a position the wrapper judges, while this
/// scrubber runs over every token a record holds — a search query, a
/// `--template`, the second URL in a comma-separated list, a file path,
/// a refusal sentence — so it assumes a credential could hide anywhere
/// credential-shaped, without needing to know what a URL is. The
/// redactor it replaces knew only `://` and the scp-like form, which is
/// why every half-spelled target the parser learned to judge went into
/// the audit in full.
///
/// Four passes do the work, in this order, and applying the whole
/// function to its own output changes nothing:
///
/// 1. Userinfo goes first, one whitespace token at a time and before
///    anything splits a token on delimiters. Splitting first was the
///    leak: commas, semicolons, parentheses and apostrophes are valid
///    URL sub-delimiters, so `https://user:secret,rest@tenant/o/r`
///    reached the audit, an alias banner, an endpoint's command and a
///    parent's working directory with the secret in place, and `?`,
///    `#`, `/` and `\` inside a password did the same. Each `@` now
///    deletes back to the start of its authority — the first scheme
///    or separator run in the token that no password colon precedes,
///    else a flag or key prefix, else the token itself — which
///    over-approximates on purpose: a list whose first URL has no
///    userinfo can lose that URL to the second one's password, and an
///    `@scope` path under a scheme goes with it. An `@` with nothing
///    credential-shaped before it stays, which keeps `@mention` and
///    `o/@user` readable. A target's query or fragment then goes
///    whole, so a value behind a comma in it can't stand orphaned.
/// 2. The text splits on whitespace, commas, semicolons, quotes and
///    brackets, delimiters kept, and each segment loses any userinfo
///    and target tail the first pass left in a shape it didn't claim.
///    Email addresses lose their local part, and a `body=@file` field
///    loses its key, because neither can be told from userinfo
///    without knowing the position.
/// 3. A `Bearer` or `Basic` scheme loses the value after it, since a
///    header value can stand in free text with no header name beside
///    it. Ordinary prose survives: "bearer token" and "basic auth" keep
///    their nouns, and `Basic` needs a credential-shaped value, so
///    "basic checks" isn't a credential.
/// 4. A named credential loses everything from its value to the end of
///    the text. The name answers by its components
///    ([`credential_key`]), percent escapes come off first so
///    `token%3D…` counts, and `:` or `=` may stand behind spaces and
///    a closing quote, so JSON counts. A space counts too when the
///    word after the name is credential-shaped, which is why
///    `token <secret>` goes while "the stored token has a shape" and
///    a refusal that mentions an Authorization header read exactly as
///    they did. Nothing after a named credential is shown at all,
///    because its value may hold spaces; in a sentence or a joined
///    argument summary that can cost the words after it, and not
///    recording the value is worth more.
///
/// Free text stays free text beyond that. A bare token standing where a
/// search query, a label, a branch or a file path belongs looks exactly
/// like a query, so no scrubber can take it out without taking the
/// query with it; the records' claim says so rather than promising
/// this function can't be fooled.
pub fn strip_credentials(text: &str) -> String {
    scrub_named_credential(&scrub_bearer_values(&scrub_segments(&scrub_tokens(text))))
}

/// Each whitespace token with its userinfo and target tail gone, the
/// whitespace itself kept. This runs before any delimiter splitting,
/// because a password may hold every delimiter the segment pass knows.
fn scrub_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    for (at, c) in text.char_indices() {
        if c.is_whitespace() {
            out.push_str(&scrub_token(&text[start..at]));
            out.push(c);
            start = at + c.len_utf8();
        }
    }
    out.push_str(&scrub_token(&text[start..]));
    out
}

fn scrub_token(token: &str) -> String {
    // An escaped delimiter is still a delimiter. The plain reading
    // wanted a literal `@`, so `https://user:secret%40github.com/o/r`
    // refused the call and then recorded the password in full, and an
    // escaped colon, slash, comma or query mark did the same work.
    // The decoded reading therefore answers whenever scrubbing it
    // would take something out; when it wouldn't, the token keeps its
    // escapes exactly as spelled, so an ordinary `%40` in a search
    // query or a branch doesn't move. Nesting past the decoding bound
    // can't be read at all, and a record won't carry it.
    if token.contains('%') {
        match percent_decoded(token) {
            None if !token.is_empty() => return "<redacted>".to_string(),
            Some(decoded) if decoded != token => {
                let clean = scrub_token_plain(&decoded);
                if clean != decoded {
                    return clean;
                }
            }
            _ => {}
        }
    }
    scrub_token_plain(token)
}

fn scrub_token_plain(token: &str) -> String {
    let mut out = token.to_string();
    let mut floor = 0;
    while let Some(rel) = out[floor..].find('@') {
        let at = floor + rel;
        let chunk = &out[floor..at];
        // A mention, a jq filter or a path segment standing on its own:
        // nothing before the `@`, or a separator right before it with
        // no password colon anywhere in the chunk. A password ending
        // in a slash has that colon, so it doesn't get this pass.
        if at == floor || (chunk.ends_with(['/', '\\', '=']) && !chunk.contains(':')) {
            floor = at + 1;
            continue;
        }
        let start = floor + userinfo_start(chunk);
        if start >= at {
            floor = at + 1;
            continue;
        }
        out.drain(start..=at);
        floor = start;
    }
    truncate_target_tail(&out, false).to_string()
}

/// Where the userinfo in `chunk` — a token up to an `@` — may begin.
///
/// A scheme or a separator run counts only when no colon precedes it,
/// because a colon before it is a password colon and the scheme is
/// then inside the password, however it spells itself. The first such
/// marker wins rather than the last, for the same reason. Without a
/// marker, opening punctuation and a plausible flag or key prefix
/// stay, and everything else is the userinfo.
fn userinfo_start(chunk: &str) -> usize {
    let lower = chunk.to_ascii_lowercase();
    let mut marker: Option<(usize, usize)> = None;
    let mut note = |start: usize, end: usize| {
        if !chunk[..start].contains(':') && marker.is_none_or(|(seen, _)| start < seen) {
            marker = Some((start, end));
        }
    };
    for scheme in KNOWN_SCHEMES {
        let needle = format!("{scheme}:");
        let mut search = 0;
        while let Some(rel) = lower[search..].find(&needle) {
            let at = search + rel;
            let after = &chunk[at + needle.len()..];
            let separators = after.len() - after.trim_start_matches(['/', '\\']).len();
            note(at, at + needle.len() + separators);
            search = at + needle.len();
        }
    }
    for (at, c) in chunk.char_indices() {
        if c == ':' {
            let after = &chunk[at + 1..];
            let separators = after.len() - after.trim_start_matches(['/', '\\']).len();
            if separators >= 2 {
                note(at, at + 1 + separators);
            }
        }
        if matches!(c, '/' | '\\')
            && !chunk[..at].ends_with(['/', '\\'])
            && chunk[at..].len() - chunk[at..].trim_start_matches(['/', '\\']).len() >= 2
        {
            let run = chunk[at..].len() - chunk[at..].trim_start_matches(['/', '\\']).len();
            note(at, at + run);
        }
    }
    if let Some((_, end)) = marker {
        return end;
    }
    let punct = chunk.len()
        - chunk
            .trim_start_matches(['(', '[', '{', '"', '\'', '`', '<'])
            .len();
    let rest = &chunk[punct..];
    if let Some(long) = rest.strip_prefix("--") {
        if let Some(eq) = long.find('=') {
            if plausible_flag_name(&long[..eq]) {
                return punct + 2 + eq + 1;
            }
        }
        return punct;
    }
    if rest.len() > 1 && rest.starts_with('-') && rest.as_bytes()[1].is_ascii_alphanumeric() {
        return punct + if rest[2..].starts_with('=') { 3 } else { 2 };
    }
    if let Some(eq) = rest.find('=') {
        let key = &rest[..eq];
        if !key.is_empty()
            && key.len() <= 48
            && key
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return punct + eq + 1;
        }
    }
    punct
}

fn scrub_segments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    for (at, c) in text.char_indices() {
        if c.is_whitespace()
            || matches!(
                c,
                ',' | ';' | '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
        {
            out.push_str(&scrub_segment(&text[start..at]));
            out.push(c);
            start = at + c.len_utf8();
        }
    }
    out.push_str(&scrub_segment(&text[start..]));
    out
}

fn plausible_flag_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn scrub_segment(segment: &str) -> String {
    if segment.is_empty() {
        return String::new();
    }
    // A structural prefix and nothing more. Peeling only the first `=`
    // of a plausible long flag matters, since a password can contain
    // one, and a shorthand is one letter however much stands after it.
    let mut prefix = 0;
    if let Some(long) = segment.strip_prefix("--") {
        if let Some(eq) = long.find('=') {
            if plausible_flag_name(&long[..eq]) {
                prefix = 2 + eq + 1;
            }
        }
    } else if segment.len() > 1
        && segment.starts_with('-')
        && segment.as_bytes()[1].is_ascii_alphanumeric()
    {
        prefix = if segment[2..].starts_with('=') { 3 } else { 2 };
    }
    let mut schemeful = false;
    let rest = &segment[prefix..];
    for scheme in KNOWN_SCHEMES {
        if rest
            .get(..scheme.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
            && rest.as_bytes().get(scheme.len()) == Some(&b':')
        {
            let after = &rest[scheme.len() + 1..];
            let slashes = after.len() - after.trim_start_matches(['/', '\\']).len();
            prefix += scheme.len() + 1 + slashes;
            schemeful = true;
            break;
        }
    }
    let value = truncate_target_tail(&segment[prefix..], schemeful);
    format!("{}{}", &segment[..prefix], drop_userinfo(value))
}

/// A segment without its query or fragment, when the rest of it looks
/// like a target. A scheme settles that outright; otherwise a slash, a
/// backslash, an `@`, a colon or a dotted name before the mark, or an
/// `=` after it, does. Prose punctuation isn't a target, so `changed?`,
/// `#123` and `C#` stand.
fn truncate_target_tail(value: &str, schemeful: bool) -> &str {
    for (at, c) in value.char_indices() {
        if !matches!(c, '?' | '#') {
            continue;
        }
        let before = &value[..at];
        let dotted = before.bytes().enumerate().any(|(i, b)| {
            b == b'.'
                && i > 0
                && before.as_bytes()[i - 1].is_ascii_alphanumeric()
                && before
                    .as_bytes()
                    .get(i + 1)
                    .is_some_and(|b| b.is_ascii_alphanumeric())
        });
        if schemeful
            || before.contains(['/', '\\', '@', ':'])
            || dotted
            || value[at + 1..].contains('=')
        {
            return before;
        }
    }
    value
}

fn drop_userinfo(value: &str) -> String {
    let mut out = value.to_string();
    let mut from = 0;
    while let Some(rel) = out[from..].find('@') {
        let at = from + rel;
        let start = out[..at].rfind(['/', '\\']).map_or(0, |i| i + 1);
        if start == at {
            from = at + 1;
        } else {
            out.drain(start..=at);
            from = start;
        }
    }
    out
}

/// A `Bearer` or `Basic` scheme with its value replaced, wherever the
/// pair stands in free text. The word after the scheme is the whole
/// value here, because these schemes carry one opaque run; the header
/// name, when there is one, takes the rest of the line in the next pass.
fn scrub_bearer_values(text: &str) -> String {
    // ASCII lower-casing keeps every byte offset where it was.
    let lower = text.to_ascii_lowercase();
    let mut out = String::new();
    let mut cursor = 0;
    let mut search = 0;
    while search < text.len() {
        let Some((at, word)) = ["bearer", "basic"]
            .iter()
            .filter_map(|word| lower[search..].find(word).map(|p| (search + p, *word)))
            .min_by_key(|(at, _)| *at)
        else {
            break;
        };
        let after_word = at + word.len();
        let rest = &text[after_word..];
        let spaces = rest.len() - rest.trim_start().len();
        let boundary = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
        if !boundary || spaces == 0 {
            search = after_word;
            continue;
        }
        // An opening quote isn't part of the value it quotes.
        let mut start = after_word + spaces;
        while text[start..].starts_with(['"', '\'', '`']) {
            start += 1;
        }
        let raw = &text[start..];
        let end = raw
            .char_indices()
            .find(|(_, c)| {
                c.is_whitespace()
                    || matches!(
                        c,
                        ',' | ';'
                            | '"'
                            | '\''
                            | '`'
                            | '('
                            | ')'
                            | '['
                            | ']'
                            | '{'
                            | '}'
                            | '<'
                            | '>'
                    )
            })
            .map_or(raw.len(), |(i, _)| i);
        // Sentence punctuation after the value stays with the sentence.
        let value = raw[..end].trim_end_matches(['.', '!', '?']);
        let prose = matches!(
            value.to_ascii_lowercase().as_str(),
            "token"
                | "tokens"
                | "auth"
                | "authentication"
                | "credential"
                | "credentials"
                | "header"
                | "headers"
                | "scheme"
                | "access"
        );
        let credential_shaped = value.len() >= 16
            || value.bytes().any(|b| {
                b.is_ascii_digit() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-' | b'.')
            })
            || value.bytes().filter(|b| b.is_ascii_uppercase()).count() >= 2;
        if value.is_empty() || prose || (word == "basic" && !credential_shaped) {
            search = after_word;
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push_str("<redacted>");
        cursor = start + value.len();
        search = cursor;
    }
    out.push_str(&text[cursor..]);
    out
}

/// A named credential with everything from its value on gone.
///
/// The name answers by its components ([`credential_key`]) rather than
/// a spelling list, because the list is what `apikey=`, `pwd=`,
/// `credential=`, `auth=`, `oauth=`, `session=`, `jwt=`, `Bearer:` and
/// `Bearer=` all walked past. Percent escapes come off before the
/// scan, so `token%3D…` and `token%253D…` count, while text with no
/// named credential in it keeps its escapes exactly as spelled. A
/// space introduces the value too when the word after the name is
/// credential-shaped — a digit, a symbol, capitals or real length —
/// which takes `token <secret>` without taking "the stored token has
/// a shape", "auth status" or "basic checks".
fn scrub_named_credential(text: &str) -> String {
    let Some(decoded) = percent_decoded(text) else {
        return "<redacted>".to_string();
    };
    let bytes = decoded.as_bytes();
    // Brackets belong to the name: `a[token]=…` refused as a
    // parameter while it stayed whole in free text, because the
    // scan wouldn't read back past the `]`.
    let key_char =
        |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']');
    // The earliest name wins, so `http.extraheader=Authorization: …`
    // stops at the git key rather than inside its value. The second
    // number is the separator, or the end of the name for a space.
    let mut best: Option<(usize, usize, u8)> = None;
    let mut note = |start: usize, at: usize, kind: u8| {
        if best.is_none_or(|(seen, _, _)| start < seen) {
            best = Some((start, at, kind));
        }
    };
    for (i, &b) in bytes.iter().enumerate() {
        if !matches!(b, b':' | b'=') || decoded[i + 1..].trim().is_empty() {
            continue;
        }
        let mut end = i;
        while end > 0 && matches!(bytes[end - 1], b' ' | b'\t' | b'"' | b'\'') {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && key_char(bytes[start - 1]) {
            start -= 1;
        }
        if start < end && credential_key(&decoded[start..end]) {
            note(start, i, b);
        }
    }
    let shaped = |raw: &str| {
        let value = raw.trim_matches(['"', '\'', '`', ',', ';', ')', ']', '}', '.', '!', '?', '(']);
        !value.is_empty()
            && value.bytes().any(|b| b.is_ascii_alphanumeric())
            && !value.starts_with(['-', '<'])
            && !matches!(
                value.to_ascii_lowercase().as_str(),
                "token"
                    | "tokens"
                    | "auth"
                    | "authentication"
                    | "authorization"
                    | "credential"
                    | "credentials"
                    | "header"
                    | "headers"
                    | "scheme"
                    | "access"
                    | "variable"
                    | "variables"
                    | "configuration"
            )
            // A hyphen or a dot alone isn't enough here, because
            // ordinary prose is full of both ("the credential gh-paced
            // proved"); a real value beside one brings a digit, capitals
            // or length with it.
            && (value.len() >= 20
                || value
                    .bytes()
                    .any(|b| b.is_ascii_digit() || matches!(b, b'+' | b'/' | b'=' | b'_'))
                || value.bytes().filter(|b| b.is_ascii_uppercase()).count() >= 2)
    };
    let mut i = 0;
    while i < bytes.len() {
        if !key_char(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && key_char(bytes[i]) {
            i += 1;
        }
        let end = i;
        if !credential_key(decoded[start..end].trim_end_matches(['-', '.'])) {
            continue;
        }
        let mut j = end;
        while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if j > end && j < bytes.len() {
            let word = decoded[j..].split_whitespace().next().unwrap_or("");
            if shaped(word) {
                note(start, end, b' ');
            }
        }
    }
    for (start, value_start) in xml_credential_elements(&decoded) {
        note(start, value_start - 1, b'>');
    }
    let Some((_, at, kind)) = best else {
        return text.to_string();
    };
    let mut out = if kind == b' ' {
        decoded[..at].to_string()
    } else {
        decoded[..=at].to_string()
    };
    if kind != b'=' {
        out.push(' ');
    }
    out.push_str("<redacted>");
    out
}

/// An api field name as a message may show it, or `<field>`.
///
/// GitHub's fields begin with a lower-case letter or an underscore and
/// hold letters, digits and `_-.`, with bracketed sub-keys or indexes
/// after them (`nested[key]`, `key[]`, `key[0]`). Anything else standing
/// where a key belongs — an empty key, a phrase, a shouting word, an
/// address — may itself be the secret a caller spelled there, and the
/// value beside it was already dropped to a byte count.
pub(crate) fn shown_field_name(name: &str) -> String {
    let part = |s: &str, digit_first: bool| {
        !s.is_empty()
            && s.bytes().next().is_some_and(|b| {
                b.is_ascii_lowercase() || b == b'_' || (digit_first && b.is_ascii_digit())
            })
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            && s.bytes()
                .last()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    let (base, mut rest) = match name.find('[') {
        Some(at) => (&name[..at], &name[at..]),
        None => (name, ""),
    };
    let mut plausible = name.len() <= 64 && part(base, false);
    while plausible && !rest.is_empty() {
        match rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            Some((inside, after)) => {
                plausible = inside.is_empty() || part(inside, true);
                rest = after;
            }
            None => plausible = false,
        }
    }
    if plausible {
        strip_credentials(name)
    } else {
        "<field>".to_string()
    }
}

/// The scheme and authority host of a schemeful URL, when `value` is one.
///
/// This is [`split_authority`] with a scheme required, so a protocol-
/// relative value and a plain path answer `None`, while a half-spelled
/// known scheme names its host: `https:tenant/o/r` and
/// `https:///tenant/o/r` are URLs here, not just `https://tenant/o/r`.
/// Judging a spelling git would have written canonically is the safer
/// direction for a credential request's `url=` line, since the host is
/// compared with the configured one either way and a value nobody can
/// read a host from still refuses. A scheme's default port is no port
/// at all, so `ssh://git@github.com:22/o/r` still targets github.com.
pub fn url_host(value: &str) -> Option<(String, String)> {
    let authority = split_authority(value)?;
    Some((authority.scheme?, authority.host))
}

/// A bare value's path parts, with its query or fragment and its trailing
/// slashes already gone and its empty parts collapsed. Backslashes
/// separate parts the way slashes do, and a query is cut first so
/// `o/r?x/y` can't grow a third part. Collapsing is what makes
/// `intranet/o//r` the three parts it plainly spells: keeping the empty
/// part made the repository empty, so nothing judged the host. A
/// leading separator is the one empty part that stays, because it's
/// what says `/o/r/x` is a local path rather than a host.
fn bare_parts(value: &str) -> Vec<&str> {
    let text = value
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches(['/', '\\']);
    let mut parts: Vec<&str> = text
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    if text.starts_with(['/', '\\']) {
        parts.insert(0, "");
    }
    parts
}

/// A bare value's first part without its userinfo, beside whether userinfo
/// stood there at all. `--repo=user:pass@tenant/o/r` used to make the
/// whole `user:pass@tenant` the host, which refused the call and then
/// printed the password in the refusal.
fn bare_host(first: &str) -> (&str, bool) {
    match first.rsplit_once('@') {
        Some((userinfo, host)) => (host, !userinfo.is_empty()),
        None => (first, false),
    }
}

/// An unknown scheme a target value names without an authority, when its
/// colon isn't doing one of the jobs a bare target gives it.
///
/// [`split_authority`] wants two separators after an unknown scheme, so
/// `custom:tenant.ghe.com` and `custom:tenant/o/r` carried no scheme
/// and no host anyone judged, and both ran. There's nothing to compare
/// with the configured host there — the transport itself is the
/// refusal, exactly as it is for `file://` — so this only answers
/// whether a scheme stands there at all, lower-cased. Three bare shapes
/// keep their colons, because each one is already judged as what it is:
///
/// - `HOST:OWNER/REPO` (`other.example.invalid:o/r`), which gh reads as
///   an owner on the configured host, so two bare parts with something
///   after the colon aren't a scheme;
/// - `HOST:PORT/OWNER/REPO` and its target-path kin, where what follows
///   the colon in the first part is a port or nothing;
/// - a first part holding userinfo (`user:pass@tenant/o/r`), whose host
///   the bare reading already judges. The scp-like `git@host:o/r` needs
///   no exemption, since an `@` before the colon isn't a scheme at all.
///
/// A value with no path gets no exemption, a port included:
/// `tenant.ghe.com:8443` alone names no repository anyone could run,
/// and letting it through for its port would reopen the same hole under
/// a more plausible spelling. A query or fragment doesn't supply the
/// path either, since [`bare_parts`] cuts it first.
pub fn unknown_scheme_target(value: &str) -> Option<String> {
    let value = value.trim();
    let (scheme, _) = value.split_once(':')?;
    if !valid_scheme(scheme) {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    if KNOWN_SCHEMES.contains(&scheme.as_str()) {
        return None;
    }
    let parts = bare_parts(value);
    let first = parts.first().copied().unwrap_or("");
    // The colon has to stand in the first part. It does whenever the
    // scheme is real, since a scheme holds no separator; a query's
    // colon is already gone with the query.
    let after = first.split_once(':').map(|(_, after)| after)?;
    let exempt = match parts.len() {
        0 | 1 => false,
        2 => !after.is_empty(),
        _ => first.contains('@') || after.is_empty() || after.bytes().all(|b| b.is_ascii_digit()),
    };
    (!exempt).then_some(scheme)
}

/// An unknown scheme a `gh api` endpoint names, however few separators
/// stand behind its colon.
///
/// An endpoint isn't a bare repository, so the exemptions
/// [`unknown_scheme_target`] keeps don't belong here: no owner, port or
/// userinfo reading makes `custom:/repos/o/r/hooks` a path gh serves,
/// and the api loop never asked the question at all, so that line and
/// `custom:tenant.ghe.com/repos/o/r/hooks` classified as ordinary
/// writes while `custom://…` refused. A colon in the first segment,
/// before any query, is therefore a scheme whenever what stands before
/// it could be one and isn't a scheme the api line already judges. A
/// search qualifier stands behind a slash or a query mark and keeps
/// its colon, an escaped colon answers through the decoded reading,
/// and nesting past the decoding bound has already refused as a
/// credential spelling.
pub(crate) fn unknown_scheme_endpoint(value: &str) -> Option<String> {
    let read = |value: &str| {
        let value = value.trim();
        let head = value.split(['?', '#']).next().unwrap_or("");
        let first = head.split(['/', '\\']).next().unwrap_or("");
        let (scheme, _) = first.split_once(':')?;
        if !valid_scheme(scheme) {
            return None;
        }
        let scheme = scheme.to_ascii_lowercase();
        (!KNOWN_SCHEMES.contains(&scheme.as_str())).then_some(scheme)
    };
    read(value).or_else(|| percent_decoded(value).and_then(|d| read(&d)))
}

/// Whether a value bears a URL or an scp-like target, encoded
/// spellings included, as opposed to a name, a date or a local path.
/// A clone's `--filter=blob:none` keeps its colon, since nothing
/// stands under it, while `--reference=custom:/evil/o/r` names a
/// transport with a path behind it.
pub(crate) fn url_bearing(value: &str) -> bool {
    let read = |value: &str| {
        split_authority(value).is_some()
            || (unknown_scheme_endpoint(value).is_some() && value.contains(['/', '\\', '@']))
            || {
                // Userinfo with something under it bears a target
                // even with no colon anywhere: a clone flag carrying
                // `SYNTHSECRET@evil.example/o/r` wasn't URL-bearing
                // enough to reach target judgement, so a token-only
                // bare target ran while the schemeful spelling
                // refused. A branch like `foo@bar/baz` keeps its
                // exemption, since nothing there looks like a host
                // with a repository under it.
                let parts = bare_parts(value);
                parts.first().is_some_and(|first| {
                    first.rsplit_once('@').is_some_and(|(userinfo, host)| {
                        !userinfo.is_empty()
                            && !host.is_empty()
                            && (first.contains(':') || host.contains('.') || parts.len() >= 3)
                    })
                })
            }
    };
    read(value) || percent_decoded(value).is_some_and(|d| read(&d))
}

/// The host a repository value names, when it names one. This is
/// [`repository_target`] without the scheme, for callers that only
/// compare hosts.
pub fn repository_host(value: &str) -> Option<String> {
    repository_target(value).map(|(_, host)| host)
}

/// The scheme and host a repository value names, from one parse, when it
/// names a host. The scheme is `Some` only when the value spelled one;
/// a protocol-relative, scp-like or bare value answers `None` for it,
/// because gh chooses the transport there and the wrapper shouldn't be
/// told a scheme nobody wrote.
///
/// One parse is the point. Taking the scheme from a loose reader and
/// the host from a stricter one let `--repo https:/tenant/o/r`,
/// `repo clone https:///tenant/o/r` and `GH_REPO=//tenant/o/r` run,
/// since each half thought the other had judged the value. Order
/// matters just as much: an authority first, because judging the bare
/// reading of `https:github.com/o/r` beside it would refuse github.com
/// for the bogus host `https:github.com`, then the scp-like form, then
/// the bare parts.
///
/// Gh accepts more than `[HOST/]OWNER/REPO`, and a value doesn't stop
/// being explicit because it has five parts. Checked against the
/// installed gh behind a fake store and a local proxy: a full URL in any
/// scheme it knows, `.git` or not, in `--repo` or in `$GH_REPO`, and the
/// scp-like `git@HOST:OWNER/REPO.git` both aim the call at that host. A
/// schemeful value needs no path here (`https:tenant` names a host), and
/// a bare `HOST:OWNER/REPO` still isn't scp-like, because gh reads the
/// whole first part as an owner on the configured host and the `@` is
/// what makes the host a host.
///
/// Two bare parts are an owner and a repository, three name a host
/// outright, and four or more are judged when something says the first
/// part is a host rather than a directory: it held userinfo, it carries
/// a dot or a port, the fourth part is a GitHub target's (`pull`,
/// `issues`, …), or a fifth real part stands there, since a repository
/// position holding five parts is a URL path or a line gh rejects, and
/// neither should run unjudged on the spelling alone. That keeps
/// `a/b/c/d`, `o/r`, `other.example.invalid:o/r` and `release-1.2/fix`
/// where they were, while `intranet/o/r/pull/1` and
/// `intranet/o/r/tree/main` name their host. Empty parts collapse
/// before anything counts them, so `intranet/o//r` is three parts and
/// an empty part doesn't count toward five, while a leading separator
/// still says the value is a local path.
pub fn repository_target(value: &str) -> Option<(Option<String>, String)> {
    let value = value.trim();
    if let Some(authority) = split_authority(value) {
        return Some((authority.scheme, authority.host));
    }
    // The scp-like form, on the last `@` that can introduce it: a
    // password can hold an `@` of its own, and a path can hold one too
    // (`git@tenant:o/r@x`), so an `@` counts only when nothing before it
    // is a path and the host after it holds no further `@`.
    let scp = value.split(['?', '#']).next().unwrap_or("");
    for (at, _) in scp.match_indices('@').rev() {
        let (user, rest) = (&scp[..at], &scp[at + 1..]);
        if user.is_empty() || user.contains(['/', '\\']) {
            continue;
        }
        if let Some((host, _)) = rest.split_once(':') {
            if !host.is_empty() && !host.contains(['/', '\\', '@']) {
                let host = normalize_hostname(host);
                if !host.is_empty() {
                    return Some((None, host));
                }
            }
        }
    }
    let parts = bare_parts(value);
    let (host, userinfo) = bare_host(parts.first().copied().unwrap_or(""));
    if host.is_empty() || matches!(host, "." | "..") || parts.len() < 3 {
        return None;
    }
    let judged = parts.len() == 3
        || userinfo
        || host.contains(['.', ':'])
        || parts.get(3).is_some_and(|kind| {
            matches!(
                *kind,
                "pull" | "issues" | "discussions" | "projects" | "artifacts"
            )
        })
        || parts.len() >= 5;
    let host = normalize_hostname(host);
    (judged && !host.is_empty()).then_some((None, host))
}

/// The scheme and host of a target URL, in the looser spellings a
/// positional or a URL flag can carry.
///
/// A target doesn't stop naming a host without `scheme://`:
/// `ssh://git@tenant/...` and `git://tenant/...` already named theirs
/// and were waved through for not being https, while
/// `https:tenant/o/r/pull/1`, `https:/tenant/...`, `//tenant/...` and
/// a bare `tenant/o/r/pull/1` named one too. Whether gh resolves each
/// of those today is gh's habit rather than a promise, which is the
/// same reasoning that judges `--parent` at all, so the host refuses by
/// name in every spelling, and a schemeful value needs no path to name
/// one. A protocol-relative value reports https, since that's where gh
/// would take it.
///
/// A bare value counts only when its path is a GitHub target's, with a
/// real owner and repository under the host, because a branch name can
/// hold slashes and dots and `release-1.2/fix` is nobody's host. The
/// host itself may have any shape, though: requiring a dot or a port
/// let `pr view intranet/o/r/pull/1` run unjudged, while the repository
/// position beside it already took a host of any shape because the
/// place a word stands in says what it is. A dotted branch that really
/// does spell a target path was already refused, so the single label
/// costs nothing new there. The gist reading keeps its `gist.` prefix,
/// since nothing else distinguishes a gist path.
pub fn target_url_host(value: &str) -> Option<(String, String)> {
    if let Some(authority) = split_authority(value) {
        return Some((
            authority.scheme.unwrap_or_else(|| "https".to_string()),
            authority.host,
        ));
    }
    let parts = bare_parts(value);
    let (host, _) = bare_host(parts.first().copied().unwrap_or(""));
    if host.is_empty() || matches!(host, "." | "..") {
        return None;
    }
    let target_path = matches!(
        parts.as_slice(),
        [_, _, _, kind, ..]
            if matches!(
                *kind,
                "pull"
                    | "issues"
                    | "discussions"
                    | "projects"
                    | "artifacts"
                    | "actions"
                    | "releases"
                    | "tree"
                    | "blob"
                    | "commit"
                    | "commits"
                    | "compare"
                    | "wiki"
                    | "packages"
                    | "codespaces"
                    | "security"
                    | "settings"
            )
    ) || matches!(
        parts.as_slice(),
        [_, _, _, ..] if host.to_ascii_lowercase().starts_with("gist.")
    );
    let host = normalize_hostname(host);
    (target_path && !host.is_empty()).then_some(("https".to_string(), host))
}

/// The scheme and host of a value that's plainly URL- or host-shaped,
/// for a positional whose place doesn't say it's a target.
///
/// A run, a release, a workflow, a codespace, `browse` and a project
/// each take an ID or a name today, so nothing judged a URL standing
/// there; whether gh accepts one tomorrow is the same future-gh
/// bargain the unknown-flag refusal exists for. Shape is all this can
/// judge, so it asks for a lot of it: an authority in any spelling, a
/// bare GitHub target path, an scp-like value, or a dotted or ported
/// host with at least an owner and a repository under it. A tag, a
/// run ID, a branch like `release-1.2/fix`, a path and a name all stay
/// what they were.
pub fn url_shaped_host(value: &str) -> Option<(String, String)> {
    if let Some(found) = target_url_host(value) {
        return Some(found);
    }
    // The scp-like form names its host outright, whatever the place.
    let parts = bare_parts(value);
    if parts.len() < 3 {
        return repository_target(value)
            .filter(|_| value.contains('@'))
            .map(|(scheme, host)| (scheme.unwrap_or_else(|| "ssh".to_string()), host));
    }
    let (host, userinfo) = bare_host(parts.first().copied().unwrap_or(""));
    if host.is_empty() || matches!(host, "." | "..") {
        return None;
    }
    let host = normalize_hostname(host);
    (userinfo || (host.contains(['.', ':']) && valid_hostname(&host)))
        .then_some(("https".to_string(), host))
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
    // A plain endpoint path has no authority, and that's the ordinary
    // case. A protocol-relative or half-spelled URL does name a host, so
    // it isn't left to where gh happens to join it today; any scheme
    // other than https or http isn't an api URL at all, and the wrapper
    // refuses the scheme itself rather than judging its host.
    let authority = split_authority(endpoint)?;
    if !matches!(authority.scheme.as_deref(), None | Some("https" | "http")) {
        return None;
    }
    let host = authority.host;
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

/// The GitHub host a gist host belongs to: `gist.github.com` is
/// github.com's gist name, `gist.tenant.ghe.com` a tenant's, and an
/// Enterprise host serves gists under `gist.` beside its own name the
/// same way. Gh's own gist help spells a gist
/// `https://gist.github.com/OWNER/ID`, so judging that name as another
/// host refused every documented gist URL on the configured host, while
/// leaving it unmapped would let a tenant's gist name pass as nobody's.
/// A host with nothing after `gist.` isn't a gist host.
pub fn gist_base_host(host: &str) -> Option<String> {
    let host = normalize_hostname(host);
    let base = host.strip_prefix("gist.")?;
    (!base.is_empty()).then(|| base.to_string())
}

/// Whether `target` is the configured host or that host's gist name.
/// The configured name itself answers first, so a login stored for a
/// host that merely begins with `gist.` still matches itself.
pub fn gist_host_of(target: &str, configured: &str) -> bool {
    same_hostname(target, configured)
        || gist_base_host(target).is_some_and(|b| same_hostname(&b, configured))
}

/// The host a git credential request names, when it may be answered
/// for `account` at all.
///
/// The whole request is read, and anything the reader doesn't know
/// refuses it. Knowing four exact keys and stopping at the blank line
/// was the hole: git really sends `password=`, `credential=` beside
/// `authtype=`, `wwwauth[]=`, `state[]=` and `capability[]=`, a
/// `path=` can carry a token parameter, cased duplicates like `Host=`
/// stood beside the real line, and content after the blank line went
/// to gh byte for byte because nothing past it was even looked at. The
/// same reading covers `get`, `store` and `erase`, since the caller
/// decides the operation and this decides whether the request is
/// clean. A `store` carrying a password therefore refuses however
/// ordinary git makes that line: the pacer only answers with the login
/// it proved, and it won't hand gh another credential to decide
/// about. A clean `store` or `erase` naming the configured host still
/// runs exactly as spelled.
///
/// What runs is narrow on purpose. The request is UTF-8, its lines end
/// in LF or CRLF, one blank line may terminate it with nothing behind
/// that line, and EOF may terminate it instead. Each line is one exact
/// lower-case key git documents, with no spacing around the key and no
/// whitespace or control character in the value, because git writes
/// none of that and a value somebody padded isn't the value that was
/// judged. `protocol`, `host`, `path`, `username` and `url` stand at
/// most once with something in them, `capability[]` may repeat for the
/// capabilities git has, and an empty field is absent as it always
/// was. Credential and helper-state keys, an unknown or cased key, a
/// malformed line and a contradiction between the URL and the lines
/// beside it all refuse. A request with no host stays gh's to reject,
/// since it exits without a credential and absence names no target. A
/// plain-http request refuses here rather than leaning on gh's helper
/// refusing it: the wrapper is the one promising the token never rides
/// unencrypted, and that promise shouldn't rest on another program
/// keeping its habit.
pub fn credential_host(request: &[u8], account: &str) -> Result<Option<String>, String> {
    let malformed = |why: &str| {
        format!(
            "the git credential request {why}, so gh-paced can't tell what gh would answer \
             for; it only passes a request it can read whole"
        )
    };
    let text = std::str::from_utf8(request).map_err(|_| malformed("isn't UTF-8"))?;
    if text.contains('\0') {
        return Err(malformed("holds a NUL byte"));
    }
    // Lines, with CRLF read as the line ending it is and a bare CR left
    // standing for the value check below to refuse. One trailing blank
    // line terminates the request; anything behind a blank line, a
    // second blank included, is content nobody judged.
    let mut lines: Vec<&str> = Vec::new();
    if !text.is_empty() {
        let mut parts: Vec<&str> = text.split('\n').collect();
        if text.ends_with('\n') {
            parts.pop();
        }
        for (n, part) in parts.iter().enumerate() {
            let line = part.strip_suffix('\r').unwrap_or(part);
            if line.is_empty() {
                if n + 1 != parts.len() {
                    return Err(malformed("carries content after its blank line"));
                }
                break;
            }
            lines.push(line);
        }
    }
    let mut host: Option<String> = None;
    let mut protocol: Option<String> = None;
    let mut username: Option<String> = None;
    let mut path: Option<String> = None;
    let mut url_path: Option<String> = None;
    let mut seen: Vec<&str> = Vec::new();
    let note = |slot: &mut Option<String>, value: String, what: &str| match slot {
        Some(seen) if *seen != value => Err(format!("the git credential request names two {what}")),
        _ => {
            *slot = Some(value);
            Ok(())
        }
    };
    let other_login = || {
        format!(
            "the git credential request asks for a login that isn't {account}, and \
             gh-paced only answers for the configured one"
        )
    };
    for line in lines {
        let Some((key, value)) = line.split_once('=') else {
            return Err(malformed("holds a line that isn't a key and a value"));
        };
        if key.is_empty()
            || key != key.trim()
            || value.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(malformed("holds a line git wouldn't write"));
        }
        // Keys git uses to carry a credential or helper state, in
        // either direction. The value never appears in the refusal.
        if matches!(
            key,
            "password"
                | "credential"
                | "authtype"
                | "wwwauth[]"
                | "state[]"
                | "ephemeral"
                | "password_expiry_utc"
                | "oauth_refresh_token"
                | "quit"
                | "continue"
        ) {
            if value.is_empty() {
                continue;
            }
            return Err(format!(
                "the git credential request carries a credential or helper state of its own, \
                 and gh-paced only answers with the stored login it proved for {account}; a \
                 store that means to save a password belongs to the real gh, run by hand"
            ));
        }
        if key == "capability[]" {
            if value.is_empty() {
                continue;
            }
            if !matches!(value, "authtype" | "state") {
                return Err(malformed("names a capability gh-paced doesn't know"));
            }
            continue;
        }
        if !matches!(key, "protocol" | "host" | "path" | "username" | "url") {
            return Err(malformed("holds a key gh-paced doesn't know for it"));
        }
        // An empty field is absent, for every field alike.
        if value.is_empty() {
            continue;
        }
        if seen.contains(&key) {
            return Err(malformed("names one of its fields twice"));
        }
        seen.push(match key {
            "protocol" => "protocol",
            "host" => "host",
            "path" => "path",
            "username" => "username",
            _ => "url",
        });
        match key {
            "protocol" => note(&mut protocol, value.to_ascii_lowercase(), "protocols")?,
            "host" => {
                if target_credential(value, account).is_some() || !valid_hostname(value) {
                    return Err(malformed("names a host that isn't a hostname"));
                }
                note(&mut host, normalize_hostname(value), "hosts")?;
            }
            "path" => {
                if let Some(what) = target_credential(value, account) {
                    return Err(format!(
                        "the git credential request carries {what} in its path, and gh-paced \
                         only answers with the stored login it proved for {account}"
                    ));
                }
                path = Some(value.trim_matches('/').to_string());
            }
            "username" => {
                if value != account && value != "x-access-token" {
                    return Err(other_login());
                }
                note(&mut username, value.to_string(), "logins")?;
            }
            _ => {
                // Git writes this line canonically, but the shared parser
                // reads a half-spelled one too, and judging its host is the
                // safer direction. A protocol-relative value still names no
                // protocol git could be asking over, so it refuses here.
                let unreadable = || {
                    "the git credential request names a URL gh-paced can't read a host from"
                        .to_string()
                };
                let Some((authority, userinfo)) = parse_authority(value) else {
                    return Err(unreadable());
                };
                let Some(scheme) = authority.scheme else {
                    return Err(unreadable());
                };
                note(&mut protocol, scheme, "protocols")?;
                note(&mut host, authority.host, "hosts")?;
                url_path = Some(authority.path.trim_matches('/').to_string());
                if let Some(userinfo) = &userinfo {
                    let user = userinfo.split(':').next().unwrap_or("");
                    if !user.is_empty() {
                        if user != account && user != "x-access-token" {
                            return Err(other_login());
                        }
                        note(&mut username, user.to_string(), "logins")?;
                    }
                }
                if let Some(what) = target_credential(value, account) {
                    return Err(format!(
                        "the git credential request carries {what}, and gh-paced only answers \
                         with the stored login it proved for {account}; drop the credential \
                         from the remote URL"
                    ));
                }
            }
        }
    }
    if matches!((&path, &url_path), (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() && a != b)
    {
        return Err("the git credential request names two paths".to_string());
    }
    if protocol.as_deref() == Some("http") {
        return Err(
            "the git credential request asks over plain http, and gh-paced won't hand a \
             stored token to an unencrypted request; use the https remote"
                .to_string(),
        );
    }
    if protocol.as_deref().is_some_and(|p| p != "https") {
        // The protocol itself isn't echoed: `protocol=` holds whatever
        // the caller spelled there, and naming it helps nobody more
        // than saying the request wasn't https does.
        return Err(
            "the git credential request asks over another protocol, and gh-paced only \
             answers an https request"
                .to_string(),
        );
    }
    Ok(host.filter(|h| !h.is_empty()))
}

/// The name of a `gh api -H` header the wrapper won't hand over, when the
/// header is one of those.
///
/// Gh lets a caller's `Authorization` win over the environment, so a pacer
/// that promises one real credential has to refuse the header rather than
/// hope nobody spells it. Four spellings weren't that promise, because
/// `X-Api-Key:` and `X-GitHub-Token:` reached the child beside the proved
/// token. The name therefore answers by its components, the same
/// [`credential_key`] a query parameter gets, so any header carrying a
/// token, key, secret, auth, cookie, credential, password or session
/// component refuses however somebody prefixes it, and `Host` stands
/// beside them because it retargets a request whose URL read as the
/// configured host. A benign name doesn't excuse the value either: a
/// bearer or basic credential, a named credential or a password in
/// userinfo under `Accept` is still a second credential on the wire.
/// `Accept`, `Content-Type`, `User-Agent`, `X-GitHub-Api-Version` and
/// their kin run as they did. Only a canonical name or the word
/// `credential` comes back, never the caller's spelling or value.
pub fn credential_header(header: &str) -> Option<&'static str> {
    let header = header.trim();
    let cut = header.find([':', '=', ' ', '\t']).unwrap_or(header.len());
    let name = header[..cut].trim();
    if let Some(known) = ["Authorization", "Proxy-Authorization", "Cookie", "Host"]
        .into_iter()
        .find(|blocked| name.eq_ignore_ascii_case(blocked))
    {
        return Some(known);
    }
    if percent_decoded(name).is_none_or(|n| credential_key(&n)) && !name.is_empty() {
        return Some("credential");
    }
    let value = header[cut..]
        .trim_start_matches([':', '=', ' ', '\t'])
        .trim();
    if value.is_empty() {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    let scheme = ["bearer ", "basic ", "token "]
        .iter()
        .any(|prefix| lower.starts_with(prefix) && !value[prefix.len()..].trim().is_empty());
    (scheme || password_or_parameter_credential(value).is_some()).then_some("credential")
}

/// Why an explicit target can't run under the configured identity, when it
/// names another host. `what` says where the target stood, so the refusal
/// points at the argument to change.
///
/// The target stands in the refusal only when it's a hostname after
/// normalising. Refusing an unparseable host without echoing it is the
/// whole point: every route that hands this raw text — a `--hostname`, a
/// credential request's `host=` line, a signer workflow's first part —
/// could otherwise put a password on the banner and in the audit detail,
/// which is exactly what `user:pass@tenant` used to do.
pub fn other_host_refusal(
    what: &str,
    target: &str,
    configured: &str,
    account: &str,
) -> Option<String> {
    if same_hostname(target, configured) {
        return None;
    }
    let normalized = normalize_hostname(target);
    let shown = if valid_hostname(&normalized) {
        normalized
    } else {
        "another host".to_string()
    };
    Some(format!(
        "{what} names {shown}, while this call is configured for {account} on {}; \
         gh-paced won't run it as another host's login, and it doesn't ask GitHub who that \
         would be. Configure that host outright with --hostname if it's the one you mean",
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
            // One trailing colon is an empty port, as every route reads it.
            "github.com:",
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
        // The family as gh reads it: a port still standing after
        // normalization is enterprise, and subdomains of github.com
        // and github.localhost aren't.
        for (host, var) in [
            ("tenant.ghe.com:8443", "GH_ENTERPRISE_TOKEN"),
            ("github.localhost:8080", "GH_ENTERPRISE_TOKEN"),
            ("github.com:8443", "GH_ENTERPRISE_TOKEN"),
            ("api.github.com", "GH_TOKEN"),
            ("sub.github.localhost", "GH_TOKEN"),
            ("deep.sub.ghe.com", "GH_TOKEN"),
            // Configured hosts arrive normalized, so these already lost
            // the dot and the default port.
            ("github.com.", "GH_TOKEN"),
            ("tenant.ghe.com:443", "GH_TOKEN"),
        ] {
            assert_eq!(token_variable(host), var, "{host}");
        }
        assert_eq!(token_variable("ghe.com"), "GH_ENTERPRISE_TOKEN");
        assert_eq!(
            token_variable("ghe.example.invalid:8443"),
            "GH_ENTERPRISE_TOKEN"
        );
        // The child gets the settled identity in every variable that can
        // name it, one real credential and a fake for the other family,
        // because an empty variable would let gh fall back to a stored
        // login and an ambient account would let an extension call back
        // as somebody else.
        let env = identity_env("octocat", "GitHub.com.", Some("stored"));
        assert_eq!(
            env,
            vec![
                ("GH_PACED_ACCOUNT".into(), "octocat".into()),
                ("GH_HOST".into(), "github.com".into()),
                ("GH_TEAM_HOST".into(), "github.com".into()),
                ("GH_TOKEN".into(), "stored".into()),
                ("GH_ENTERPRISE_TOKEN".into(), NO_OTHER_HOST_TOKEN.into()),
            ]
        );
        let env = identity_env("octocat", "ghe.example.invalid", Some("stored"));
        assert_eq!(env[3].0, "GH_ENTERPRISE_TOKEN");
        assert_eq!(env[4], ("GH_TOKEN".into(), NO_OTHER_HOST_TOKEN.into()));
        // The proof and a local call get the names with no token at all.
        assert_eq!(identity_env("octocat", "github.com", None).len(), 3);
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
        // Every spelling gh aims at another host names that host here,
        // however many parts it has. A default port is no port, and a bare
        // `host:owner/repo` stays an owner, as gh reads it.
        for value in [
            "https://other.example.invalid/o/r",
            "https://other.example.invalid/o/r.git",
            "HTTPS://OTHER.example.invalid:443/o/r",
            "ssh://git@other.example.invalid/o/r.git",
            "ssh://git@other.example.invalid:22/o/r.git",
            "git://other.example.invalid/o/r.git",
            "git@other.example.invalid:o/r.git",
            "https://user:pw@other.example.invalid/o/r",
        ] {
            assert_eq!(
                repository_host(value).as_deref(),
                Some("other.example.invalid"),
                "{value}"
            );
        }
        assert_eq!(
            repository_host("https://ghe.example.invalid:8443/o/r").as_deref(),
            Some("ghe.example.invalid:8443")
        );
        assert_eq!(repository_host("other.example.invalid:o/r"), None);
        assert_eq!(api_url_host("repos/o/r"), None);
        assert_eq!(
            api_url_host("HTTPS://other.example.invalid/repos/o/r").as_deref(),
            Some("other.example.invalid")
        );
        assert_eq!(
            api_url_host("https://api.github.com:443/repos/o/r").as_deref(),
            Some("github.com")
        );
        // A protocol-relative or half-spelled endpoint names a host,
        // so it isn't left to where gh happens to join it today.
        assert_eq!(
            api_url_host("//other.example.invalid/repos/o/r").as_deref(),
            Some("other.example.invalid")
        );
        assert_eq!(
            api_url_host("https:other.example.invalid/repos/o/r").as_deref(),
            Some("other.example.invalid")
        );
        assert_eq!(api_url_host("repos/o/r"), None);
        assert_eq!(
            url_host("HtTp://api.github.com/repos/o/r").map(|(s, _)| s),
            Some("http".into())
        );
        assert_eq!(
            credential_header("authorization: Bearer x"),
            Some("Authorization")
        );
        assert_eq!(credential_header(" Cookie: a=b"), Some("Cookie"));
        assert_eq!(
            credential_header("Host: other.example.invalid"),
            Some("Host")
        );
        assert_eq!(credential_header("Accept: application/json"), None);
        assert_eq!(credential_header("X-Authorization: x"), Some("credential"));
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
            credential_host(b"protocol=https\nhost=GitHub.com\n\n", "octocat").unwrap(),
            Some("github.com".into())
        );
        assert_eq!(credential_host(b"", "octocat").unwrap(), None);
        assert!(credential_host(b"protocol=http\nhost=github.com\n\n", "octocat").is_err());
        assert!(credential_host(b"protocol=HTTP\nhost=github.com\n\n", "octocat").is_err());
        // A gist name belongs to the host beside it, in every family,
        // and a login stored for a gist-shaped name still matches itself.
        assert!(gist_host_of("gist.github.com", "github.com"));
        assert!(gist_host_of("gist.tenant.ghe.com", "tenant.ghe.com"));
        assert!(gist_host_of(
            "gist.ghe.example.invalid",
            "ghe.example.invalid"
        ));
        assert!(gist_host_of("gist.intranet", "intranet"));
        assert!(gist_host_of("gist.example.invalid", "gist.example.invalid"));
        assert!(!gist_host_of("gist.tenant.ghe.com", "github.com"));
        assert!(!gist_host_of("gist.", "github.com"));
        assert_eq!(
            gist_base_host("gist.tenant.ghe.com").as_deref(),
            Some("tenant.ghe.com")
        );
        assert!(credential_host(b"host=a.invalid\nhost=b.invalid\n", "octocat").is_err());
        // The whole request as one URL, and a username that isn't the
        // configured login. Neither was read before.
        assert_eq!(
            credential_host(b"url=https://tenant.ghe.com/o/r\n\n", "octocat")
                .unwrap()
                .as_deref(),
            Some("tenant.ghe.com")
        );
        assert!(credential_host(b"url=http://github.com/o/r\n\n", "octocat").is_err());
        assert!(credential_host(
            b"protocol=https\nhost=github.com\nusername=other\n\n",
            "octocat"
        )
        .is_err());
        assert!(credential_host(
            b"protocol=https\nhost=github.com\nusername=octocat\n\n",
            "octocat"
        )
        .is_ok());
        assert!(credential_host(
            b"protocol=https\nhost=github.com\nprotocol=http\n\n",
            "octocat"
        )
        .is_err());
        // Spellings of the same target agree, and a trailing slash or a
        // bare host doesn't make a repository nobody's.
        assert!(same_hostname("github.com:443", "github.com"));
        assert!(same_hostname("github.com:0443", "github.com."));
        assert!(!same_hostname(
            "ghe.example.invalid:8443",
            "ghe.example.invalid"
        ));
        assert_eq!(
            repository_host("tenant.ghe.com/o/r/").as_deref(),
            Some("tenant.ghe.com")
        );
        assert_eq!(repository_host("o/r/"), None);
        for value in [
            "tenant.ghe.com/o/r/pull/1",
            "https:tenant.ghe.com/o/r/pull/1",
            "https:/tenant.ghe.com/o/r/pull/1",
            "//tenant.ghe.com/o/r/pull/1",
            "ssh://git@tenant.ghe.com/o/r/pull/1",
        ] {
            assert_eq!(
                target_url_host(value).map(|(_, h)| h).as_deref(),
                Some("tenant.ghe.com"),
                "{value}"
            );
        }
        assert_eq!(target_url_host("release-1.2/fix"), None);
        assert_eq!(target_url_host("patch-1"), None);
        assert!(retargeting_git_variable("GIT_CONFIG_KEY_0"));
        assert!(retargeting_git_variable("GIT_CONFIG_PARAMETERS"));
        assert!(retargeting_git_variable("GIT_TEMPLATE_DIR"));
        assert!(retargeting_git_variable("GIT_SSH_COMMAND"));
        assert!(retargeting_git_variable("GIT_DIR"));
        assert!(retargeting_git_variable("GIT_SSL_CAINFO"));
        assert!(!retargeting_git_variable("GIT_INDEX_FILE"));
        // The exact credential spellings a review found closed but
        // untested: a host and a URL that disagree in either order,
        // git's blank line, and the default port. Empty fields are
        // absent, for every field alike.
        for request in [
            &b"protocol=https\nhost=github.com\nurl=https://tenant.ghe.com/o/r\n\n"[..],
            b"url=https://tenant.ghe.com/o/r\nhost=github.com\n\n",
            b"protocol=https\nurl=https://tenant.ghe.com/o/r\nhost=github.com\n\n",
        ] {
            assert!(credential_host(request, "octocat").is_err(), "{request:?}");
        }
        // Content past the blank line refuses rather than riding to
        // gh unread, which is what stopping the reading there did.
        assert!(credential_host(
            b"protocol=https\nhost=github.com\n\nhost=tenant.ghe.com\nprotocol=http\n",
            "octocat"
        )
        .is_err());
        assert_eq!(
            credential_host(b"protocol=https\nhost=github.com:443\n\n", "octocat")
                .unwrap()
                .as_deref(),
            Some("github.com")
        );
        for request in [
            &b"url=\nprotocol=https\nhost=github.com\n\n"[..],
            b"protocol=\nhost=github.com\n\n",
            b"host=\nprotocol=https\nhost=github.com\nusername=\n\n",
            b"url=\n\n",
        ] {
            assert!(credential_host(request, "octocat").is_ok(), "{request:?}");
        }
        // An empty port is no port, and a loose spelling drops its
        // scheme's default just as the absolute form does.
        assert_eq!(
            repository_host("https://github.com:/o/r").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            target_url_host("https://github.com:/o/r/pull/1")
                .map(|(_, h)| h)
                .as_deref(),
            Some("github.com")
        );
        assert_eq!(
            target_url_host("ssh:github.com:22/o/r/pull/1")
                .map(|(_, h)| h)
                .as_deref(),
            Some("github.com")
        );
        assert_eq!(
            target_url_host("git:github.com:9418/o/r")
                .map(|(_, h)| h)
                .as_deref(),
            Some("github.com")
        );
        assert_eq!(
            target_url_host("ssh:tenant.ghe.com:2222/o/r")
                .map(|(_, h)| h)
                .as_deref(),
            Some("tenant.ghe.com:2222")
        );
        let why = other_host_refusal("`--repo`", "ghe.example.invalid", "github.com", "octocat")
            .expect("another host refuses");
        assert!(why.contains("octocat on github.com"), "{why}");
        assert!(other_host_refusal("`--repo`", "GitHub.com.", "github.com", "octocat").is_none());
    }

    #[test]
    fn one_authority_parser_reads_every_spelling() {
        let read = |v: &str| split_authority(v).map(|a| (a.scheme, a.host, a.path));
        for (value, scheme, host, path) in [
            (
                "https://user:pw@Tenant.GHE.com:443/o/r?x=1#frag",
                Some("https"),
                "tenant.ghe.com",
                "o/r",
            ),
            ("HTTPS:tenant", Some("https"), "tenant", ""),
            ("https:/tenant/o/r", Some("https"), "tenant", "o/r"),
            ("https:///tenant/o/r", Some("https"), "tenant", "o/r"),
            ("https:////tenant/o/r", Some("https"), "tenant", "o/r"),
            ("https:\\\\tenant\\o\\r", Some("https"), "tenant", "o/r"),
            (
                "//api.github.com/repos/o/r/hooks",
                None,
                "api.github.com",
                "repos/o/r/hooks",
            ),
            ("///tenant/o/r", None, "tenant", "o/r"),
            // Separators in any mix: a leading run is protocol-relative
            // however its slashes lean, and an unknown scheme needs two
            // of them rather than two forward ones.
            (r"\\tenant\o\r", None, "tenant", "o/r"),
            (r"\/tenant/o/r", None, "tenant", "o/r"),
            (r"/\tenant\o/r", None, "tenant", "o/r"),
            (r"\\\user:pw@tenant\o\r", None, "tenant", "o/r"),
            (r"custom:\\tenant\o\r", Some("custom"), "tenant", "o/r"),
            (r"custom:\/tenant/o/r", Some("custom"), "tenant", "o/r"),
            (r"https:\\tenant\o\r", Some("https"), "tenant", "o/r"),
            ("custom://user@tenant/o/r", Some("custom"), "tenant", "o/r"),
            ("custom:///tenant/o/r", Some("custom"), "tenant", "o/r"),
            ("custom://\\tenant/o/r", Some("custom"), "tenant", "o/r"),
            (
                "ssh://git@github.com:22/o/r.git",
                Some("ssh"),
                "github.com",
                "o/r.git",
            ),
            ("ftp:tenant:21/x", Some("ftp"), "tenant", "x"),
            ("file:///tenant/o/r", Some("file"), "tenant", "o/r"),
            // The authority ends at the query, so a query holding a path
            // doesn't give the value one, and userinfo ends at its last
            // `@` rather than its first.
            ("https://tenant?x=/o/r", Some("https"), "tenant", ""),
            ("https://a@b@tenant/o/r", Some("https"), "tenant", "o/r"),
            ("https://tenant//o//r/", Some("https"), "tenant", "o//r/"),
        ] {
            assert_eq!(
                read(value),
                Some((scheme.map(str::to_string), host.into(), path.into())),
                "{value:?}"
            );
        }
        for value in [
            "repos/o/r",
            "o/r",
            "git@tenant:o/r",
            "tenant:o/r",
            "custom:tenant/o/r",
            "custom:/tenant/o/r",
            r"custom:\tenant\o\r",
            r"\tenant\o\r",
            "https://",
            "https:",
            "https://user@/o/r",
            "https://./o/r",
            "/o/r",
            "",
        ] {
            assert_eq!(split_authority(value), None, "{value:?}");
        }
        // `url_host` still wants a scheme, so a plain path and a
        // protocol-relative value aren't URLs there.
        assert_eq!(url_host("//tenant/o/r"), None);
        assert_eq!(url_host("repos/o/r"), None);
        assert_eq!(
            url_host("https:tenant/o/r"),
            Some(("https".into(), "tenant".into()))
        );
    }

    #[test]
    fn the_scrubber_kills_a_canary_in_every_spelling_and_place() {
        let canary = "CANARY-X";
        let spellings: Vec<String> = [
            "https://user:{c}@tenant.ghe.com/o/r/pull/1",
            "https:user:{c}@tenant.ghe.com/o/r/pull/1",
            "https:/user:{c}@tenant.ghe.com/o/r",
            "https:///user:{c}@tenant.ghe.com/o/r",
            "//user:{c}@tenant.ghe.com/o/r",
            "///user:{c}@tenant.ghe.com/o/r",
            "/user:{c}@tenant.ghe.com/o/r",
            "user:{c}@tenant.ghe.com/o/r",
            "{c}@tenant.ghe.com/o/r",
            "user:{c}@tenant.ghe.com:o/r.git",
            "ssh://user:{c}@tenant/repos/o/r",
            "custom://user:{c}@tenant/o/r",
            "ext::user:{c}@tenant/o/r",
            "https://tenant/o/r?access_token={c}&x=1",
            "https://tenant/o/r?{c}",
            "tenant.ghe.com/o/r?x={c}",
            "tenant.ghe.com/o/r#{c}",
            "repos/o/r?access_token={c}",
            "https://tenant/o/user:{c}@evil/r",
            "user:{c}=1@tenant/o/r",
        ]
        .iter()
        .map(|s| s.replace("{c}", canary))
        .chain([format!("https:\\\\user:{canary}@tenant\\o\\r")])
        .collect();
        for spelling in &spellings {
            for text in [
                spelling.clone(),
                format!("--repo={spelling}"),
                format!("--repo {spelling}"),
                format!("-R{spelling}"),
                format!("-R={spelling}"),
                format!("--blocked-by=https://github.com/o/r/issues/1,{spelling}"),
                format!("\"{spelling}\""),
                format!("({spelling})"),
                format!("[{spelling};https://github.com/o/r]"),
                format!("fix {spelling} please"),
                format!("--template={spelling}"),
            ] {
                let clean = strip_credentials(&text);
                assert!(!clean.contains(canary), "{text:?} -> {clean:?}");
                assert_eq!(strip_credentials(&clean), clean, "{text:?}");
            }
        }
        // Named credentials, in the text a template or a parent process
        // could have carried. Nothing from the value on is shown,
        // because a header value holds spaces.
        for text in [
            "Authorization: Bearer CANARY-X extra words",
            "authorization:bearer CANARY-X",
            "Proxy-Authorization: Basic CANARY-X",
            "Cookie: session=CANARY-X; other=1",
            "Set-Cookie: a=CANARY-X",
            "X-Api-Key: CANARY-X",
            "-c http.extraheader=Authorization: Bearer CANARY-X",
            "credential.helper=!echo CANARY-X",
            "token=CANARY-X rest",
            "password=correct CANARY-X",
            "secret=CANARY-X",
            "access_token=CANARY-X",
            "GH_TOKEN=CANARY-X git fetch",
            "oauth_token=CANARY-X",
            "{\"token\": \"CANARY-X\"}",
            "{'password': 'CANARY-X'}",
            "--jq token=CANARY-X",
            "Bearer CANARY-X and more",
            "Basic CANARY-X and more",
            "Bearer 'CANARY-X'.",
        ] {
            let clean = strip_credentials(text);
            assert!(!clean.contains(canary), "{text:?} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{text:?}");
        }
        assert_eq!(
            strip_credentials("Authorization: Bearer CANARY-X extra"),
            "Authorization: <redacted>"
        );
        assert_eq!(
            strip_credentials("http.extraheader=Authorization: Bearer CANARY-X"),
            "http.extraheader=<redacted>"
        );
        assert_eq!(
            strip_credentials("Bearer CANARY-X and more"),
            "Bearer <redacted> and more"
        );
        assert_eq!(
            strip_credentials("--repo=https://user:pw@tenant.ghe.com/o/r"),
            "--repo=https://tenant.ghe.com/o/r"
        );
        assert_eq!(strip_credentials("-Ruser:pw@tenant/o/r"), "-Rtenant/o/r");
        assert_eq!(
            strip_credentials("--blocked-by=a,https://u:B@t/o/r/issues/2"),
            "--blocked-by=a,https://t/o/r/issues/2"
        );
        assert_eq!(strip_credentials("user@example.com"), "example.com");
    }

    #[test]
    fn the_scrubber_leaves_ordinary_text_standing() {
        for text in [
            // The refusal that mentions the header it won't carry: a name
            // counts only when a `:` or an `=` follows it.
            "a `gh api` Authorization header would win over the credential gh-paced \
             proved for acct on github.com; the configured login is the only one \
             this call may run as, so drop the header",
            "the stored token has a shape no token has, and tokenizer=x \
             secretary=y",
            "do not store GH_TOKEN or GITHUB_TOKEN here",
            "a `url...insteadOf` or `credential.helper` in a config value",
            "issue #123, C#, and what changed?",
            "bearer token, basic auth, and basic checks still run",
            "--repo o/r --web=false -R o/r --jq=@base64 @mention o/@user \
             <redacted> <arg> <field> <12 bytes>",
            "GH_PACED_ALLOW_ADMIN_API=1 fields=default_branch,allow_merge_commit \
             --hostname if it's the one you mean",
            "release-1.2/fix feature/login pr view 1 --json title,body \
             --template={{.title}}",
            "token= ",
            "--search=what? ",
        ] {
            assert_eq!(strip_credentials(text), text, "{text:?}");
        }
        // A field name is shown only when it looks like one.
        for name in [
            "default_branch",
            "clientMutationId",
            "nested[key]",
            "key[]",
            "key[0]",
            "_id",
        ] {
            assert_eq!(shown_field_name(name), name, "{name:?}");
        }
        for name in [
            "",
            "CANARY-X",
            "a b",
            "user@tenant",
            "a[CANARY]",
            "9lives",
            "a.",
        ] {
            assert_eq!(shown_field_name(name), "<field>", "{name:?}");
        }
    }

    #[test]
    fn a_repository_names_its_host_in_every_spelling() {
        for value in [
            "https://tenant/o/r",
            "https:/tenant/o/r",
            "https:///tenant/o/r",
            "https:tenant/o/r",
            "https:tenant",
            "//tenant/o/r",
            "///tenant/o/r",
            "ssh://git@tenant/o/r.git",
            "git@tenant:o/r.git",
            "user:p@ss@tenant:o/r",
            "git@tenant:o/r@x",
            "PLANTED@tenant/o/r",
            "tenant\\o\\r",
        ] {
            assert_eq!(
                repository_host(value).as_deref(),
                Some("tenant"),
                "{value:?}"
            );
        }
        // Userinfo isn't part of the host, in any position, and neither
        // is a fourth part a reason to stop judging.
        for (value, host) in [
            ("user:PLANTED@tenant.ghe.com/o/r", "tenant.ghe.com"),
            ("tenant.ghe.com/o/r/pull/1", "tenant.ghe.com"),
            ("intranet/o/r/pull/1", "intranet"),
            ("intranet/o/r/tree/main", "intranet"),
            ("intranet:8443/o/r/extra", "intranet:8443"),
            ("user:p@intranet/o/r/extra", "intranet"),
        ] {
            assert_eq!(repository_host(value).as_deref(), Some(host), "{value:?}");
        }
        // Scheme and host come from the one parse, and a value that
        // spelled no scheme isn't given one.
        assert_eq!(
            repository_target("http:tenant/o/r"),
            Some((Some("http".into()), "tenant".into()))
        );
        assert_eq!(
            repository_target("http:///tenant/o/r"),
            Some((Some("http".into()), "tenant".into()))
        );
        assert_eq!(
            repository_target("//tenant/o/r"),
            Some((None, "tenant".into()))
        );
        assert_eq!(
            repository_target("git@tenant:o/r"),
            Some((None, "tenant".into()))
        );
        assert_eq!(
            repository_target("tenant/o/r"),
            Some((None, "tenant".into()))
        );
        // Empty parts collapse before anything counts them, so an empty
        // repository part doesn't make the host beside it nobody's.
        for value in [
            "intranet/o//r",
            "intranet//o/r",
            r"intranet\o\\r",
            "intranet/o/r//pull/1",
            "tenant.ghe.com//o//r",
        ] {
            assert!(repository_host(value).is_some(), "{value:?} names a host");
        }
        assert_eq!(
            repository_host("intranet/o//r").as_deref(),
            Some("intranet")
        );
        // A leading separator is still a local path, however many empty
        // parts follow it.
        assert_eq!(repository_host("/o//r/x"), None);
        assert_eq!(repository_host(r"\o\r\x"), None);
        for value in [
            "o/r",
            "a/b/c/d",
            "other.example.invalid:o/r",
            "release-1.2/fix",
            "feature/login",
            "/o/r/x",
            "/o/r/pull/1",
            "o//r",
            "tenant//r",
            "a/b/c//e",
            "./a/b/c/d",
            "../a/b/c",
            "o/r?x/y",
            "http://",
        ] {
            assert_eq!(repository_host(value), None, "{value:?}");
        }
    }

    #[test]
    fn a_single_label_target_is_judged_like_a_dotted_one() {
        for (value, host) in [
            ("intranet/o/r/pull/1", "intranet"),
            ("localhost/o/r/issues/2", "localhost"),
            ("intranet:8443/o/r/pull/1", "intranet:8443"),
            ("user:pass@intranet/o/r/pull/1", "intranet"),
            ("gist.intranet/o/abc123", "gist.intranet"),
            ("GIST.github.com/o/abc123", "gist.github.com"),
            ("https:tenant", "tenant"),
            ("https://tenant?x=1", "tenant"),
            ("intranet/o//r/pull/1", "intranet"),
            ("intranet/o/r//pull/1", "intranet"),
            (r"\\intranet\o\r\pull\1", "intranet"),
        ] {
            assert_eq!(
                target_url_host(value).map(|(_, h)| h).as_deref(),
                Some(host),
                "{value:?}"
            );
        }
        for value in [
            "intranet//r/pull/1",
            "intranet/o//pull/1",
            "o/r/pull/1",
            "release-1.2/fix",
            "feature/login",
            "gist/o/abc123",
            "/intranet/o/r/pull/1",
        ] {
            assert_eq!(target_url_host(value), None, "{value:?}");
        }
        // An api URL through the shared parser; another scheme isn't one.
        assert_eq!(
            api_url_host("https:///api.github.com/repos/o/r").as_deref(),
            Some("github.com")
        );
        assert_eq!(api_url_host("ssh://api.github.com/repos/o/r"), None);
        assert_eq!(api_url_host("custom://api.github.com/repos/o/r"), None);
        assert_eq!(api_url_host("repos/o/r"), None);
    }

    /// An unknown scheme with no authority carried no scheme and no host
    /// anyone judged, so `custom:tenant.ghe.com` ran. The three bare
    /// shapes that keep their colons stand beside it, because refusing
    /// those would break lines gh runs on the configured host.
    #[test]
    fn an_unknown_scheme_is_a_transport_and_a_bare_colon_isnt() {
        for value in [
            "custom:tenant.ghe.com",
            "CUSTOM:tenant.ghe.com",
            "custom:tenant/o/r",
            "custom:tenant/o/r/pull/1",
            "custom:/tenant",
            r"custom:\tenant",
            "custom:tenant?x=/o/r",
            "custom:tenant#/o/r",
            "custom:tenant/",
            // No path, so no exemption: a port doesn't make a repository.
            "tenant.ghe.com:8443",
            "user:pass@tenant.ghe.com",
            "ext::sh",
        ] {
            assert!(
                unknown_scheme_target(value).is_some(),
                "{value:?} names a transport"
            );
        }
        assert_eq!(
            unknown_scheme_target("CUSTOM:tenant.ghe.com").as_deref(),
            Some("custom")
        );
        for value in [
            // Gh reads the whole first part as an owner on the configured
            // host, and a port is judged with the host beside it.
            "other.example.invalid:o/r",
            "tenant.ghe.com:8443/o/r",
            "github.com:443/o/r",
            "github.com:/o/r",
            "intranet:8443/o/r/pull/1",
            "user:pass@tenant.ghe.com/o/r",
            "git@tenant.ghe.com:o/r.git",
            "https:tenant/o/r",
            "ssh://git@tenant/o/r",
            "o/r",
            "release-1.2/fix",
            "/custom:tenant",
            "custom://tenant/o/r",
            "",
        ] {
            assert_eq!(unknown_scheme_target(value), None, "{value:?}");
        }
    }

    #[test]
    fn git_variables_deny_by_default() {
        for name in [
            "GIT_INDEX_FILE",
            "GIT_PREFIX",
            "GIT_CEILING_DIRECTORIES",
            "GIT_DISCOVERY_ACROSS_FILESYSTEM",
            "GIT_TERMINAL_PROMPT",
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_AUTHOR_DATE",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
            "GIT_COMMITTER_DATE",
            "HOME",
            "XDG_CONFIG_HOME",
            "PATH",
        ] {
            assert!(!retargeting_git_variable(name), "{name}");
        }
        for name in [
            "SSH_ASKPASS",
            "GIT_EXEC_PATH",
            "GIT_PROXY_COMMAND",
            "GIT_SSL_NO_VERIFY",
            "GIT_TRACE2_EVENT",
            "GIT_TRACE_CURL",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_PARAMETERS",
            "GIT_TEMPLATE_DIR",
            "GIT_SSH_COMMAND",
            "GIT_ASKPASS",
            "GIT_EDITOR",
            "GIT_ALLOW_PROTOCOL",
            // A prepared repository is a prepared configuration, and a
            // caller-chosen CA beside the caller's proxy is a man in
            // the middle. Both looked like mere locations.
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
            "GIT_SSL_CAINFO",
            "GIT_SSL_CAPATH",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            // Exact names, so a near miss and a name git hasn't invented
            // yet both stay out.
            "GIT_AUTHOR",
            "GIT_SSL",
            "GIT_DIR_EXTRA",
            "GIT_FUTURE_KNOB",
        ] {
            assert!(retargeting_git_variable(name), "{name}");
        }
    }

    #[test]
    fn a_refusal_echoes_only_a_validated_host() {
        let why = other_host_refusal("`--repo`", "user:CANARY-X@tenant", "github.com", "acct")
            .expect("another host refuses");
        assert!(!why.to_ascii_lowercase().contains("canary"), "{why}");
        assert!(why.contains("names another host"), "{why}");
        let why = other_host_refusal("`--repo`", "Tenant.GHE.com.", "github.com", "acct")
            .expect("another host refuses");
        assert!(why.contains("names tenant.ghe.com"), "{why}");
        let why =
            credential_host(b"protocol=CANARY-X\nhost=github.com\n\n", "octocat").unwrap_err();
        assert!(!why.contains("CANARY"), "{why}");
        assert!(why.contains("another protocol"), "{why}");
        // A half-spelled credential URL is read rather than waved past,
        // username included.
        assert!(credential_host(b"url=https:other@github.com/o/r\n\n", "octocat").is_err());
        assert_eq!(
            credential_host(b"url=https:///tenant.ghe.com/o/r\n\n", "octocat")
                .unwrap()
                .as_deref(),
            Some("tenant.ghe.com")
        );
        assert!(credential_host(b"url=//tenant.ghe.com/o/r\n\n", "octocat").is_err());
    }

    /// A password may hold every delimiter the segment pass knows, and
    /// splitting first is what put each of these in a record. The
    /// places stand beside the spellings, because a banner, an
    /// endpoint and a parent's working directory all read the same
    /// scrubber.
    #[test]
    fn a_delimiter_inside_a_password_doesnt_save_it() {
        let canary = "CANARY-X";
        let mut spellings = Vec::new();
        for d in [
            ",", ";", "(", ")", "'", "\"", "?", "#", "/", "\\", "`", "[", "]",
        ] {
            spellings.push(format!("https://user:{canary}{d}rest@tenant.ghe.com/o/r"));
            spellings.push(format!("https://user:{canary}{d}@tenant.ghe.com/o/r"));
            spellings.push(format!("https://{canary}{d}rest@tenant.ghe.com/o/r"));
            spellings.push(format!("user:{canary}{d}rest@tenant.ghe.com/o/r"));
            spellings.push(format!("//user:{canary}{d}rest@tenant.ghe.com/o/r"));
        }
        spellings.extend([
            format!("https://user:{canary},https://rest@tenant.ghe.com/o/r"),
            format!("user:{canary}/https://rest@tenant.ghe.com/o/r"),
            format!("https://user:{canary}@rest@tenant.ghe.com/o/r"),
            format!("https://tenant/o/r?x=1,{canary}"),
            format!("repos/o/r?access_token=1;{canary}"),
            format!("custom://user:{canary},rest@tenant/o/r"),
            format!("ext::user:{canary},rest@tenant/o/r"),
        ]);
        for spelling in &spellings {
            for text in [
                spelling.clone(),
                format!("--repo={spelling}"),
                format!("-R{spelling}"),
                format!("--blocked-by=https://github.com/o/r/issues/1,{spelling}"),
                format!("gh alias `pv` -> `pr view {spelling}`"),
                format!("api GET {spelling}"),
                format!("git[1] @ /home/x/{spelling}/work"),
                format!("({spelling})"),
                format!("fix {spelling} please"),
            ] {
                let clean = strip_credentials(&text);
                assert!(!clean.contains(canary), "{text:?} -> {clean:?}");
                assert_eq!(strip_credentials(&clean), clean, "{text:?}");
            }
        }
        // Fidelity where it's safe to keep: a mention, a jq filter, a
        // path segment and the first field of a list with no userinfo
        // in it.
        assert_eq!(
            strip_credentials("@mention o/@user --jq=@base64"),
            "@mention o/@user --jq=@base64"
        );
        assert_eq!(
            strip_credentials("--blocked-by=a,https://u:B@t/o/r/issues/2"),
            "--blocked-by=a,https://t/o/r/issues/2"
        );
    }

    /// Named credentials answer by components, not by a spelling list.
    #[test]
    fn a_named_credential_is_a_class_not_a_list() {
        let canary = "CANARY-X";
        for key in [
            "apikey",
            "api_key",
            "apiKey",
            "X-Api-Key",
            "pwd",
            "credential",
            "credentials",
            "auth",
            "x-auth",
            "oauth",
            "oauth_token",
            "session",
            "sessionId",
            "session_id",
            "jwt",
            "token",
            "accessToken",
            "accesstoken",
            "refresh_token",
            "client_secret",
            "private_key",
            "password",
            "passwd",
            "cookie",
            "signature",
            "GH_TOKEN",
            "bearer",
            "basic",
            "authorization",
            "secretkey",
            "authkey",
        ] {
            for text in [
                format!("search {key}={canary} rest"),
                format!("search {key}: {canary} rest"),
                format!("{{\"q\": \"{key}={canary}\"}}"),
            ] {
                let clean = strip_credentials(&text);
                assert!(!clean.contains(canary), "{text:?} -> {clean:?}");
                assert_eq!(strip_credentials(&clean), clean, "{text:?}");
            }
        }
        for text in [
            format!("Bearer: {canary}"),
            format!("Bearer={canary}"),
            format!("token {canary} and more"),
            format!("session {canary}"),
            format!("token%3D{canary}"),
            format!("token%253D{canary}"),
            format!("token%3A{canary}"),
            format!("access_token%3d{canary}"),
            format!("config set oauth_token {canary}"),
            format!("--jq token={canary}"),
            format!("a[token]={canary} rest"),
            format!("a[passwords][]={canary}"),
            format!("passwords={canary}"),
            format!("Authentication: {canary}"),
            format!("<token>{canary}</token> rest"),
            format!("tokens={canary}"),
        ] {
            let clean = strip_credentials(&text);
            assert!(!clean.contains(canary), "{text:?} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{text:?}");
        }
        // Ordinary words keep their sentences, and escapes with no
        // credential behind them keep their spelling.
        for text in [
            "the stored token has a shape no token has",
            "tokenizer=x secretary=y author=z key=cache-1",
            "auth status --active and secret set NAME",
            "bearer token, basic auth, and basic checks still run",
            "repos/o/r/branches/feat%2Fx a%3Db",
            "a `gh api` Authorization header would win",
            "session expired and the cookie jar is empty",
        ] {
            assert_eq!(strip_credentials(text), text, "{text:?}");
        }
    }

    /// The same host isn't a pass: userinfo and credential parameters
    /// refuse wherever a target stands, while the plain safe user
    /// names keep running.
    #[test]
    fn a_target_carries_no_credential_of_its_own() {
        for value in [
            "https://other:PLANTED@github.com/o/r",
            "https://PLANTED@github.com/o/r",
            "https://x-access-token:PLANTED@github.com/o/r",
            "https://octocat:PLANTED@github.com/o/r",
            "https://other@github.com/o/r",
            "https://@github.com/o/r",
            "https://user:PLANTED@/o/r",
            "https:user:PLANTED@github.com/o/r",
            "//user:PLANTED@github.com/o/r",
            "custom://user:PLANTED@github.com/o/r",
            "ssh://other@github.com/o/r.git",
            "ssh://git:PLANTED@github.com/o/r.git",
            "git@github.com:o/r.git?token=PLANTED",
            "other@github.com:o/r.git",
            "user:PLANTED@github.com:o/r",
            "PLANTED@github.com/o/r",
            "user:PLANTED@intranet/o/r",
            "user?access_token=PLANTED",
            "repos/o/r?x=1&api_key=PLANTED",
            "repos/o/r#access_token=PLANTED",
            "repos/o/r;token=PLANTED",
            "user%3Faccess_token%3DPLANTED",
            "user%253Ftoken%253DPLANTED",
            "user?client_secret=PLANTED",
            "user?sessionId=PLANTED",
            "user?X-Amz-Signature=PLANTED",
            "user?jwt=PLANTED",
            "https://github.com/o/r?oauth=PLANTED",
        ] {
            assert!(target_credential(value, "octocat").is_some(), "{value:?}");
        }
        for value in [
            "o/r",
            "github.com/o/r",
            "https://github.com/o/r",
            "https://octocat@github.com/o/r",
            "https://Octocat@github.com/o/r",
            "https://x-access-token@github.com/o/r",
            "ssh://git@github.com/o/r.git",
            "git@github.com:o/r.git",
            "git@tenant.ghe.com:o/r.git",
            "repos/o/r/actions/caches?key=build-1",
            "repos/o/r?per_page=100&page=2",
            "search/issues?q=repo:o/r+is:open",
            "repos/o/r/branches/feat@x",
            "foo@bar",
            "release-1.2/fix",
            "o/r/.github/workflows/x.yml@main",
            "user?access_token=",
            "",
        ] {
            assert_eq!(target_credential(value, "octocat"), None, "{value:?}");
        }
        // A bare token-only target bears a URL wherever a clone flag
        // carries one, while a branch and a filter don't.
        for value in [
            "SYNTHSECRET@evil.example/o/r",
            "SYNTHSECRET@intranet/o/r",
            "git@github.com:o/r.git",
            "https://evil.example/o/r",
        ] {
            assert!(url_bearing(value), "{value:?}");
        }
        for value in [
            "foo@bar/baz",
            "blob:none",
            "release-1.2/fix",
            "main",
            "2026-01-01",
        ] {
            assert!(!url_bearing(value), "{value:?}");
        }
        // A credential request beside another credential refuses too.
        assert!(
            credential_host(b"url=https://octocat:PLANTED@github.com/o/r\n\n", "octocat").is_err()
        );
        assert!(credential_host(b"url=https://octocat@github.com/o/r\n\n", "octocat").is_ok());
    }

    #[test]
    fn normalization_never_empties_or_rescues_a_host() {
        for host in [
            ".",
            ":",
            ".:",
            ":443",
            ".:443",
            "github.com..",
            "github.com:443.",
            "github.com..:443",
            "github.com:443:443",
            "tenant:443.",
            "..",
            "github.com",
            "GitHub.COM.",
            "github.com:443",
            "github.com:0443",
            "github.com.:443",
            "tenant.ghe.com:8443",
            "github.com:",
            "intranet",
            "a..b",
            "-x",
            "x-",
        ] {
            let once = normalize_hostname(host);
            assert_eq!(normalize_hostname(&once), once, "{host:?} -> {once:?}");
            assert!(!once.is_empty(), "{host:?} normalized to nothing");
        }
        for host in [
            ".",
            ":",
            ":443",
            "github.com..",
            "github.com:443.",
            "github.com:443:443",
        ] {
            assert!(!valid_hostname(host), "{host:?}");
            assert!(!valid_hostname(&normalize_hostname(host)), "{host:?}");
            assert!(!same_hostname(host, "github.com"), "{host:?}");
        }
        assert!(same_hostname("github.com.", "github.com"));
        assert!(same_hostname("github.com:443", "github.com"));
        assert!(same_hostname("github.com.:0443", "github.com"));
    }

    #[test]
    fn a_per_call_variable_cant_choose_a_ca_or_a_program() {
        for name in [
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "OPENSSL_CONF",
            "OPENSSL_MODULES",
            "SSLKEYLOGFILE",
            "SSL_KEYLOG_FILE",
            "CURL_CA_BUNDLE",
            "CURL_HOME",
            "GNUTLS_PIN",
            "X509_CERT_FILE",
            "GODEBUG",
            "REQUESTS_CA_BUNDLE",
            "NODE_EXTRA_CA_CERTS",
            "AWS_CA_BUNDLE",
            "PIP_CERT",
            "CARGO_HTTP_CAINFO",
            "MY_CA_BUNDLE",
            "GIT_SSL_CAINFO",
            "GH_DEBUG",
            "GH_BROWSER",
            "BROWSER",
            "GH_PAGER",
            "PAGER",
            "LESSOPEN",
            "LESSCLOSE",
            "SSH_ASKPASS",
            "GIT_DIR",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        // Standing configuration, the SSH agent, the proxies (a named
        // limit), the guarded editor and ordinary environment stay.
        for name in [
            "GH_CONFIG_DIR",
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "SSH_AUTH_SOCK",
            "HTTPS_PROXY",
            "NO_PROXY",
            "EDITOR",
            "VISUAL",
            "GH_EDITOR",
            "LESS",
            "PATH",
            "GH_PACED_ACCOUNT",
            "GH_HOST",
            "GIT_INDEX_FILE",
            "TERM",
        ] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }

    #[test]
    fn a_url_shaped_word_names_its_host_and_a_name_doesnt() {
        for (value, host) in [
            (
                "https://tenant.ghe.com/o/r/actions/runs/1",
                "tenant.ghe.com",
            ),
            ("tenant.ghe.com/o/r/releases/tag/v1", "tenant.ghe.com"),
            ("intranet/o/r/releases/tag/v1", "intranet"),
            ("tenant.ghe.com/o/r", "tenant.ghe.com"),
            ("tenant.ghe.com/orgs/o/projects/1", "tenant.ghe.com"),
            ("//tenant.ghe.com/codespaces/x", "tenant.ghe.com"),
            ("git@tenant.ghe.com:o/r.git", "tenant.ghe.com"),
            ("intranet:8443/o/r/x", "intranet:8443"),
        ] {
            assert_eq!(
                url_shaped_host(value).map(|(_, h)| h).as_deref(),
                Some(host),
                "{value:?}"
            );
        }
        for value in [
            "v1.2.3",
            "12345",
            "release-1.2/fix",
            "ci.yml",
            "priority:high",
            "o/r",
            "a/b/c",
            "feature/login",
            "./a/b/c",
            "codespace-name",
            "docs/readme.md",
            "",
        ] {
            assert_eq!(url_shaped_host(value), None, "{value:?}");
        }
    }
    /// One synthetic credential, percent-encoded `rounds` times over.
    fn nested(text: &str, rounds: usize) -> String {
        let mut out = text.to_string();
        for _ in 0..rounds {
            out = out
                .bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => {
                        (b as char).to_string()
                    }
                    _ => format!("%{b:02X}"),
                })
                .collect();
        }
        out
    }

    #[test]
    fn a_credential_key_answers_by_meaning_not_spelling() {
        for key in [
            "privatekey",
            "accesskey",
            "signingkey",
            "encryption_key",
            "passphrase",
            "passcode",
            "pass",
            "cred",
            "creds",
            "pat",
            "cookie2",
            "tokenstring",
            "passwordhash",
            "passworddigest",
            "refreshcredential",
            "clientsecretstring",
            "authcookie",
            "bearercredential",
            "x-session-credential",
            "oauth_refresh_token",
            "access+token",
            "token[]",
            "a[access_token]",
            "config[secret]",
            "GITHUB_PAT",
            "X-Api-Key",
            "X-GitHub-Token",
            // Variants nobody enumerated in the reader.
            "masterkeymaterial",
            "sessioncredentialbytes",
            "myprivatekey",
            "jwtvalue",
            // Plurals and the ordinary concepts a cold review walked
            // past the predicate with, beside neighbours it didn't
            // name.
            "passwords",
            "secrets",
            "cookies",
            "tokens",
            "authentication",
            "authorisation",
            "ssh_key",
            "deploy_key",
            "code_verifier",
            "client_assertion",
            "sessions",
            "signatures",
            "passphrases",
            "secretvalues",
            "gpg_key",
            "host_key",
            "storage_key",
            "key_material",
            "keyfile",
            "connection_string",
            "connectionstring",
            "recovery_code",
            "device_code",
            "otp",
            "csrf",
            "pin",
            "hmac",
            "Authentication",
            "a[token]",
            "a[passwords][]",
            "mysshkey",
            "assertionvalue",
            "passwords2",
            "creds2",
            "authentications",
        ] {
            assert!(credential_key(key), "{key}");
        }
        for key in [
            "author",
            "monkey",
            "keyboard",
            "sort_key",
            "public_key",
            "key",
            "key_id",
            "keypath",
            "keynote",
            "tokenizer",
            "secretary",
            "authenticated",
            "pinned",
            "private",
            "client_id",
            "passenger",
            "tokentype",
            "X-GitHub-Api-Version",
            "User-Agent",
            "Accept",
        ] {
            assert!(!credential_key(key), "{key}");
        }
        // Separators answer as a class, nested and encoded spellings
        // included, and decoding past the bound fails closed instead
        // of stopping half-read.
        let secret = "SYNTHSECRET";
        for value in [
            format!("user?x=1,access_token={secret}"),
            format!("user?x=1;access_token={secret}"),
            format!("user?x=1|access_token={secret}"),
            format!("user/access_token={secret}"),
            format!("user?q=access_token={secret}"),
            format!("user?x=1,token:{secret}"),
            format!("user?token[]={secret}"),
            format!("user?access+token={secret}"),
            format!("user?pat={secret}"),
            nested(&format!("user?access_token={secret}"), 10),
            nested(&format!("user?access_token={secret}"), 40),
            nested("user?ordinary=1", 40),
        ] {
            assert!(target_credential(&value, "octocat").is_some(), "{value}");
        }
        for value in [
            "search/issues?q=repo:o/r+is:open+author:octocat",
            "repos/o/r/actions/caches?key=build-1",
            "user?tokenizer=abc&sort_key=name",
            "user?token=&x=1",
            "repos/o/r/issues?since=2021-01-01T00:00:00Z",
        ] {
            assert_eq!(target_credential(value, "octocat"), None, "{value}");
        }
    }

    #[test]
    fn fields_bodies_and_headers_carry_no_second_credential() {
        for (pair, typed) in [
            ("access_token=SYNTHSECRET", false),
            ("access_token=SYNTHSECRET", true),
            ("a[access_token]=SYNTHSECRET", false),
            ("config[secret]=SYNTHSECRET", false),
            ("%74oken=SYNTHSECRET", false),
            ("token=@/tmp/x", true),
            ("token=@-", true),
            ("x=https://u:SYNTHSECRET@evil.example/o", false),
            ("x=https://u%3ASYNTHSECRET%40evil.example/o", false),
            ("x=https://evil.example/o?y=1,token=SYNTHSECRET", false),
            ("x=token=SYNTHSECRET", false),
            (r#"x={"a":{"token":"SYNTHSECRET"}}"#, false),
            (r#"x=[{"password":"SYNTHSECRET"}]"#, false),
        ] {
            assert!(api_field_credential(pair, typed).is_some(), "{pair}");
        }
        for (pair, typed) in [
            ("body=see https://u:SYNTHSECRET@evil.example/ for it", false),
            ("body=a token=example in prose", false),
            ("title=tokenizer work", false),
            ("key=build-1", false),
            ("author=octocat", false),
            ("token=", false),
            ("query=query { viewer { login } }", false),
            ("--repo=tenant.ghe.com/o/r", false),
            ("x=@body.txt", true),
            (r#"x={"body":"a token=example in prose"}"#, false),
        ] {
            assert_eq!(api_field_credential(pair, typed), None, "{pair}");
        }
        assert!(api_input_credential(br#"{"access_token":"SYNTHSECRET"}"#).is_some());
        assert!(api_input_credential(br#"{"a":[{"secret":"x"}]}"#).is_some());
        assert!(api_input_credential(b"access_token=SYNTHSECRET&x=1").is_some());
        assert_eq!(
            api_input_credential(br#"{"body":"a token=example in prose","key":"build-1"}"#),
            None
        );
        assert_eq!(api_input_credential(b"ordinary request text"), None);
        // Duplicate keys keep every occurrence, since gh sends the
        // original bytes whichever copy a front end keeps. Material
        // is the question, so an empty or boolean token carries
        // nothing while a numeric one can be a PIN.
        for body in [
            br#"{"token":"SYNTHSECRET","token":""}"#.as_slice(),
            br#"{"token":"","token":"SYNTHSECRET"}"#,
            br#"{"a":{"secret":"x","secret":null}}"#,
            br#"{"tok\u0065n":"SYNTHSECRET","body":"ok"}"#,
            br#"{"token":123456}"#,
            br#"{"token":[null,"SYNTHSECRET"]}"#,
            br#"{"_method":"DELETE"}"#,
            b"_method=DELETE&x=1",
            b"callback=https://u:SYNTHSECRET@evil.example/x",
            b"callback=https://SYNTHSECRET@evil.example/x",
            b"<token>SYNTHSECRET</token>",
            b"<x><ns:password> SYNTHSECRET </ns:password></x>",
            b"<token><![CDATA[SYNTHSECRET]]></token>",
            b"passwords=SYNTHSECRET",
            b"a[token]=SYNTHSECRET",
        ] {
            assert!(api_input_credential(body).is_some(), "{body:?}");
        }
        for body in [
            br#"{"token":false}"#.as_slice(),
            br#"{"token":[]}"#,
            br#"{"token":null,"secret":{},"password":""}"#,
            br#"{"body":"a token=example in prose"}"#,
            b"<token></token>",
            b"<token/>",
            b"callback=https://evil.example/x",
            b"callback=https://git@evil.example/x",
        ] {
            assert_eq!(api_input_credential(body), None, "{body:?}");
        }
        // Raw request text stays stricter than a JSON string: the
        // file is the request itself, not a place for prose.
        assert!(api_input_credential(b"a token=example in prose").is_some());
        // A field file is one value, so Markdown prose and a GraphQL
        // document run while the shaped spellings refuse exactly as
        // they do inline.
        for body in [
            br#"{"token":"SYNTHSECRET","token":""}"#.as_slice(),
            b"token=SYNTHSECRET\n",
            b"access_token=SYNTHSECRET\nx=1\n",
            b"<token>SYNTHSECRET</token>",
            b"https://u:SYNTHSECRET@evil.example/x",
            b"_method=DELETE",
        ] {
            assert!(api_field_file_credential(body).is_some(), "{body:?}");
        }
        for body in [
            b"# Notes\n\nA token=example in prose, and a token has a shape.\n".as_slice(),
            b"query { viewer { login } }\n",
            b"query { repository(owner:\"o\", name:\"r\") { id } }",
            br#"{"body":"a token=example in prose"}"#,
        ] {
            assert_eq!(api_field_file_credential(body), None, "{body:?}");
        }
        for header in [
            "X-Api-Key: SYNTHSECRET",
            "X-GitHub-Token: SYNTHSECRET",
            "X-Auth: SYNTHSECRET",
            "ApiKey: SYNTHSECRET",
            "Cookie2: SYNTHSECRET",
            "Set-Cookie: a=SYNTHSECRET",
            "Proxy-Authorization: Basic SYNTHSECRET",
            "X-Session-Id: SYNTHSECRET",
            "X-Signature: SYNTHSECRET",
            "Authorization = Bearer SYNTHSECRET",
            "Accept: Bearer SYNTHSECRET",
            "X-Custom: token=SYNTHSECRET",
            "X-Custom: https://u:SYNTHSECRET@evil.example/",
            "Authentication: SYNTHSECRET",
            "Authorisation: SYNTHSECRET",
            "X-Cookies: SYNTHSECRET",
        ] {
            assert!(credential_header(header).is_some(), "{header}");
        }
        for header in [
            "Accept: application/vnd.github+json",
            "Content-Type: text/plain; charset=utf-8",
            "User-Agent: test/1",
            "X-GitHub-Api-Version: 2022-11-28",
            "If-None-Match: \"abc\"",
            "X-Author: octocat",
        ] {
            assert_eq!(credential_header(header), None, "{header}");
        }
    }

    #[test]
    fn the_scrubber_takes_encoded_delimiters_with_it() {
        let secret = "SYNTHSECRET";
        for value in [
            format!("https://user:{secret}%40github.com/o/r"),
            format!("https://user%3A{secret}%40github.com/o/r"),
            format!("user:{secret}%40github.com/o"),
            format!("user:{secret}%2540github.com/o"),
            format!("https://user:{secret}%40evil%2Fo%2Cr"),
            format!("https://tenant/o%3F{secret}"),
            format!("https://a@b:{secret}@tenant/o/r"),
            format!("https://user:{secret};x@tenant/o/r"),
            format!("https://user:{secret},x@tenant/o/r"),
            nested(&format!("https://user:{secret}@tenant/o/r"), 40),
        ] {
            let clean = strip_credentials(&value);
            assert!(!clean.contains(secret), "{value} -> {clean}");
            assert_eq!(strip_credentials(&clean), clean, "{value}");
        }
        // An escape that hides nothing keeps its spelling.
        for value in ["o/%40user", "branch-%2F-name", "a%3Fb"] {
            assert_eq!(strip_credentials(value), value, "{value}");
        }
        // A password standing alone counts wherever it stands, and a
        // name with an `@` in it doesn't.
        for value in [
            "user:SYNTHSECRET@github.com/o",
            "user:SYNTHSECRET%40github.com/o",
            "a:b@c",
            "123?token=SYNTHSECRET",
            "123,token=SYNTHSECRET",
        ] {
            assert!(password_or_parameter_credential(value).is_some(), "{value}");
        }
        for value in [
            "user@example.com",
            "foo@bar",
            "git@github.com",
            "priority:high",
            "12:30",
            "o/r@v1",
            "release-1.2/fix",
        ] {
            assert_eq!(password_or_parameter_credential(value), None, "{value}");
        }
        for value in [
            "custom:tenant.ghe.com/repos/o/r/hooks",
            "custom:/repos/o/r",
            "custom:tenant",
            "custom%3Atenant/repos",
        ] {
            assert!(unknown_scheme_endpoint(value).is_some(), "{value}");
        }
        for value in [
            "repos/o/r",
            "search/code?q=user:octocat",
            "https://api.github.com/repos/o/r",
            "{owner}/{repo}",
        ] {
            assert_eq!(unknown_scheme_endpoint(value), None, "{value}");
        }
    }

    #[test]
    fn the_whole_credential_request_is_read() {
        let base = "protocol=https\nhost=github.com\n";
        let mut refused: Vec<Vec<u8>> = [
            "protocol=https\nhost=github.com\npassword=SYNTHSECRET\n\n",
            "protocol=https\nhost=github.com\nauthtype=Bearer\ncredential=SYNTHSECRET\n\n",
            "protocol=https\nhost=github.com\nwwwauth[]=Bearer SYNTHSECRET\n\n",
            "protocol=https\nhost=github.com\nstate[]=SYNTHSECRET\n\n",
            "protocol=https\nhost=github.com\nephemeral=true\n\n",
            "protocol=https\nhost=github.com\noauth_refresh_token=x\n\n",
            "protocol=https\nhost=github.com\npath=o/r?access_token=SYNTHSECRET\n\n",
            "protocol=https\nhost=github.com\npath=o/r?x=1,token=SYNTHSECRET\n\n",
            "protocol=https\nhost=github.com\nHost=tenant.ghe.com\n\n",
            "protocol=https\nhost=github.com\nURL=https://tenant.ghe.com/o/r\n\n",
            "protocol=https\nhost=github.com\nUsername=other\n\n",
            "protocol=https\nhost=github.com\nhost=github.com\n\n",
            "protocol=https\nhost=github.com\nusername=octocat\nusername=x-access-token\n\n",
            "protocol=https\nhost=github.com\n\npassword=SYNTHSECRET\n",
            "protocol=https\nhost=github.com\n\n\n",
            "protocol=https\nhost=github.com\nunknown=1\n\n",
            "protocol=https\nhost=github.com\ntoken=SYNTHSECRET\n\n",
            "protocol=https\nhost=github.com\nmalformed\n\n",
            "protocol=https\nhost =github.com\n\n",
            "protocol=https\nhost=github.com \n\n",
            "protocol=\u{a0}https\nhost=github.com\n\n",
            "protocol=https\nhost=github.com\rpath=o/r\n\n",
            "protocol=https\nhost=github.com\ncapability[]=future\n\n",
            "protocol=https\nhost=github.com\npath=o/other\nurl=https://github.com/o/r\n\n",
            "protocol=https\nhost=github.com\nusername=octocat\nurl=https://x-access-token@github.com/o/r\n\n",
            "protocol=https\nhost=user:SYNTHSECRET@github.com\n\n",
            "protocol=ssh\nhost=github.com\n\n",
        ]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
        refused.push(b"protocol=https\nhost=github.com\npath=o/\xff\n\n".to_vec());
        refused.push(b"protocol=https\nhost=github.com\0\n\n".to_vec());
        let _ = base;
        for request in &refused {
            let why = credential_host(request, "octocat").unwrap_err();
            assert!(!why.contains("SYNTHSECRET"), "{why}");
        }
        for request in [
            &b"protocol=https\nhost=github.com\n\n"[..],
            b"protocol=https\nhost=github.com",
            b"protocol=https\r\nhost=github.com\r\n\r\n",
            b"protocol=https\nhost=github.com\npath=o/r.git\nusername=octocat\ncapability[]=authtype\ncapability[]=state\n\n",
            b"url=https://github.com/o/r.git\npath=/o/r.git\n\n",
            b"password=\nhost=github.com\n\n",
            b"",
            b"\n",
            b"protocol=https\n\n",
        ] {
            assert!(credential_host(request, "octocat").is_ok(), "{request:?}");
        }
    }

    #[test]
    fn token_aliases_and_tls_switches_go_with_every_spawn() {
        for name in [
            "NODE_TLS_REJECT_UNAUTHORIZED",
            "PYTHONHTTPSVERIFY",
            "NETRC",
            "JAVA_TOOL_OPTIONS",
            "JDK_JAVA_OPTIONS",
            "_JAVA_OPTIONS",
            "NODE_OPTIONS",
            "GITHUB_PAT",
            "GH_PAT",
            "GITHUB_API_TOKEN",
            "GITHUB_ACCESS_TOKEN",
            "HOMEBREW_GITHUB_API_TOKEN",
            "GH_FUTURE_CREDENTIAL",
            "GITHUB_CLIENT_SECRET",
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "CURL_HOME",
            "GIT_SSL_NO_VERIFY",
            "DENO_CERT",
            "DENO_TLS_CA_STORE",
            "CARGO_HTTP_CHECK_REVOKE",
            "PIP_TRUSTED_HOST",
            "PERL_LWP_SSL_VERIFY_HOSTNAME",
            "GH_DEBUG_API",
            "WGETRC",
            "KEYLOGFILE",
            "GHCR_TOKEN",
            "GHE_TOKEN",
            "GITHUBTOKEN",
            "GHTOKEN",
            "ACTIONS_RUNTIME_TOKEN",
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
            "GH_AUTHENTICATION",
            "MY_GITHUB_PAT",
            "TEAM_GH_SECRET",
            "NPM_CONFIG_STRICT_SSL",
            "NPM_CONFIG_CAFILE",
            "PGSSLMODE",
            "MY_TLS_VERIFY",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "LD_AUDIT",
            "DYLD_INSERT_LIBRARIES",
            "BASH_ENV",
            "PYTHONSTARTUP",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "SSH_AUTH_SOCK",
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_SESSION_TYPE",
            "NPM_TOKEN",
            "GH_CONFIG_DIR",
            "GH_PACED_ACCOUNT",
            "GITHUB_ACTIONS",
            "ACTIONS_CACHE_URL",
            "GHOST",
            "HOME",
            "PATH",
        ] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }
}
