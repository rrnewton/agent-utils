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
/// trailing dot. A port other than https's own stays, because another port
/// is another target, while `:443` and `:0443` are the bare host spelled
/// out: keeping them refused `--repo github.com:443/o/r` and
/// `api --hostname github.com:443`, lines gh runs on github.com.
pub fn normalize_hostname(host: &str) -> String {
    let host = host.trim().to_ascii_lowercase();
    // An empty port is no port: `https://github.com:/o/r` named another
    // host while the colon stayed attached.
    let host = host.strip_suffix(':').map_or(host.clone(), str::to_string);
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            match port.parse::<u32>() {
                Ok(443) => name.to_string(),
                Ok(n) => format!("{name}:{n}"),
                Err(_) => format!("{name}:{port}"),
            }
        }
        _ => host.strip_suffix('.').unwrap_or(&host).to_string(),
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
    if host.is_empty() {
        return None;
    }
    Some((Authority { scheme, host, path }, userinfo))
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
/// Three passes do the work, in this order, and applying the whole
/// function to its own output changes nothing:
///
/// 1. The text splits on whitespace, commas, semicolons, quotes and
///    brackets, delimiters kept, so a comma-separated list is scrubbed
///    field by field instead of only up to its first URL. In each
///    segment a plausible `--name=` or a single shorthand letter and a
///    known scheme stay as a prefix, a query or fragment goes when the
///    rest looks like a target, and every `@` then deletes from just
///    after the last slash or backslash before it, or from the start of
///    the value, through the `@` itself. That one rule covers
///    `scheme:user:pass@`, `scheme:///user:pass@`, `//user:pass@`,
///    scheme-less userinfo, the scp-like form, a token standing where
///    the user name belongs and a second authority hiding in a path,
///    while an `@` with nothing before it stays, which keeps `@mention`
///    and `o/@user` readable. Email addresses lose their local part,
///    and a `body=@file` field loses its key, because neither can be
///    told from userinfo without knowing the position.
/// 2. A `Bearer` or `Basic` scheme loses the value after it, since a
///    header value can stand in free text with no header name beside
///    it. Ordinary prose survives: "bearer token" and "basic auth" keep
///    their nouns, and `Basic` needs a credential-shaped value, so
///    "basic checks" isn't a credential.
/// 3. A named credential loses everything from its value to the end of
///    the text. The name has to be followed by `:` or `=` — spaces and
///    a closing quote allowed between, so JSON counts — which is why
///    the word "token" and a refusal that mentions an Authorization
///    header read exactly as they did, while `Authorization: Bearer …`,
///    `http.extraheader=…`, `credential.helper=…`, `GH_TOKEN=…` and
///    `"access_token": "…"` don't. Nothing after a named credential is
///    shown at all, because its value may hold spaces; in a sentence
///    or a joined argument summary that can cost the words after it,
///    and not recording the value is worth more.
///
/// Free text stays free text beyond that. A bare token standing where a
/// search query, a label, a branch or a file path belongs looks exactly
/// like a query, so no scrubber can take it out without taking the
/// query with it; the records' claim says so rather than promising
/// this function can't be fooled.
pub fn strip_credentials(text: &str) -> String {
    scrub_named_credential(&scrub_bearer_values(&scrub_segments(text)))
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

/// Names that introduce a credential when a `:` or an `=` follows them.
/// No left boundary is wanted: `GH_TOKEN=`, `oauth_token=`,
/// `http.extraheader=` and `Set-Cookie:` all end in one of these, while
/// `tokenizer=` and `secretary=` don't put a separator after the name.
const CREDENTIAL_KEYS: &[&str] = &[
    "proxy-authorization",
    "authorization",
    "x-api-key",
    "api-key",
    "api_key",
    "extraheader",
    "credential.helper",
    "access-token",
    "access_token",
    "private-key",
    "private_key",
    "cookie",
    "password",
    "passwd",
    "secret",
    "token",
];

fn scrub_named_credential(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    // The earliest name wins, so `http.extraheader=Authorization: …`
    // stops at the git key rather than inside its value.
    let mut best: Option<(usize, usize, u8)> = None;
    for key in CREDENTIAL_KEYS {
        let mut search = 0;
        while let Some(rel) = lower[search..].find(key) {
            let at = search + rel;
            let mut i = at + key.len();
            while i < text.len() && matches!(text.as_bytes()[i], b' ' | b'\t' | b'"' | b'\'') {
                i += 1;
            }
            if i < text.len()
                && matches!(text.as_bytes()[i], b':' | b'=')
                && !text[i + 1..].trim().is_empty()
                && best.is_none_or(|(best_at, _, _)| at < best_at)
            {
                best = Some((at, i, text.as_bytes()[i]));
            }
            search = at + key.len();
        }
    }
    let Some((_, separator, kind)) = best else {
        return text.to_string();
    };
    let mut out = text[..=separator].to_string();
    if kind == b':' {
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
                "pull" | "issues" | "discussions" | "projects" | "artifacts"
            )
    ) || matches!(
        parts.as_slice(),
        [_, _, _, ..] if host.to_ascii_lowercase().starts_with("gist.")
    );
    let host = normalize_hostname(host);
    (target_path && !host.is_empty()).then_some(("https".to_string(), host))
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
/// Git sends `protocol=`, `host=` and sometimes `path=` and `username=`,
/// one per line, and it can also send the whole thing as `url=`. That
/// last form wasn't read at all, so a request naming another host only
/// in its URL reached gh, and a `username=` naming somebody else did
/// too: the environment holds the configured token either way, but a
/// helper asked for another login shouldn't be the one deciding what
/// that means. A request with no host line is gh's to reject — it
/// exits without a credential — so absence isn't a refusal here.
/// Contradictory lines are, because git sends one of each and the
/// wrapper shouldn't have to decide which one gh would honour. A
/// plain-http request refuses here rather than leaning on gh's helper
/// refusing it: the wrapper is the one promising the token never rides
/// unencrypted, and that promise shouldn't rest on another program
/// keeping its habit.
pub fn credential_host(request: &[u8], account: &str) -> Result<Option<String>, String> {
    let text = String::from_utf8_lossy(request);
    let mut host: Option<String> = None;
    let mut protocol: Option<String> = None;
    let note = |slot: &mut Option<String>, value: String, what: &str| match slot {
        Some(seen) if *seen != value => Err(format!("the git credential request names two {what}")),
        _ => {
            *slot = Some(value);
            Ok(())
        }
    };
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("protocol=") {
            // An empty field is absent, for every field alike.
            if !value.trim().is_empty() {
                note(
                    &mut protocol,
                    value.trim().to_ascii_lowercase(),
                    "protocols",
                )?;
            }
        } else if let Some(value) = line.strip_prefix("host=") {
            if !value.trim().is_empty() {
                note(&mut host, normalize_hostname(value), "hosts")?;
            }
        } else if let Some(value) = line.strip_prefix("url=") {
            if value.trim().is_empty() {
                continue;
            }
            // Git writes this line canonically, but the shared parser
            // reads a half-spelled one too, and judging its host is the
            // safer direction. A protocol-relative value still names no
            // protocol git could be asking over, so it refuses here.
            let unreadable = || {
                "the git credential request names a URL gh-paced can't read a host from".to_string()
            };
            let Some((authority, userinfo)) = parse_authority(value.trim()) else {
                return Err(unreadable());
            };
            let Some(scheme) = authority.scheme else {
                return Err(unreadable());
            };
            note(&mut protocol, scheme, "protocols")?;
            note(&mut host, authority.host, "hosts")?;
            // Userinfo in the URL is a username, and a password there is
            // a credential the caller already has; neither is echoed.
            if let Some(userinfo) = userinfo {
                let user = userinfo.split(':').next().unwrap_or("");
                if !user.is_empty() && user != account && user != "x-access-token" {
                    return Err(format!(
                        "the git credential request asks for a login that isn't {account}, \
                         and gh-paced only answers for the configured one"
                    ));
                }
            }
        } else if let Some(value) = line.strip_prefix("username=") {
            let user = value.trim();
            if !user.is_empty() && user != account && user != "x-access-token" {
                return Err(format!(
                    "the git credential request asks for a login that isn't {account}, and \
                     gh-paced only answers for the configured one"
                ));
            }
        }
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
/// hope nobody spells it. `Cookie` and `Proxy-Authorization` carry
/// credentials the same way, and `Host` retargets a request whose URL read
/// as the configured host. The value never appears in the answer.
pub fn credential_header(header: &str) -> Option<&'static str> {
    let name = header.split(':').next().unwrap_or("").trim();
    ["Authorization", "Proxy-Authorization", "Cookie", "Host"]
        .into_iter()
        .find(|blocked| name.eq_ignore_ascii_case(blocked))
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
        assert_eq!(credential_header("X-Authorization: x"), None);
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
        assert_eq!(
            credential_host(
                b"protocol=https\nhost=github.com\n\nhost=tenant.ghe.com\nprotocol=http\n",
                "octocat"
            )
            .unwrap()
            .as_deref(),
            Some("github.com"),
            "nothing past git's blank line is read"
        );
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
            "the stored token has a shape no token has, and tokens=1 tokenizer=x \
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
}
