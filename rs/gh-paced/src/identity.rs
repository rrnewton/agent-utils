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
/// Code loading answers by family for the same reason. Naming the
/// startup switches one at a time dropped `PYTHONSTARTUP` while
/// `PYTHONPATH` — which preloads code into non-interactive Python
/// more reliably — rode through, so the whole family of every common
/// interpreter and build tool goes (`PYTHON`, `PERL`, `RUBY`,
/// `NODE_`, `LUA_`, `PHP`, `DOTNET_`, `JAVA` and `JDK`, `CARGO_`,
/// `RUSTC`, `GEM_`, `BUNDLE_`, `JULIA_`, `GOFLAGS` and its kin among
/// them), with `CLASSPATH`, the shell startup files (`BASH_ENV`,
/// `ENV`, `ZDOTDIR`) and any name shaped like a code path, a startup
/// hook or a preload beside them, whoever's stack it belongs to.
/// `PATH` itself stays, and so do `MANPATH`, `INFOPATH` and a plain
/// `DATA_PATH`, because gh finds its programs through the first and
/// the others don't load anything. A prefix list wasn't the whole TLS
/// class either: `NPM_CONFIG_STRICT_SSL` turns verification off for
/// npm without standing under any prefix above, so `SSL` or `TLS` as a
/// component, at either end of a run, or glued to the word it governs
/// (`PGSSLMODE`, `SSLKEYLOGFILE`) goes wherever it stands, while
/// `CROSSLINE_DIR` only crosses the letters and stays. The whole
/// dynamic-loader family goes with them (`LD_`, `DYLD_`), since
/// `LD_PRELOAD` preloads code into gh itself rather than into some
/// stack beside it. That's a real cost worth naming: a caller who
/// exports `LD_LIBRARY_PATH` or `PYTHONPATH` so an extension finds
/// its code, or names a TLS version their stack should use, doesn't
/// get any of it through the pacer, and an interpreter variable that
/// chooses nothing dangerous, such as `PYTHONIOENCODING`, goes with
/// its family. A standing configuration can still name an authority,
/// the system store included; what can't is one call. The proxies
/// themselves stay, and they're a named limit rather than part of
/// this class.
///
/// GitHub token aliases answer by meaning rather than by position. A
/// name carrying a GitHub word anywhere in any run, in any case —
/// `GH`, `GITHUB`, `GHE`, `GHCR` or `ACTIONS` — and also naming a
/// credential under [`credential_key`] goes, so `ACTIONSTOKEN`,
/// `MY_GHTOKEN`, `XGITHUB_TOKEN`, `githubtoken`, `GH_KEY` and
/// `GITHUB_RSA_KEY` need no spellings of their own. The prefix reading
/// this replaces kept every one of those while dropping
/// `GITHUBTOKEN` beside them, which is the next alias somebody
/// invents arriving early. Carrying the letters is enough on the
/// GitHub side, so `RIGHT_TOKEN` and `GHOST_TOKEN` go too; a child
/// losing a variable gh never reads costs less than a glued alias
/// arriving. The rule still stops at GitHub on purpose. A generic
/// `*_TOKEN` or credential-shaped sweep would take `SSH_AUTH_SOCK` and
/// `DBUS_SESSION_BUS_ADDRESS` with it — the keyring gh reads its
/// stored login from needs the second — and `NPM_TOKEN` is that
/// service's business, not a second GitHub login.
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
/// `GH_PATH` stays beside them, the code-path shape notwithstanding,
/// because it's how an extension calls back through the wrapper.
pub fn per_call_child_variable(name: &str) -> bool {
    // `GH_PATH` is how an extension calls back through the wrapper
    // gh-team pinned there, so the code-path shape below mustn't
    // take it: dropping it would send the callback to a bare gh.
    if name.eq_ignore_ascii_case("GH_PATH") {
        return false;
    }
    let runs: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|r| !r.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    // Every GitHub word wherever it stands, in any case; position is
    // what the old reading leaned on and what `MY_GHTOKEN` walked
    // past. `github` needs its own entry beside `gh`, since the name
    // doesn't contain the initialism's letters together.
    let github = runs.iter().any(|r| {
        ["github", "gh", "actions"]
            .iter()
            .any(|word| r.contains(word))
    });
    let upper = name.to_ascii_uppercase();
    // `SSL` or `TLS` governing something: a whole run, either end of
    // one, or glued to the word it governs. Letters merely crossed
    // by another word (`CROSSLINE`, `CLASSLOAD`) govern nothing.
    let tls = runs.iter().any(|run| {
        ["ssl", "tls"].iter().any(|word| {
            run.starts_with(word)
                || run.ends_with(word)
                || run.match_indices(word).any(|(at, _)| {
                    [
                        "mode", "cert", "verify", "key", "ca", "trust", "version", "protocol",
                        "cipher", "file", "dir", "path", "store", "keylog", "log", "options",
                        "config", "conf", "ctx", "context", "engine", "provider", "modules",
                        "root", "crl", "enabled", "disabled", "required", "prefer", "min", "max",
                    ]
                    .iter()
                    .any(|g| run[at + word.len()..].starts_with(g))
                })
        })
    });
    // A code path, judged by what stands before `PATH` and failing
    // closed when nobody can say. A listed-owner shape only ever
    // covered the stacks somebody remembered, so `AWKPATH`,
    // `GOPATH`, `NIX_PATH`, `CRYSTAL_PATH`, `GCONV_PATH` and
    // `GTK_PATH` stayed while `CLASSPATH` went. The paths that load
    // nothing are spelled out instead, and an unlisted `FOO_PATH`
    // goes with the rest, which is the stated price: a caller who
    // exports one for an extension doesn't get it through.
    // A component in either number, since the plural is the
    // canonical spelling as often as not: `PLUGINS_DIR` and
    // `CA_BUNDLES` reached the child while their singulars went,
    // because both checks listed only the singular owners.
    let singular = |part: &str| {
        let mut forms = vec![part.to_string()];
        if let Some(rest) = part.strip_suffix("IES") {
            forms.push(format!("{rest}Y"));
        }
        if let Some(rest) = part.strip_suffix("ES") {
            forms.push(rest.to_string());
        }
        if let Some(rest) = part.strip_suffix('S') {
            forms.push(rest.to_string());
        }
        forms
    };
    let parts: Vec<&str> = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    let code_owner = |part: &str| {
        // What a directory or home can hold that loads or runs,
        // with the trust anchors beside them. Nine words was
        // only ever the spellings somebody ran into, so
        // `SCRIPTS_DIR`, `BIN_DIR`, `RUNTIME_DIR`, `VENDOR_DIR`
        // and `ANCHOR_DIR` reached the child in either number
        // while every plural of the nine went — `SCRIPTS_DIR` is
        // at least as canonical as `HOOKS_DIR`. A project-layout
        // directory isn't here: source, build, target, data,
        // cache, config and docs stay, because choosing where a
        // checkout sits doesn't choose what code runs.
        const OWNERS: &[&str] = &[
            "PLUGIN",
            "MODULE",
            "HOOK",
            "LIB",
            "LIBRARY",
            "EXTENSION",
            "TOOLCHAIN",
            "SDK",
            "ADDON",
            "SCRIPT",
            "BIN",
            "BINARY",
            "CODE",
            "RUNTIME",
            "COMPILER",
            "PACKAGE",
            "VENDOR",
            "DEPENDENCY",
            "INTERPRETER",
            "EXECUTABLE",
            "EXEC",
            "COMMAND",
            "HANDLER",
            "LOADER",
            "GEM",
            "WHEEL",
            "DRIVER",
            "PROVIDER",
            "BACKEND",
            "ENGINE",
            "KERNEL",
            "NOTEBOOK",
            "TOOL",
            "TRANSPILER",
            "LINKER",
            "ASSEMBLER",
            "ANCHOR",
            "APP",
            "PROGRAM",
            "SOFTWARE",
            "SERVICE",
            "INSTALL",
            "VENV",
            "CLASS",
            "JAR",
            "FUNCTION",
            "MACRO",
            "KEY",
            "SECRET",
            "CREDENTIAL",
        ];
        // English words a short owner merely ends: a transcript
        // isn't a script, however it's joined.
        if singular(part)
            .iter()
            .any(|form| matches!(form.as_str(), "TRANSCRIPT" | "MANUSCRIPT" | "POSTSCRIPT"))
        {
            return false;
        }
        singular(part)
            .iter()
            .any(|form| OWNERS.contains(&form.as_str()))
            || OWNERS.iter().any(|owner| {
                // `CABIN_DIR`, `BARCODE_DIR` and `ZIPCODE_DIR`
                // only cross a short owner, so the new short
                // words answer whole or not at all; the longer
                // ones keep the company prefix a glued spelling
                // actually produces (`ACMESCRIPTS_DIR`).
                !matches!(*owner, "BIN" | "CODE" | "EXEC" | "GEM" | "TOOL")
                    && (part.ends_with(owner)
                        || part
                            .strip_suffix('S')
                            .is_some_and(|rest| rest.ends_with(owner))
                        || (*owner == "LIBRARY" && part.ends_with("LIBRARIES"))
                        || (*owner == "DEPENDENCY" && part.ends_with("DEPENDENCIES"))
                        || (*owner == "BINARY" && part.ends_with("BINARIES")))
            })
    };
    // A directory or home of code, in either number and however
    // it's joined: `PLUGINS_DIR`, `MY_MODULES_HOME`,
    // `PLUGIN_CACHE_DIR`, `acmeplugins_dir` and the glued
    // `PLUGINSDIR` alike, while `FOO_HOME`, `DATA_DIR` and
    // `CACHE_DIR` name no code and stay.
    let code_directory = parts.last().is_some_and(|last| {
        matches!(
            last.trim_end_matches(|c: char| c.is_ascii_digit()),
            "DIR" | "DIRS" | "HOME" | "HOMES"
        )
    }) && parts[..parts.len().saturating_sub(1)]
        .iter()
        .any(|part| code_owner(part))
        || ["DIRS", "DIR", "HOMES", "HOME"].iter().any(|suffix| {
            upper.strip_suffix(suffix).is_some_and(|owner| {
                let owner = owner.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
                !owner.is_empty()
                    && owner
                        .rsplit(|c: char| !c.is_ascii_alphanumeric())
                        .next()
                        .is_some_and(code_owner)
            })
        })
        || matches!(
            upper.as_str(),
            "PLUGINS"
                | "HOOKS"
                | "MODULES"
                | "EXTENSIONS"
                | "LIBS"
                | "ADDONS"
                | "SCRIPTS"
                | "BINARIES"
                | "EXECUTABLES"
                | "TOOLS"
                | "GEMS"
                | "CODE"
        )
        || ["_TOOLS", "_CODE", "_GEMS"]
            .iter()
            .any(|x| upper.ends_with(x));
    let code_path = upper.contains("PRELOAD")
        || upper.contains("STARTUP")
        // The shape in either number, since `FOO_HOOK` and
        // `FOO_LIB` load the same code their plurals do, and a
        // directory of plugins or modules is a code path with
        // another name.
        || [
            "_HOOK",
            "_HOOKS",
            "_LIB",
            "_LIBS",
            "_MODULE",
            "_MODULES",
            "_PLUGIN",
            "_PLUGINS",
            "_EXTENSION",
            "_EXTENSIONS",
            "_SCRIPT",
            "_SCRIPTS",
            "_BIN",
            "_BINS",
            "_BINARY",
            "_BINARIES",
            "_EXECUTABLE",
            "_EXECUTABLES",
        ]
        .iter()
        .any(|suffix| upper.ends_with(suffix))
        || code_directory
        || ["PATHS", "PATH"].iter().any(|suffix| {
            upper.strip_suffix(suffix).is_some_and(|owner| {
            let owner = owner.strip_suffix('_').unwrap_or(owner);
            // The last component says what the path holds, so
            // `MY_OUTPUT_PATH` and `TEST_DATA_PATH` answer like
            // `OUTPUT_PATH` rather than going for their prefix.
            let owner = owner.rsplit('_').next().unwrap_or(owner);
            !matches!(
                owner,
                "" | "MAN"
                    | "INFO"
                    | "DATA"
                    | "CONFIG"
                    | "OUTPUT"
                    | "INPUT"
                    | "FILE"
                    | "LOG"
                    | "TMP"
                    | "TEMP"
                    | "HOME"
                    | "WORK"
                    | "PROJECT"
                    | "REPO"
                    | "ROOT"
                    | "BASE"
                    | "TARGET"
                    | "DEST"
                    | "DESTINATION"
                    | "DOC"
                    | "DOCS"
                    | "REPORT"
                    | "IMAGE"
                    | "ARTIFACT"
                    | "CACHE"
                    | "STATE"
                    | "ASSET"
                    | "BACKUP"
                    | "ARCHIVE"
                    | "RESULT"
                    | "RESULTS"
                )
            })
        });
    // Go whole, the way the other families already answered. Two
    // letters can't be a bare prefix though, or `GOLD` and
    // `GORILLA` would go with `GOPROXY`, so the family is `GO_`, a
    // digit, `CGO`, or one of the words Go builds its variables
    // from, which is what makes a new `GOMOD…` or `GOTOOL…` need
    // no entry here. A Go variable built from a word below nobody
    // has used yet would still stay, and that's the honest limit
    // rather than a claim about every stack.
    let go_family = upper.starts_with("CGO")
        || upper.strip_prefix("GO").is_some_and(|rest| {
            rest.starts_with('_')
                || rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
                || [
                    "ARCH",
                    "ARM",
                    "BIN",
                    "CACHE",
                    "COVER",
                    "DEBUG",
                    "ENV",
                    "EXPERIMENT",
                    "FLAGS",
                    "FIPS",
                    "GC",
                    "GCC",
                    "GENERATE",
                    "HOST",
                    "IMPORT",
                    "INSECURE",
                    "INSTALL",
                    "MOD",
                    "NOSUM",
                    "OS",
                    "PATH",
                    "PRIVATE",
                    "PROXY",
                    "ROOT",
                    "SUM",
                    "TEST",
                    "TMP",
                    "TOOL",
                    "VCS",
                    "VERSION",
                    "WORK",
                    "BUILD",
                    "CONFIG",
                    "DATA",
                    "DIR",
                    "FILE",
                    "HOME",
                    "OPTS",
                    "OPTIONS",
                    "CHAIN",
                    "ASM",
                    "CC",
                    "CXX",
                    "LINK",
                    "COMPILE",
                    "GET",
                    "RUN",
                    "CLEAN",
                    "DOC",
                    "FMT",
                    "VET",
                    "WORKSPACE",
                    "SUMDB",
                    "AUTH",
                    "TELEMETRY",
                    "AMD",
                    "MIPS",
                    "PPC",
                    "RISCV",
                    "WASM",
                    "S390",
                    "LOONG",
                    "CRYPTO",
                    "TRACE",
                    "SCHED",
                    "MEM",
                    "MAX",
                    "CPU",
                    "PROF",
                    "NET",
                    "HTTP",
                    "EXEC",
                    "SYS",
                    "RACE",
                    "DWARF",
                    "PACKAGE",
                    "LANG",
                    "RELEASE",
                ]
                .iter()
                .any(|word| rest.starts_with(word))
        });
    // A CA or trust store by its components, bare or owned:
    // `CA_FILE`, `MY_CA_FILE`, `CERT_FILE`, `FOO_TRUST_STORE` and
    // `KEYSTORE_PASSWORD` all choose who the child trusts, and a
    // suffix list only ever caught the spellings somebody ran into.
    let trust = {
        let named = |list: &[&str]| {
            parts.iter().any(|part| {
                singular(part)
                    .iter()
                    .any(|form| list.contains(&form.as_str()))
            })
        };
        named(&[
            "CA",
            "CACERT",
            "CAFILE",
            "CAPATH",
            "CAINFO",
            "TRUSTSTORE",
            "KEYSTORE",
            "TRUST",
            "CERT",
            "CERTIFICATE",
            "PEM",
        ]) && named(&[
            "FILE",
            "DIR",
            "PATH",
            "STORE",
            "BUNDLE",
            "ROOT",
            "CERT",
            "CERTIFICATE",
            "TRUSTSTORE",
            "KEYSTORE",
            "PASSWORD",
            "INFO",
            "PEM",
            "ANCHOR",
            "CHAIN",
        ]) || ["CA", "CERT", "CERTIFICATE", "TRUST", "ROOTCA", "KEYSTORE"]
            .iter()
            .any(|root| {
                // The same compounds glued, by their halves rather
                // than a spelling each: `CABUNDLES`, `CACERTS`,
                // `CERTBUNDLES`, `TRUSTANCHORS` and `MYCAPEMS`
                // choose who the child trusts however they're
                // joined and in either number.
                upper.match_indices(root).any(|(at, _)| {
                    [
                        "BUNDLE", "CERT", "FILE", "DIR", "PATH", "STORE", "PEM", "ANCHOR", "INFO",
                        "CHAIN",
                    ]
                    .iter()
                    .any(|tail| upper[at + root.len()..].starts_with(tail))
                })
            })
    };
    retargeting_git_variable(name)
        || (github && credential_key(name))
        || tls
        || trust
        || code_path
        || go_family
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || matches!(
            upper.as_str(),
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
                | "ZDOTDIR"
                | "KSH_ENV"
                | "SHELLOPTS"
                | "BASHOPTS"
                | "PROMPT_COMMAND"
                | "CDPATH"
                | "CLASSPATH"
                | "CPATH"
                | "LIBRARY_PATH"
                | "GOFLAGS"
                | "GOENV"
                | "GOTOOLCHAIN"
                | "GOEXPERIMENT"
                | "CC"
                | "CXX"
                | "CPP"
                | "LD"
                | "AR"
                | "CFLAGS"
                | "CXXFLAGS"
                | "CPPFLAGS"
                | "LDFLAGS"
                | "MAKEFLAGS"
                | "RUSTFLAGS"
                | "RUSTDOCFLAGS"
                // Bare TLS names, which no suffix rule could see.
                | "CA_FILE" | "CAFILE" | "CACERT" | "CA_CERT" | "CA_CERTS"
                | "CAINFO" | "CAPATH" | "CA_PATH" | "CA_DIR" | "CERT_FILE"
                | "CERT_DIR" | "CERTFILE" | "TRUSTSTORE" | "KEYSTORE"
                | "TRUST_STORE" | "KEY_STORE" | "CA_STORE" | "CA_ROOT"
                | "ROOT_CA" | "ROOTCA"
                // The shell a child would run, and the homes and roots
                // the family prefixes below don't name whole.
                | "SHELL" | "COMSPEC" | "STACK_ROOT" | "STACK_YAML"
                | "VIRTUAL_ENV" | "CONDA_PREFIX" | "SDKROOT"
                | "DEVELOPER_DIR" | "ANDROID_HOME" | "ANDROID_SDK_ROOT"
        )
        || [
            // TLS stacks, then every common interpreter and build
            // tool whole: which of a family's variables loads code
            // isn't a distinction one call should lean on, and a new
            // variable in a known family needs no entry here.
            "SSL_",
            "OPENSSL_",
            "CURL_",
            "GNUTLS_",
            "X509_",
            "GH_DEBUG",
            "PYTHON",
            "PERL",
            "RUBY",
            "NODE_",
            "NODEPATH",
            "LUA_",
            "PHP",
            "DOTNET_",
            "JAVA",
            "JDK",
            "_JAVA",
            "CARGO_",
            "RUSTC",
            "GEM_",
            "BUNDLE_",
            "JULIA_",
            "DENO_",
            "BUN_",
            "NPM_CONFIG_",
            "YARN_",
            "PNPM_",
            "PIP_",
            "UV_",
            "COMPOSER_",
            "GRADLE_",
            "MAVEN_",
            "SBT_",
            "SCALA_",
            "KOTLIN_",
            "GROOVY_",
            "CLOJURE_",
            "ERL_",
            "ELIXIR_",
            "GHC_",
            "OCAML",
            "GUILE_",
            "TCL",
            "R_LIBS",
            "R_PROFILE",
            "R_ENVIRON",
            "R_HOME",
            "PKG_CONFIG_",
            "CMAKE_",
            "ZSH_",
            "FISH_",
            "AWK",
            "RUSTUP_",
            "NIX_",
            "NIXPKGS",
            "CABAL_",
            "CRYSTAL_",
            "GCONV_",
            "GTK_",
            "QT_",
            "GST_",
            "HASKELL_",
            "GHCUP_",
            "OPAM_",
            "DUNE_",
            "MIX_",
            "HEX_",
            "REBAR",
            "ZIG_",
            "NIM_",
            "DART_",
            "FLUTTER_",
            "SWIFT_",
            "XCODE_",
            "CONDA_",
            "MAMBA_",
            "POETRY_",
            "PIPENV_",
            "PYENV_",
            "RBENV_",
            "NVM_",
            "VOLTA_",
            "ASDF_",
            "MISE_",
            "SDKMAN_",
            "HOMEBREW_",
            "BASH_FUNC_",
            "BASH_FUNC",
            "KSH_",
            "FONTCONFIG_",
            "FREETYPE_",
            "MAGICK_",
            "GRAPHVIZ_",
            "LUA",
            "RAKU",
            "PERL6",
            "CHICKEN_",
            "GAMBIT_",
            "BIGLOO_",
            "SBCL_",
            "CLISP_",
            "SML_",
            "MLTON_",
            "ISABELLE_",
            "COQ_",
            "LEAN_",
            "AGDA_",
            "IDRIS_",
            "PONY_",
            "ODIN_",
            "GLEAM_",
            "BQN_",
            "FORTH_",
            "GFORT_",
            "ADA_",
            "GNAT_",
            "FORTRAN_",
            "COBOL_",
            "PASCAL_",
            "DELPHI_",
            "DUB_",
            "LDC_",
            "GDC_",
            "CRYSTAL",
            "SHARDS_",
            "ELM_",
        ]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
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
        .any(|suffix| upper.ends_with(suffix))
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

/// Whitespace, a control character, or an invisible spacing mark.
/// Decoded text can put any of them where a space might stand
/// (`token%0A=`, a NUL, a non-breaking or zero-width space), and a
/// reader that only knew space, tab and carriage return answered
/// those spellings differently for no reason anyone could state.
fn spacing_char(c: char) -> bool {
    // One definition for the whole wrapper. The classifier learned
    // the full pasted-text kin and these readers kept six invisible
    // characters, so a bidi control or the Hangul blank between a
    // scheme and its value travelled and stayed in the audit while
    // the same character separated words in pricing.
    crate::classify::unicode_spacing(c)
}

fn trim_spacing_start(s: &str) -> &str {
    s.trim_start_matches(spacing_char)
}

fn trim_spacing(s: &str) -> &str {
    s.trim_matches(spacing_char)
}

/// The words a text holds, with where each one stands, split on
/// the shared spacing predicate rather than White_Space alone.
/// The places that split text into words were where the leaks
/// went once the predicate itself was one definition: the named
/// scrubber built its words with `split_whitespace()`, so
/// `token<U+200B>FAKE-…` was one word to the record although
/// the call had refused it as two, for nearly every spacing
/// spelling there is.
fn spacing_words(text: &str) -> Vec<(usize, &str)> {
    let mut words = Vec::new();
    let mut at = 0;
    while at < text.len() {
        at += text[at..].len() - trim_spacing_start(&text[at..]).len();
        if at >= text.len() {
            break;
        }
        let end = text[at..].find(spacing_char).map_or(text.len(), |e| at + e);
        words.push((at, &text[at..end]));
        at = end;
    }
    words
}

/// A boolean, null or status word, in any case: what YAML and a
/// status line put where a value might stand. The vocabulary is
/// small and exact on purpose. `Token: expired` and
/// `Authorization: failed` are reports, and the price is just as
/// plain: a password that really is `expired` travels, the way one
/// that really is `false` already did.
fn nonmaterial_word(word: &str) -> bool {
    let word = word
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | '!' | '?' | ')' | '(' | '[' | ']'));
    // The longest word below is `unconfigured`. Lower-casing a
    // whole remainder to learn it isn't that word charged every
    // anchor and every long value for the text behind it.
    if word.len() > 12 {
        return false;
    }
    let word = word.to_ascii_lowercase();
    matches!(
        word.as_str(),
        "true"
            | "false"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "null"
            | "~"
            | "none"
            | "nil"
            | "expired"
            | "required"
            | "failed"
            | "failure"
            | "missing"
            | "empty"
            | "absent"
            | "present"
            | "invalid"
            | "valid"
            | "revoked"
            | "disabled"
            | "enabled"
            | "redacted"
            | "hidden"
            | "masked"
            | "removed"
            | "deleted"
            | "unset"
            | "unknown"
            | "configured"
            | "unconfigured"
            | "active"
            | "inactive"
            | "ok"
            | "todo"
            | "tbd"
            | "placeholder"
            | "n/a"
            | "na"
            | "not-set"
            | "not_set"
            | "..."
            | "***"
            | "****"
            | "xxx"
            | "xxxx"
    )
}

/// The length of a status word at the start of `s`, where a
/// delimiter ends the word the caller would have cut. A character
/// no status word holds settles it where it stands: a colon, an
/// equals sign, an arrow or a brace means the word isn't one, so
/// the scan stops at the next assignment or inside the next
/// container instead of reading a line with no spacing or
/// furniture in it once per assignment standing in that one long
/// word. The pending-key reading needed this as much as the value
/// reading did, since a container's first `}` can stand at its
/// centre.
fn status_word_len(s: &str, delimiter: impl Fn(char) -> bool) -> Option<usize> {
    let mut end = s.len();
    for (at, c) in s.char_indices() {
        if delimiter(c) {
            end = at;
            break;
        }
        if !c.is_ascii_alphanumeric()
            && !matches!(
                c,
                '.' | ',' | ';' | '!' | '?' | ')' | '(' | '[' | ']' | '/' | '-' | '_' | '~' | '*'
            )
        {
            return None;
        }
    }
    (end > 0 && nonmaterial_word(&s[..end])).then_some(end)
}

/// The length of a variable reference at the start of `s`, when one
/// stands there whole: `$TOKEN`, `${TOKEN}`, an Actions
/// `${{ secrets.GITHUB_TOKEN }}`, a template `{{ env.TOKEN }}`, a
/// make `$(TOKEN)` or a Windows `%TOKEN%`. A reference isn't a
/// supplied credential, which the GraphQL reader always knew and
/// the config lines didn't, so a canonical checkout step refused.
/// A default with something in it (`${TOKEN:-…}`), a quoted literal
/// inside the braces and a command substitution with a command in
/// it (`$(echo …)`, `$(gh auth token)`) aren't references here and
/// answer as material, because the literal beside the reference is
/// exactly what would travel.
fn variable_reference_len(s: &str) -> Option<usize> {
    variable_reference_len_work(s, None, &mut 0, None)
}

fn variable_reference_len_with(s: &str, index: Option<&LineIndex<'_>>) -> Option<usize> {
    variable_reference_len_work(s, None, &mut 0, index)
}

/// [`variable_reference_len`], counting the bytes its searches
/// examine. `next_close` is the caller's answer for where the next
/// `}` stands — the outer `Some` says the caller looked, the inner
/// one where — because [`variable_spans`] sweeps a whole text and
/// can say that in the sweep, while a lone call has to look for
/// itself.
fn variable_reference_len_work(
    s: &str,
    next_close: Option<Option<usize>>,
    work: &mut usize,
    index: Option<&LineIndex<'_>>,
) -> Option<usize> {
    let ident = |t: &str, work: &mut usize| {
        let n = t
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(t.len());
        *work += n + 1;
        (n > 0
            && t.bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_'))
        .then_some(n)
    };
    // A dotted or bracketed template name by its structure: each
    // segment is an identifier a template could actually look up,
    // with no quoted literal and no digit-heavy segment. Allowing
    // the characters names happen to use is what let
    // `{{ FAKE-SYNTH-123456 }}` travel as a reference, hyphens and
    // all, while `secrets.GITHUB_TOKEN` and `oauth2.token` are the
    // names templates really carry.
    let template = |inner: &str| {
        let inner = inner.trim();
        let identifier = |name: &str| {
            !name.is_empty()
                && name
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                && !name.ends_with('-')
                && name.bytes().filter(|b| b.is_ascii_digit()).count() < 4
                && name.len() < 40
        };
        !inner.is_empty()
            && inner.split('.').all(|segment| {
                let segment = segment.trim();
                // One index may stand behind a name (`items[0]`).
                let (name, index) = match segment.split_once('[') {
                    Some((name, index)) => (name.trim(), Some(index)),
                    None => (segment, None),
                };
                identifier(name)
                    && index.is_none_or(|index| {
                        index.strip_suffix(']').is_some_and(|n| {
                            !n.is_empty()
                                && (n.bytes().all(|b| b.is_ascii_digit())
                                    || (n.len() >= 2
                                        && ((n.starts_with('\'') && n.ends_with('\''))
                                            || (n.starts_with('"') && n.ends_with('"')))
                                        && identifier(&n[1..n.len() - 1])))
                        })
                    })
            })
    };
    // A template name holds no brace and no other furniture, so the
    // search for its `}}` ends at the first byte a name can't hold
    // rather than at the end of the text. Searching the whole tail
    // made a body of braces cost its square: every `{` in it looked
    // for a close that was never there. This way each search stops
    // where the next one can start, and the sweep stays linear.
    let template_len = |rest: &str, opening: usize, work: &mut usize| -> Option<usize> {
        let bytes = rest.as_bytes();
        let mut at = 0;
        loop {
            *work += 1;
            if rest[at..].starts_with("}}") {
                *work += at;
                return template(&rest[..at]).then_some(opening + at + 2);
            }
            let b = *bytes.get(at)?;
            if !(b.is_ascii_alphanumeric()
                || b.is_ascii_whitespace()
                || matches!(b, b'_' | b'.' | b'-' | b'[' | b']' | b'\'' | b'"'))
            {
                return None;
            }
            at += 1;
        }
    };
    if let Some(rest) = s.strip_prefix("${{") {
        return template_len(rest, 3, work);
    }
    if let Some(rest) = s.strip_prefix("{{") {
        return template_len(rest, 2, work);
    }
    if let Some(rest) = s.strip_prefix("${") {
        // A JS template literal looks a dotted name up exactly as
        // a template does: `${process.env.TOKEN}` is a reference,
        // where a hyphenated or digit-heavy segment isn't a name.
        if let Some(end) = rest
            .get(..rest.len().min(129))
            .and_then(|h| h.find('}'))
            .or_else(|| {
                rest.char_indices()
                    .take_while(|(i, _)| *i <= 128)
                    .find(|(_, c)| *c == '}')
                    .map(|(i, _)| i)
            })
        {
            *work += end.min(128);
            if end <= 128 && rest[..end].contains(['.', '[']) && template(&rest[..end]) {
                return Some(2 + end + 1);
            }
        }
        let rest = rest.strip_prefix('#').unwrap_or(rest);
        let n = ident(rest, work)?;
        let after = &rest[n..];
        // An empty default carries no value, and neither does an
        // error message in plain words; a default with something
        // in it does, and so does a message holding a word shaped
        // like the credential itself (`${TOKEN:?FAKE-…}`).
        for suffix in ["}", ":-}", "-}", ":+}", "^^}", ",,}"] {
            if after.starts_with(suffix) {
                return Some(s.len() - after.len() + suffix.len());
            }
        }
        if let Some(msg) = after.strip_prefix(":?").or_else(|| after.strip_prefix('?')) {
            let offset = s.len() - msg.len();
            // An error message can hold almost anything, so this
            // search can't stop early the way the template one
            // does; the sweep answers it instead, and an index
            // answers it for the value readers, which otherwise
            // read the suffix behind every unclosed opening.
            let end = match next_close {
                Some(known) => known?.checked_sub(offset)?,
                None => match index.and_then(|index| index.offset(msg).map(|at| (index, at))) {
                    Some((index, at)) => {
                        index.note_search(index.closes.len());
                        let close = *index
                            .closes
                            .get(index.closes.partition_point(|close| *close < at))?;
                        close.checked_sub(at).filter(|end| *end < msg.len())?
                    }
                    None => {
                        let found = msg.find('}');
                        *work += found.map_or(msg.len(), |at| at + 1);
                        found?
                    }
                },
            };
            // The whole message answers, since a message holds no
            // fields for a comma in it to introduce
            // (`${TOKEN:?required, x: FAKE-…}` ran on that
            // invention). The sweep's index of shaped atoms is
            // what keeps the whole message cheap however many
            // openings share one close: each opening asks a binary
            // search instead of rereading the message behind it.
            return (!strong_shaped_with(&msg[..end], Trailing::Whole, index))
                .then_some(offset + end + 1);
        }
        return None;
    }
    if let Some(rest) = s.strip_prefix("$(") {
        let n = ident(rest, work)?;
        return rest[n..].starts_with(')').then_some(2 + n + 1);
    }
    if let Some(rest) = s.strip_prefix('$') {
        return ident(rest, work).map(|n| 1 + n);
    }
    if let Some(rest) = s.strip_prefix('%') {
        let n = ident(rest, work)?;
        return rest[n..].starts_with('%').then_some(1 + n + 1);
    }
    None
}

/// The spans variable references hold in `text`. A separator inside
/// one isn't an assignment — the colon in `${TOKEN:-}` belongs to
/// the reference, and reading it as `TOKEN:` refused the empty
/// default the value reader had just run.
fn variable_spans(text: &str) -> Vec<(usize, usize)> {
    variable_spans_work(text, &mut 0)
}

/// [`variable_spans`], counting examined bytes so a test can say
/// the sweep is linear without reaching for a clock. The close
/// positions come from one pass and a pointer walks them beside
/// the openings, which is what keeps a text full of `${x:?`
/// openings from searching the tail behind every one of them.
/// The index of shaped atoms beside them counts into `work` too,
/// build and queries alike, because a counter that left the
/// trailing check outside it is how a 950 KB body of openings
/// took twenty seconds under a test that called it linear.
fn variable_spans_work(text: &str, work: &mut usize) -> Vec<(usize, usize)> {
    *work += text.len();
    // Only a text that could hold an error message pays for the
    // index its openings will ask about.
    let index = (text.contains("${") && text.contains('?')).then(|| LineIndex::atoms(text));
    let closes: Vec<usize> = text.match_indices('}').map(|(at, _)| at).collect();
    let mut close_at = 0;
    let mut spans = Vec::new();
    for (at, c) in text.char_indices() {
        *work += 1;
        if matches!(c, '$' | '{' | '%') {
            while closes.get(close_at).is_some_and(|close| *close < at) {
                close_at += 1;
            }
            let next_close = Some(closes.get(close_at).map(|close| close - at));
            if let Some(len) =
                variable_reference_len_work(&text[at..], next_close, work, index.as_ref())
            {
                spans.push((at, at + len));
            }
        }
    }
    if let Some(index) = &index {
        *work += index.work.get();
    }
    spans
}

fn in_variable(spans: &[(usize, usize)], at: usize) -> bool {
    // Spans arrive in order and can nest, so the last few starting
    // before `at` are the only ones that can hold it.
    let upto = spans.partition_point(|(start, _)| *start < at);
    spans[upto.saturating_sub(4)..upto]
        .iter()
        .any(|(_, end)| at < *end)
}

/// Whether a whole value names nothing material: a boolean or
/// status word, a variable reference, an angle placeholder
/// (`<your-token>`), a scheme standing in front of one of those
/// (`Bearer $TOKEN`, `Bearer [REDACTED]`, a Digest challenge), or
/// any of those in quotes. The brackets don't excuse a shaped
/// value, since `<hunter>` is the named price and `<FAKE-…>` isn't
/// a placeholder anyone meant to fill in later.
fn nonmaterial_value(s: &str) -> bool {
    let s = trim_spacing(s).trim_end_matches(['.', ',', ';']);
    if s.is_empty() {
        return true;
    }
    if let Some((inner, len, _)) = quoted_run(s) {
        return len >= s.len() && (trim_spacing(inner).is_empty() || nonmaterial_value(inner));
    }
    nonmaterial_word(s)
        // A scheme's name alone holds no value, quoted as
        // readily as bare; what a concatenation joins to it
        // answers in the trailing reading.
        || AUTH_SCHEMES.iter().any(|scheme| s.eq_ignore_ascii_case(scheme))
        || variable_reference_len(s).is_some_and(|n| n >= s.len())
        || (s.starts_with('<')
            && s.ends_with('>')
            && !s[1..s.len() - 1].contains('<')
            && !strong_shaped_word(&s[1..s.len() - 1]))
        || scheme_opening(s).is_some_and(|after| !scheme_value_credential(after))
}

/// One quoted run at the start of `s`, as its contents, the byte
/// after it, and the quote. Triple quotes come first, since a TOML
/// multiline string is one string rather than an empty pair with
/// the value hiding behind it.
fn quoted_run(s: &str) -> Option<(&str, usize, char)> {
    for q in ['"', '\''] {
        let triple = if q == '"' { "\"\"\"" } else { "'''" };
        if let Some(inner) = s.strip_prefix(triple) {
            return Some(match inner.find(triple) {
                Some(e) => (&inner[..e], 3 + e + 3, q),
                None => (inner, s.len(), q),
            });
        }
    }
    let q = s.chars().next().filter(|c| matches!(c, '"' | '\'' | '`'))?;
    let inner = &s[q.len_utf8()..];
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' if q != '\'' => {
                chars.next();
            }
            c if c == q => return Some((&inner[..i], q.len_utf8() + i + q.len_utf8(), q)),
            _ => {}
        }
    }
    Some((inner, s.len(), q))
}

/// The byte after a bracketed container at the start of `s`, quotes
/// and nesting respected, or the end of `s` when nobody closed it.
/// The scan charges the bytes its cursor travelled. A quoted run
/// is travelled once, because the quote reader's own scan is the
/// distance the cursor jumps.
fn container_len(s: &str, work: &mut usize) -> Option<usize> {
    *work += 1;
    let open = s.chars().next().filter(|c| matches!(c, '[' | '{' | '('))?;
    let close = match open {
        '[' => ']',
        '{' => '}',
        _ => ')',
    };
    let mut depth = 0i32;
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next()?;
        if matches!(c, '"' | '\'' | '`') {
            i += quoted_run(&s[i..]).map_or(1, |(_, n, _)| n.max(1));
            continue;
        }
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                *work += i + c.len_utf8();
                return Some(i + c.len_utf8());
            }
        }
        i += c.len_utf8();
    }
    *work += s.len();
    Some(s.len())
}

/// What the suffixes of one text share while its readers ask about
/// each of their values: how every container a pass met read, and
/// where every chain of YAML anchors or tags ended. One pass over
/// a container settles the containers inside it, and one strip
/// settles every anchor in its chain, but the callers used to throw
/// both answers away. Each credential key inside an excused
/// container therefore rescanned the levels under it, and each
/// anchor on a line stripped the anchors behind it again, which
/// turned two linear readers into the line's square.
///
/// Answers are keyed by where the slice starts and where it ends,
/// because the end is part of the question. A container cut by the
/// strict bound, a value cut at its line and the same container
/// read whole can all answer differently, so only a caller asking
/// about the same text to the same end borrows a reading. The block
/// cache shares a closer under the same discipline, for the same
/// reason: a nearer answer borrowed in the wrong place is a wrong
/// answer, however fast it arrives.
#[derive(Default)]
struct ValueCache {
    containers: std::cell::RefCell<std::collections::HashMap<(usize, usize), ContainerReading>>,
    yaml_strips: std::cell::RefCell<std::collections::HashMap<(usize, usize), usize>>,
    /// Whether a slice holds spacing anywhere, since a scheme
    /// behind a chain of anchors asks that about the same long
    /// container once per anchor.
    spaced: std::cell::RefCell<std::collections::HashMap<(usize, usize), bool>>,
    /// A scheme's whole answer for one slice and one strictness.
    /// A chain of anchors in front of a scheme asks about the same
    /// scheme once per anchor, and its pairs reading travels the
    /// container behind the first pair each time even where the
    /// container itself is shared. One cache belongs to one index
    /// or to the anchor reader's line, so the trailing questions
    /// behind an answer don't change under it.
    schemes: std::cell::RefCell<std::collections::HashMap<(usize, usize, bool), bool>>,
}

/// Whether spacing stands anywhere in `s`, shared by the readers
/// that ask about the same slice.
fn contains_spacing_shared(s: &str, shared: Option<SharedValues<'_>>) -> bool {
    let bounds = shared.and_then(|shared| shared.offset(s).map(|at| (shared, at, at + s.len())));
    if let Some((shared, at, end)) = bounds {
        if let Some(found) = shared.cache.spaced.borrow().get(&(at, end)).copied() {
            shared.note(1);
            return found;
        }
    }
    let found_at = s.find(spacing_char);
    if let Some((shared, at, end)) = bounds {
        // The scan stopped where the spacing stood, or read the
        // slice whole learning there wasn't any.
        shared.note(found_at.map_or(s.len(), |found| found + 1));
        shared
            .cache
            .spaced
            .borrow_mut()
            .insert((at, end), found_at.is_some());
    }
    found_at.is_some()
}

/// One container as a pass read it: how far it reached, whether
/// the loose pass excused it, and whether strict JSON could answer
/// differently. Only a double-quoted value holding an escape can
/// make the two readings disagree, because the pass already calls
/// every number material, a bare word JSON accepts is a status
/// word here, an unescaped string decodes to itself, and a
/// mismatched close is material in either grammar.
#[derive(Clone, Copy)]
struct ContainerReading {
    len: usize,
    empty: bool,
    json_may_differ: bool,
}

/// A cache with the text its offsets stand in and the counter its
/// passes charge. A line's index carries one, and the anchor
/// reader makes one per line without borrowing the index itself,
/// because an anchor's trailing questions have always met an index
/// of their own slice rather than the line around it.
#[derive(Clone, Copy)]
struct SharedValues<'a> {
    text: &'a str,
    cache: &'a ValueCache,
    work: &'a std::cell::Cell<usize>,
}

impl SharedValues<'_> {
    fn offset(&self, slice: &str) -> Option<usize> {
        let start = (slice.as_ptr() as usize).checked_sub(self.text.as_ptr() as usize)?;
        (start <= self.text.len() && start + slice.len() <= self.text.len()).then_some(start)
    }

    fn note(&self, work: usize) {
        self.work.set(self.work.get() + work);
    }
}

/// The length of an empty or blank value at the start of `s`: a
/// blank quoted run, or a container holding nothing material at
/// any depth (`[]`, `{ }`, `[null, ""]`, `{"x": false}`).
#[cfg(test)]
fn empty_value_len(s: &str) -> Option<usize> {
    empty_value_len_work(s, &mut 0)
}

/// The same reading with the text's shared readings, so the
/// assignments inside a container borrow the pass that settled
/// it instead of running their own.
fn empty_value_len_shared(s: &str, shared: Option<SharedValues<'_>>) -> Option<usize> {
    let mut work = 0;
    let answer = empty_value_len_inner(s, shared, &mut work);
    if let Some(shared) = shared {
        shared.note(work);
    }
    answer
}

/// That reading, charging `work` for the passes it
/// actually makes so a test can hold a deep container to its
/// length without a clock. Finding the container and judging it
/// each charge the bytes their cursor travelled, with the
/// lookahead behind a mapping key and the contents a quoted or
/// bare value asks about beside them; a strict parse attempt
/// charges its container's width however early serde stops, and
/// its number scan where serde read the document whole. The old
/// counter charged three widths whatever stood there, which made
/// a test that called this once per shape close to a tautology
/// and left the callers' square outside it entirely.
///
/// The container is judged in one forward pass with an explicit
/// stack, and that shape is the whole fix rather than a depth
/// bound over the reader it replaces. The old reader recursed
/// per level, asked serde and `container_len` about every suffix,
/// and — when a nested attempt failed — read `[null` as a
/// nonmaterial word and tried the next level, whose failure
/// retried every level under it. A closed container cut mid-word
/// by the strict 1,024-byte bound therefore cost a Fibonacci
/// recurrence at 1.2 KB, and a depth bound alone wouldn't have
/// settled it, because a bounded failure the caller retries as
/// a word is still combinatorial. Here a material token settles
/// the whole container where it stands, at any depth, so the
/// cut spelling and the pure-bracket one both cost their length
/// and a deep empty value keeps the answer its shallow spelling
/// had instead of paying for a bound.
///
/// Strict JSON still answers wherever it could disagree, keys
/// included. Only an escaped double-quoted value can make it
/// disagree, as [`ContainerReading`] explains, so the pass runs
/// first now and serde is asked exactly where an escape stands in
/// a value; asking serde about every container first was also
/// what kept the pass from recording the containers inside a
/// strict one. The pass accepts the same emptiness in the
/// spellings JSON wouldn't read — a trailing comma, single
/// quotes, an unquoted mapping key, a container nobody closed or
/// one the bound cut short — because `[null,]` and `{x: false}`
/// hold no more than their strict neighbours. A mapping key
/// counts only inside braces and only with its separator, a
/// quoted or bare value has to be nonmaterial, and a number, a
/// mismatched close or any other token makes the container
/// material.
#[cfg(test)]
fn empty_value_len_work(s: &str, work: &mut usize) -> Option<usize> {
    empty_value_len_inner(s, None, work)
}

fn empty_value_len_inner(
    s: &str,
    shared: Option<SharedValues<'_>>,
    work: &mut usize,
) -> Option<usize> {
    if let Some((inner, len, _)) = quoted_run(s) {
        *work += len;
        return trim_spacing(inner).is_empty().then_some(len);
    }
    let bounds = shared.and_then(|shared| shared.offset(s).map(|at| (shared, at, at + s.len())));
    if let Some((shared, at, end)) = bounds {
        if let Some(reading) = shared.cache.containers.borrow().get(&(at, end)).copied() {
            *work += 1;
            return container_answer(s, reading, work);
        }
    }
    let len = container_len(s, work)?;
    let mut readings = container_readings(&s[..len], len >= s.len(), work);
    // The outer container closing before the text `container_len`
    // gave it would leave the remainder inside a mismatched
    // spelling, and that isn't this value's to excuse.
    for (at, reading) in &mut readings {
        if *at == 0 && reading.len > 0 && reading.len < len {
            reading.empty = false;
        }
    }
    let root = readings
        .iter()
        .find(|(at, _)| *at == 0)
        .map(|(_, reading)| *reading)
        .unwrap_or(ContainerReading {
            len: 0,
            empty: false,
            json_may_differ: false,
        });
    if let Some((shared, at, end)) = bounds {
        // Every container the pass met, under the end this caller
        // asked to. A later assignment inside one of them asks
        // about the same text to that same end, so its reading is
        // already here.
        let mut held = shared.cache.containers.borrow_mut();
        for (start, reading) in readings {
            held.insert((at + start, end), reading);
        }
    }
    container_answer(s, root, work)
}

/// One reading as an answer, with strict JSON asked where an
/// escape could make the two grammars disagree. The escaped
/// spelling keeps the answer serde gave it before the pass ran
/// first, at any depth: past serde's own limit the parse fails
/// and the loose pass answers, exactly as it did.
fn container_answer(s: &str, reading: ContainerReading, work: &mut usize) -> Option<usize> {
    if reading.json_may_differ {
        *work += reading.len;
        if let Some(json) = Json::parse_work(&s.as_bytes()[..reading.len], work) {
            return (!json.material()).then_some(reading.len);
        }
    }
    reading.empty.then_some(reading.len)
}

/// Every container in `whole`, read in one forward pass and
/// returned by where it opens.
///
/// The pass doesn't stop at a material token or a mismatched
/// close any more, because the readers behind this one ask about
/// the containers past both: the scrubber visits every assignment
/// on a line however the first one answered, so a material centre
/// or a mismatch at the end was a square there even where the
/// call itself refused at once. A material token is counted
/// rather than marked onto every open frame, since thousands of
/// them under thousands of levels would be a square of its own,
/// and a frame is excused exactly when no material token stood
/// between its brackets. A mismatched close settles every open
/// frame at once — each one meets that same close with the same
/// container on top of its stack — and the pass then reads what
/// follows as fresh text, so a container behind the mismatch
/// still gets its own reading.
///
/// `complete` says `whole` reaches the end of the slice the caller
/// asked about. A container still open at the end of a shorter
/// `whole` could close in the text behind it, so it isn't
/// recorded there; the first caller to ask about it for itself
/// reads it whole and records what stands inside it.
fn container_readings(
    whole: &str,
    complete: bool,
    work: &mut usize,
) -> Vec<(usize, ContainerReading)> {
    struct Frame {
        open: char,
        at: usize,
        material: usize,
        escaped: usize,
    }
    let len = whole.len();
    let mut readings = Vec::new();
    let mut material = 0usize;
    let mut escaped = 0usize;
    let mut stack: Vec<Frame> = Vec::new();
    let mut i = 0;
    while i < len {
        let rest = &whole[i..];
        let Some(c) = rest.chars().next() else { break };
        if spacing_char(c) || matches!(c, ',' | ';') {
            i += c.len_utf8();
            continue;
        }
        if matches!(c, '[' | '{' | '(') {
            stack.push(Frame {
                open: c,
                at: i,
                material,
                escaped,
            });
            i += 1;
            continue;
        }
        if matches!(c, ']' | '}' | ')') {
            let opening = match c {
                ']' => '[',
                '}' => '{',
                _ => '(',
            };
            i += 1;
            if stack.last().is_some_and(|frame| frame.open == opening) {
                let frame = stack.pop().expect("the frame just matched");
                readings.push((
                    frame.at,
                    ContainerReading {
                        len: i - frame.at,
                        empty: material == frame.material,
                        json_may_differ: escaped != frame.escaped,
                    },
                ));
            } else {
                // A stray close behind a mismatch settles nothing
                // that's still open, because nothing is.
                for frame in stack.drain(..) {
                    readings.push((
                        frame.at,
                        ContainerReading {
                            len: 0,
                            empty: false,
                            json_may_differ: false,
                        },
                    ));
                }
            }
            continue;
        }
        // A separator behind a mapping key, when one stands in
        // braces. The lookahead reads spacing the pass is about
        // to consume anyway, and the counter sees it beside the
        // cursor's own distance.
        let key_separator = |at: usize, stack: &[Frame], work: &mut usize| -> Option<usize> {
            if stack.last().map(|frame| frame.open) != Some('{') {
                return None;
            }
            let after = trim_spacing_start(&whole[at..]);
            *work += len - after.len() - at + 1;
            let at = len - after.len();
            if after.starts_with(':') {
                Some(at + 1)
            } else if after.starts_with("=>") {
                Some(at + 2)
            } else if after.starts_with('=') {
                Some(at + 1)
            } else {
                None
            }
        };
        if matches!(c, '"' | '\'' | '`') {
            let Some((inner, n, quote)) = quoted_run(rest) else {
                break;
            };
            i += n;
            if let Some(after) = key_separator(i, &stack, work) {
                i = after;
                continue;
            }
            if quote == '"' && inner.contains('\\') {
                escaped += 1;
            }
            *work += inner.len();
            if !(trim_spacing(inner).is_empty() || nonmaterial_value(inner)) {
                material += 1;
            }
            continue;
        }
        // One bare token, ending where the container's own
        // punctuation begins. The punctuation nonmaterial words
        // carry (`n/a`, `...`, `null.`) stays in the token.
        let end = rest
            .find(|c: char| {
                spacing_char(c)
                    || matches!(
                        c,
                        ',' | ';' | '[' | '{' | '(' | ']' | '}' | ')' | '"' | '\'' | '`' | ':'
                    )
            })
            .unwrap_or(rest.len());
        if end == 0 {
            // A colon where a value belongs. It's material for
            // every frame standing open, and the pass reads past
            // it for the containers behind it.
            material += 1;
            i += c.len_utf8();
            continue;
        }
        let word = &rest[..end];
        *work += word.len();
        // `x=null` joins its separator to both sides, so an
        // equals sign inside a word in braces is the separator
        // and the pass resumes at the value behind it.
        if stack.last().map(|frame| frame.open) == Some('{') {
            if let Some(eq) = word.find('=').filter(|eq| *eq > 0) {
                i += eq + if word[eq..].starts_with("=>") { 2 } else { 1 };
                continue;
            }
        }
        i += end;
        if let Some(after) = key_separator(i, &stack, work) {
            i = after;
            continue;
        }
        if !nonmaterial_word(word) {
            material += 1;
        }
    }
    // The cursor's own distance, which the lookaheads and the
    // contents above stood beside rather than inside.
    *work += len;
    if complete {
        // Nobody closed these, or the bound cut them after their
        // last whole token: what stood there is what each one
        // held either way, and strict JSON can't read an unclosed
        // container however its strings are escaped.
        for frame in stack {
            readings.push((
                frame.at,
                ContainerReading {
                    len: len - frame.at,
                    empty: material == frame.material,
                    json_may_differ: false,
                },
            ));
        }
    }
    readings
}

/// A value with its YAML anchors and tags off: `&a …`, `!!str …`,
/// `!secret …`, in any order or repetition. They name or type the
/// value rather than being it, and cutting a line at the `&` is
/// what let an anchored token run beside the plain one.
///
/// One strip walks a whole chain, so it records where the chain ended
/// for every anchor and tag standing in it; the anchor reader
/// visits every `&` on a line, and without this the nth anchor
/// stripped every anchor behind it again.
fn strip_yaml_prefixes_shared<'a>(s: &'a str, shared: Option<SharedValues<'_>>) -> &'a str {
    let mut work = 0;
    let answer = strip_yaml_prefixes_work(s, shared, &mut work);
    if let Some(shared) = shared {
        shared.note(work);
    }
    answer
}

/// That strip, charging the spacing each step trims
/// and the bounded search for an anchor's or a tag's own spacing.
fn strip_yaml_prefixes_work<'a>(
    mut s: &'a str,
    shared: Option<SharedValues<'_>>,
    work: &mut usize,
) -> &'a str {
    let original = s;
    let bounds = shared.and_then(|shared| shared.offset(s).map(|at| (shared, at, at + s.len())));
    if let Some((shared, at, end)) = bounds {
        if let Some(result) = shared.cache.yaml_strips.borrow().get(&(at, end)).copied() {
            *work += 1;
            return &s[result - at..];
        }
    }
    // An anchor or tag name is short, and searching a whole
    // remainder for its spacing at every assignment made a line
    // of `a:&b:&c:…` cost its square.
    let spacing_within = |r: &str, work: &mut usize| {
        let mut end = r.len().min(1024);
        while !r.is_char_boundary(end) {
            end -= 1;
        }
        let found = r[..end].find(|c: char| spacing_char(c));
        *work += found.map_or(end, |at| at + 1);
        found
    };
    let mut visited = Vec::new();
    let answer = loop {
        if let Some((_, at, _)) = bounds {
            visited.push(at + (original.len() - s.len()));
        }
        let trimmed = trim_spacing_start(s);
        *work += s.len() - trimmed.len() + 1;
        s = trimmed;
        if let Some((_, at, _)) = bounds {
            // The trimmed place too, since that's where the next
            // caller in the chain stands.
            visited.push(at + (original.len() - s.len()));
        }
        let stripped = s
            .strip_prefix('&')
            .filter(|r| {
                r.bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
            .map(|r| {
                let n = spacing_within(r, work).unwrap_or(usize::MAX);
                // Only an anchor followed by something, or standing
                // alone; `&x=1` is another parameter.
                if n < r.len() {
                    &r[n..]
                } else {
                    s
                }
            })
            .or_else(|| {
                s.strip_prefix('!').and_then(|r| {
                    let n = spacing_within(r, work)?;
                    *work += n;
                    (n > 0
                        && r[..n].bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'_' | b'-' | b'!' | b'/' | b'.' | b':')
                        }))
                    .then_some(&r[n..])
                })
            });
        match stripped {
            Some(next) if next.len() < s.len() => s = next,
            _ => break s,
        }
    };
    if let Some((shared, at, end)) = bounds {
        let result = at + (original.len() - answer.len());
        let mut held = shared.cache.yaml_strips.borrow_mut();
        for start in visited {
            held.insert((start, end), result);
        }
    }
    answer
}

/// Whether a key names a credential, in a query, a field, a header or
/// free text.
///
/// The key answers by what its components mean, and an unrecognised
/// compound fails closed rather than waiting for somebody to add it
/// to a list. Components come from separators and camel case first,
/// so `access_token`, `accessToken` and `X-Api-Key` are the words
/// they spell, and the alphanumeric runs stand beside them so a
/// spelling camel case takes apart the wrong way (`2FA`,
/// `SAMLResponse`) still gets read joined.
///
/// Four shapes do the work, and each one only spells out the benign
/// side. A credential stem counts wherever it stands and whatever
/// follows it, except a tail that plainly makes another word:
/// `tokenbase64`, `secretblob`, `authn`, `authenticator`, `passkey`,
/// `keytab`, `truststore` and `private_pem` need no entries of their
/// own, while `tokenizer`, `secretary`, `author` and `authenticated`
/// stay the words they are. A `key`, a `code`, a `phrase` or a `seed`
/// counts with any modifier that isn't known-benign, joined or
/// separated, which is what closes `rsa_key`, `license_key`,
/// `security_code`, `one_time_code`, `recoverycode`, `seed_phrase`
/// and the next algorithm or owner nobody thought of; GitHub's cache
/// list takes a bare `key`, and `sort_key`, `public_key`,
/// `status_code`, `monkey`, `xcode`, `random_seed` and `catchphrase`
/// mean something else. Material standing after one counts too, so
/// `key_data`, `key_pem` and `codeword` don't need a modifier, while
/// `keyboard`, `keypath`, `key_value` and `code_review` run. The
/// short words (`pin`, `otp`, `pat`, `cred`, `pass`, `sig`, `mfa`,
/// `2fa` and their kin) carry ordinary glue in either order, because
/// `pincode` and `userpin` were the neighbours an exact-component
/// reading let through, and only `spin`, `sacred`, `compass` and a
/// few plain English words stand in the way. A connection string or a
/// database URL counts in any joining, since the password rides
/// inside it.
///
/// The one carve-out in the other direction is exact metadata:
/// `secret_name`, `session_count` and `token_total` name or count a
/// credential rather than holding one, in that exact shape and no
/// wider, so `secret_name_value` refuses. Everything else pays the
/// stated price. `token_type` and `tokentype` refuse beside the token
/// they describe, a public `deploy_key` refuses although GitHub's own
/// deploy keys are public halves, and an unlisted benign compound
/// such as `promo_code` or `ratelimit_key` refuses until somebody
/// can say why it's benign, rather than running until somebody
/// notices it isn't.
pub(crate) fn credential_key(key: &str) -> bool {
    if key.bytes().filter(|b| b.is_ascii_alphanumeric()).count() < 3 {
        return false;
    }
    // Words that mean a credential by themselves, wherever they
    // stand and whatever follows, bar the tails below that make a
    // different English word.
    const STEMS: &[&str] = &[
        "token",
        "secret",
        "password",
        "passwd",
        "passphrase",
        "passcode",
        "passkey",
        "pwd",
        "credential",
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
        "keytab",
        "truststore",
        "connectionstring",
        "connstring",
        "connstr",
        "mnemonic",
        "saml",
        "pem",
        "auth",
        "netrc",
        "ciphertext",
        "pkcs12",
        "kubeconfig",
        "dockerconfig",
        "htpasswd",
        "npmrc",
        "pypirc",
    ];
    // Short words that mean one however they're joined, bar the
    // English words spelled out below: `pincodefoo`, `userpinfoo`,
    // `phpsessid` and `mypatdata` count, while `spindle`, `patch`,
    // `design`, `signal` and `sidebar` stay English. An unknown
    // tail used to be what kept a word English, which is exactly
    // backwards — it kept `pincodefoo` running too.
    const SHORT: &[&str] = &[
        "totp", "otp", "csrf", "xsrf", "hmac", "dsn", "mfa", "2fa", "pin", "pat", "creds", "cred",
        "sig", "pass", "sid", "salt", "pfx",
    ];
    // How a value may be held, in any sequence, with plurals and an
    // index anywhere: `secretvalues`, `tokenbytes2`, `codesets`.
    const GLUE: &[&str] = &[
        "value",
        "data",
        "string",
        "bytes",
        "byte",
        "text",
        "blob",
        "base64",
        "b64",
        "encoded",
        "encoding",
        "hex",
        "raw",
        "plain",
        "plaintext",
        "binary",
        "material",
        "content",
        "payload",
        "file",
        "path",
        "header",
        "hash",
        "digest",
        "code",
        "key",
        "id",
        "list",
        "array",
        "set",
        "item",
        "entry",
        "field",
        "param",
        "parameter",
        "info",
        "detail",
        "record",
        "pem",
        "der",
        "word",
        "helper",
        "store",
        "ring",
        "chain",
        "pair",
    ];
    // The benign side, which is the only side worth spelling out. A
    // modifier longer than the benign word still counts as that word
    // when it ends in one (`httpstatus_code`, `mypublic_key`), except
    // for the shortest, where `foobar` would otherwise borrow `bar`.
    const BENIGN_KEY: &[&str] = &[
        "sort",
        "public",
        "cache",
        "partition",
        "primary",
        "foreign",
        "unique",
        "row",
        "map",
        "dict",
        "hot",
        "shortcut",
        "arrow",
        "enter",
        "escape",
        "function",
        "meta",
        "ctrl",
        "control",
        "shift",
        "alt",
        "command",
        "option",
        "return",
        "tab",
        "delete",
        "backspace",
        "space",
        "keyboard",
        "group",
        "join",
        "lookup",
        "index",
        "search",
        "hash",
        "shard",
        "routing",
        "idempotency",
        "dedupe",
        "dedup",
        "correlation",
        "natural",
        "surrogate",
        "composite",
        "candidate",
        "alternate",
        "reference",
        "object",
        "file",
        "path",
        "name",
        "label",
        "tag",
        "config",
        "setting",
        "preference",
        "registry",
        "json",
        "yaml",
        "field",
        "column",
        "record",
        "item",
        "entry",
        "node",
        "edge",
        "tree",
        "parent",
        "child",
        "color",
        "colour",
        "chroma",
        "answer",
        "legend",
        "major",
        "minor",
        "document",
        "cluster",
        "feature",
        "flag",
        "translation",
        "message",
        "attribute",
        "bucket",
        "locale",
        "language",
        "template",
        "component",
        "resource",
        "entity",
        "center",
        "centre",
        "property",
        "setting",
        "mon",
        "don",
        "tur",
        "hoc",
        "whis",
        "low",
        "turn",
    ];
    const BENIGN_CODE: &[&str] = &[
        "status",
        "error",
        "exit",
        "country",
        "postal",
        "color",
        "colour",
        "http",
        "response",
        "reason",
        "result",
        "return",
        "fault",
        "warning",
        "category",
        "type",
        "class",
        "product",
        "item",
        "airport",
        "currency",
        "language",
        "locale",
        "region",
        "state",
        "province",
        "area",
        "dial",
        "trans",
        "hard",
        "short",
        "source",
        "byte",
        "post",
        "hash",
        "check",
        "scan",
        "char",
        "character",
        "escape",
        "control",
        "function",
        "tracking",
        "reference",
        "internal",
        "external",
        "legacy",
        "version",
        "build",
        "release",
        "test",
        "example",
        "sample",
        "demo",
        "calling",
        "phone",
        "job",
        "tax",
        "billing",
        "department",
        "dept",
        "vendor",
        "location",
        "cost",
        "center",
        "centre",
        "project",
        "employee",
        "customer",
        "branch",
        "store",
        "warehouse",
        "course",
        "subject",
        "module",
        "program",
        "fund",
        "grant",
        "budget",
        "ledger",
        "disposition",
        "outcome",
        "severity",
        "priority",
        "plan",
        "benefit",
        "diagnosis",
        "procedure",
        "tariff",
        "customs",
        "hs",
        "unit",
        "office",
        "team",
        "division",
        "company",
        "supplier",
        "brand",
        "model",
        "isbn",
        "issn",
        "area",
        "dialling",
        "dialing",
        "national",
        "municipal",
        "zip",
        "sku",
        "bar",
        "uni",
        "de",
        "en",
        "re",
        "op",
        "qr",
        "g",
        "x",
    ];
    const BENIGN_PHRASE: &[&str] = &[
        "search",
        "catch",
        "exact",
        "query",
        "match",
        "key",
        "common",
        "english",
        "noun",
        "verb",
        "full",
        "whole",
        "given",
        "title",
        "heading",
        "input",
        "example",
        "sample",
        "text",
        "noun",
        "verb",
        "adjective",
    ];
    const BENIGN_SEED: &[&str] = &[
        "random",
        "rng",
        "prng",
        "hash",
        "test",
        "fuzz",
        "property",
        "simulation",
        "model",
        "training",
        "data",
        "flower",
        "plant",
        "bird",
        "lin",
        "flax",
        "garden",
        "crop",
        "vegetable",
        "tomato",
        "database",
        "db",
        "fixture",
        "sample",
        "example",
        "initial",
        "starting",
    ];
    // Owners whose URL or link carries a credential inside it: a
    // service that takes a password in its authority, and a link
    // that is itself the credential, however many ordinary words
    // stand between the owner and the `url`. An ordinary
    // `homepage_url` or `download_url` names none of these, while
    // a `signed_download_url` does.
    const URL_OWNERS: &[&str] = &[
        "database",
        "redis",
        "postgres",
        "postgresql",
        "mysql",
        "mariadb",
        "mongo",
        "mongodb",
        "amqp",
        "rabbit",
        "rabbitmq",
        "connection",
        "conn",
        "dsn",
        "db",
        "magic",
        "capability",
        "share",
        "sharing",
        "shared",
        "guest",
        "temporary",
        "expiring",
        "reset",
        "invite",
        "invitation",
        "verification",
        "verify",
        "login",
        "signin",
        "sso",
        "saml",
        "recovery",
        "activation",
        "activate",
        "confirm",
        "confirmation",
        "signed",
        "presigned",
        "broker",
        "smtp",
        "ldap",
        "ldaps",
        "proxy",
        "webhook",
        "queue",
        "kafka",
        "nats",
        "mqtt",
        "ftp",
        "sftp",
        "storage",
        "s3",
        "gcs",
        "azure",
        "elastic",
        "elasticsearch",
        "opensearch",
        "solr",
        "cassandra",
        "couch",
        "couchdb",
        "neo4j",
        "influx",
        "clickhouse",
        "snowflake",
        "bigquery",
        "jwt",
        "oauth",
        "bearer",
        "private",
        "secret",
        "token",
        "password",
        "credential",
        "session",
        "auth",
        "access",
        "onetime",
        "singleuse",
        "passwordless",
        "unsubscribe",
        "optout",
        "approval",
        "checkout",
        "payment",
    ];
    // Ordinary glue, in any sequence: a plural, an index, or words
    // saying how the value is held, so `codesets2` and
    // `secretvaluesdata` don't each need a spelling of their own.
    // A tail that isn't glue is what keeps `spindle` and `patch`
    // English.
    fn glue(rest: &str) -> bool {
        if rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        if rest
            .strip_prefix('s')
            .is_some_and(|r| r.is_empty() || r.bytes().all(|b| b.is_ascii_digit()))
        {
            return true;
        }
        GLUE.iter().any(|word| {
            rest.strip_prefix(word)
                .is_some_and(|r| glue(r) || r.strip_prefix('s').is_some_and(glue))
        })
    }
    // A benign modifier is the whole component, or a known ordinary
    // prefix in front of one (`mypublic_key`, `httpstatus_code`).
    // Matching by suffix is what let `nonpublic_key`,
    // `privatepublic_key` and `vaultsort_key` borrow a meaning
    // their first half had just denied, so a negation — or any
    // other unlisted prefix — never qualifies.
    let benign = |word: &str, list: &[&str]| {
        list.contains(&word)
            || [
                "my",
                "our",
                "your",
                "the",
                "http",
                "https",
                "internal",
                "external",
                "main",
                "default",
                "current",
                "new",
                "old",
                "primary",
                "secondary",
            ]
            .iter()
            .any(|prefix| word.strip_prefix(prefix).is_some_and(|r| list.contains(&r)))
    };
    // What may stand after the word and still mean something else,
    // joined or separated, as the whole tail. A bare `key`, `code`,
    // `phrase` or `seed` followed by anything else fails closed the
    // way an unknown modifier in front of it always did, because a
    // material list is only ever the spellings somebody thought of:
    // `key_data` refused while `key_string`, `key_hex`,
    // `phrase_value` and `code_hash` ran. Exact tails matter in both
    // directions, so `key_value_store` runs and
    // `key_value_store_data` doesn't, and `keycode` is the keyboard
    // word while `key_code` names material.
    const KEY_TAILS: &[&str] = &[
        "value",
        "values",
        "valuepair",
        "valuepairs",
        "valuestore",
        "valuestores",
        "id",
        "ids",
        "type",
        "types",
        "name",
        "names",
        "count",
        "counts",
        "total",
        "length",
        "size",
        "format",
        "algorithm",
        "usage",
        "press",
        "presses",
        "stroke",
        "strokes",
        "event",
        "events",
        "binding",
        "bindings",
        "map",
        "maps",
        "mapping",
        "mappings",
        "layout",
        "layouts",
        "cap",
        "caps",
        "switch",
        "switches",
        "path",
        "paths",
        "note",
        "notes",
        "word",
        "words",
        "board",
        "boards",
        "stone",
        "stones",
        "hole",
        "holes",
        "light",
        "field",
        "fields",
        "column",
        "attribute",
        "property",
        "index",
        "position",
        "order",
        "phrase",
        "phrases",
        "combo",
        "combination",
        "shortcut",
        "label",
        "text2",
        "owner",
        "version",
        "point",
        "points",
        "frame",
        "frames",
        "framecount",
        "framerate",
        "frameindex",
        "feature",
        "features",
        "server",
        "servers",
        "takeaway",
        "takeaways",
        "finding",
        "findings",
        "result",
        "results",
        "insight",
        "insights",
        "difference",
        "differences",
        "question",
        "questions",
        "issue",
        "issues",
        "metric",
        "metrics",
        "benefit",
        "benefits",
        "contact",
        "contacts",
        "personnel",
        "player",
        "players",
        "stakeholder",
        "stakeholders",
        "date",
        "dates",
        "milestone",
        "milestones",
        "assumption",
        "assumptions",
        "risk",
        "risks",
        "decision",
        "decisions",
        "change",
        "changes",
        "update",
        "updates",
        "area",
        "areas",
        "theme",
        "themes",
        "topic",
        "topics",
        "term",
        "terms",
        "concept",
        "concepts",
        "principle",
        "principles",
        "driver",
        "drivers",
        "factor",
        "factors",
        "consideration",
        "considerations",
        "requirement",
        "requirements",
        "objective",
        "objectives",
        "goal",
        "goals",
        "outcome",
        "outcomes",
        "message",
        "messages",
        "audience",
        "client",
        // A traceback's `KeyError: 'a'` reports a missing key
        // rather than holding one, in either joining.
        "error",
        "errors",
        "exception",
        "exceptions",
    ];
    const CODE_TAILS: &[&str] = &[
        "review",
        "reviews",
        "reviewer",
        "reviewers",
        "scanning",
        "owner",
        "owners",
        "base",
        "style",
        "coverage",
        "quality",
        "change",
        "changes",
        "search",
        "path",
        "paths",
        "line",
        "lines",
        "block",
        "blocks",
        "snippet",
        "snippets",
        "sample",
        "samples",
        "example",
        "examples",
        "name",
        "names",
        "id",
        "ids",
        "type",
        "types",
        "count",
        "counts",
        "length",
        "ofconduct",
        "conduct",
        "format",
        "formatting",
        "completion",
        "navigation",
        "generation",
        "analysis",
        "check",
        "checks",
        "lint",
        "point",
        "points",
        "space",
        "spaces",
        "book",
        "books",
        "page",
        "pages",
        "file",
        "files",
        "directory",
        "repo",
        "repository",
        "project",
        "c",
        "cs",
        "ownerfile",
        "ownersfile",
        "signing",
        "reviewdata",
        "reviewstatus",
        "reviewcomment",
        "reviewcomments",
        "scanningalert",
        "scanningalerts",
        "version",
        "ownername",
        "gen",
        "mod",
        "mods",
        "cov",
        "language",
        "languages",
        "contributor",
        "contributors",
        "health",
        "ownership",
        "freeze",
        "churn",
        "complexity",
        "duplication",
        "naming",
        "formatter",
        "linter",
        "editor",
        "window",
        "comment",
        "comments",
        "suggestion",
        "suggestions",
        "alert",
        "alerts",
        "tour",
        "walkthrough",
        "layout",
        "structure",
        "organisation",
        "organization",
    ];
    const PHRASE_TAILS: &[&str] = &[
        "book",
        "books",
        "name",
        "names",
        "search",
        "matching",
        "match",
        "matches",
        "count",
        "length",
        "id",
        "type",
        "gap",
        "index",
        "structure",
        "boundary",
        "boundaries",
        "list",
        "lists",
        "example",
        "examples",
    ];
    const SEED_TAILS: &[&str] = &[
        // `seed_value` is the random seed a test or a simulation
        // records, and it keeps running on that bargain; what a
        // modifier says in front of it (`recovery_seed_value`) still
        // decides the other way.
        "value", "values", "id", "count", "type", "name", "money", "round", "funding", "ling",
        "lings", "bed", "beds", "capital", "stage", "corn", "length", "index",
    ];
    let compounds: [(&str, &[&str], &[&str]); 4] = [
        ("key", BENIGN_KEY, KEY_TAILS),
        ("code", BENIGN_CODE, CODE_TAILS),
        ("phrase", BENIGN_PHRASE, PHRASE_TAILS),
        ("seed", BENIGN_SEED, SEED_TAILS),
    ];
    // A tail that's only a plural or an index, or one of the exact
    // benign tails with a plural or an index behind it.
    let benign_tail = |rest: &str, tails: &[&str]| {
        let bare = rest.trim_end_matches(|c: char| c.is_ascii_digit());
        bare.is_empty()
            || bare == "s"
            || tails.contains(&bare)
            || bare.strip_suffix('s').is_some_and(|r| tails.contains(&r))
            // A benign tail with metadata behind it, an index
            // between them included: `code_signing_name` and
            // `key_error_name` name the thing the tail already
            // made ordinary, while `code_signing_hex` and
            // `key_error_data` keep refusing, because hex and
            // data are material rather than metadata.
            || tails.iter().any(|tail| {
                bare.strip_prefix(tail).is_some_and(|meta| {
                    let meta = meta
                        .strip_prefix('s')
                        .filter(|r| !r.is_empty())
                        .unwrap_or(meta);
                    let meta = if meta.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                        let digits = meta.bytes().take_while(|b| b.is_ascii_digit()).count();
                        if digits > 2 {
                            return false;
                        }
                        &meta[digits..]
                    } else {
                        meta
                    };
                    matches!(
                        meta,
                        "name"
                            | "names"
                            | "id"
                            | "ids"
                            | "status"
                            | "state"
                            | "type"
                            | "types"
                            | "count"
                            | "counts"
                            | "total"
                            | "version"
                            | "owner"
                            | "owners"
                            | "date"
                            | "time"
                            | "label"
                            | "title"
                            | "description"
                            | "note"
                            | "format"
                            | "algorithm"
                            | "policy"
                            | "method"
                            | "provider"
                            | "scope"
                            | "level"
                            | "mode"
                    )
                })
            })
    };
    // Plain English a short word merely crosses. The accidental
    // prefix and the exact tail both have to fit, so `design`,
    // `signal`, `footpath` and `consider` run while `userpinfoo`,
    // `phpsessid` and `mysid` don't borrow their exemption.
    let english_short = |word: &str, before: &str, after: &str| {
        let (prefixes, tails): (&[&str], &[&str]) = match word {
            "pin" => (
                &["s"],
                &[
                    "ned", "ning", "ner", "ners", "nacle", "nacles", "terest", "head", "heads",
                    "point", "points", "pointed", "board", "boards", "hole", "holes", "stripe",
                    "stripes", "k", "ks", "e", "es", "eapple", "eapples", "g", "gs", "ged", "ging",
                    "t", "ts", "feather", "prick", "up", "dle", "dles", "dling", "ch", "ches",
                    "ched", "ching", "ball", "balls", "ot", "yin", "s", "wheel", "wheels",
                ],
            ),
            "pat" => (
                &["com", "ex"],
                &[
                    "ch", "ches", "ched", "ching", "tern", "terns", "ient", "ients", "ience", "h",
                    "hs", "hway", "hways", "io", "rol", "rols", "ent", "ents", "ron", "rons", "ty",
                    "tie", "riarch", "c", "hname", "chwork", "riotic", "riot", "riots", "agonia",
                    "hnames", "terned", "hology",
                ],
            ),
            "cred" => (
                &["sa", "in"],
                &[
                    "it", "its", "ited", "iting", "ible", "ibly", "ibility", "ence", "ulous",
                    "ulity", "o", "itcard",
                ],
            ),
            "sig" => (
                &["de", "as", "re", "con", "en", "un", "over", "counter"],
                &[
                    "nal",
                    "nals",
                    "naled",
                    "naling",
                    "nalling",
                    "ned",
                    "ning",
                    "nings",
                    "n",
                    "ns",
                    "nificant",
                    "nificantly",
                    "nify",
                    "nifies",
                    "ma",
                    "ht",
                    "hts",
                    "npost",
                    "nposts",
                    "net",
                    "nment",
                    "nments",
                    "ner",
                    "ners",
                    "nage",
                    "nages",
                    "nate",
                    "nated",
                    "nates",
                    "nating",
                    "nation",
                    "nations",
                    "nificance",
                    "nifier",
                    "nifiers",
                    "netring",
                    "nee",
                    "nor",
                    "nors",
                    "natory",
                    "nia",
                    // Signals, not signatures: `SIGSTATUS` and
                    // `SIGMASK` name process state.
                    "status",
                    "mask",
                    "action",
                    "actions",
                    "handler",
                    "handlers",
                    "int",
                    "term",
                    "hup",
                    "kill",
                    "quit",
                    "pipe",
                    "chld",
                    "usr1",
                    "usr2",
                    "alrm",
                    "winch",
                ],
            ),
            "pass" => (
                &["com", "by", "sur", "tres", "over", "under", "im"],
                &[
                    "enger", "engers", "port", "ports", "age", "ages", "ing", "ed", "ive", "ively",
                    "ivity", "way", "ways", "through", "book", "books", "able", "ion", "ions",
                    "ionfruit", "es", "er", "ers", "ionate", "erby", "el",
                ],
            ),
            "sid" => (
                &["in", "con", "re", "pre", "sub", "ob", "out"],
                &[
                    "e", "es", "ebar", "ebars", "ewalk", "ewalks", "eline", "elines", "eshow",
                    "ing", "er", "ered", "ering", "ers", "ent", "ents", "ence", "ency", "iary",
                    "ian", "ecar", "eeffect", "eeffects", "eload", "eloaded", "estep", "estepped",
                    "etrack", "etracked", "y", "ies", "ize", "ized", "izes", "izing", "ue", "ues",
                    "ual", "ually",
                ],
            ),
            "salt" => (
                &["ba"],
                &["y", "water", "ed", "ing", "mine", "marsh", "box", "cellar"],
            ),
            "otp" => (&["fo", "h"], &["ath", "aths", "ink"]),
            _ => (&[], &[]),
        };
        // An exact English tail is English whatever stands in front
        // (`keypath`, `userpinned`), an index included, and an
        // accidental prefix covers the rest of its own words.
        let after = after.trim_end_matches(|c: char| c.is_ascii_digit());
        tails.contains(&after) || (after.is_empty() && prefixes.contains(&before))
    };
    // Owners whose material is a credential whatever the material
    // is called, joined or separated, with only the benign side
    // spelled out the way the four compounds already answer. A
    // material list beside `signing` and `vault` was only ever the
    // spellings somebody thought of, so `signing_hex`,
    // `signing_zqx`, `vaultzqx`, `recovery_words` and `access_hex`
    // ran while `signing_material` refused. The tail has to read
    // whole as ordinary words — `identity_provider_url`,
    // `access_control_list`, `private_repo`, `root_cause_analysis`
    // — because a benign first word can't shelter the data behind
    // it, and the owner alone isn't a credential (`code_signing`,
    // a public `cert`, `ssh` in a URL).
    const OWNERS: &[&str] = &[
        "sharedaccess",
        "confidential",
        "certificate",
        "encryption",
        "decryption",
        "capability",
        "sensitive",
        "identity",
        "recovery",
        "encrypted",
        "symmetric",
        "signing",
        "private",
        "refresh",
        "entropy",
        "cipher",
        "access",
        "master",
        "client",
        "wallet",
        "crypto",
        "vault",
        "sealed",
        "login",
        "cert",
        "root",
        "api",
        "ssh",
    ];
    let benign_owner_tail = |owner: &str, tail: &str, separated: bool| {
        const COMMON: &[&str] = &[
            "name",
            "id",
            "type",
            "status",
            "state",
            "enabled",
            "disabled",
            "required",
            "count",
            "total",
            "format",
            "algorithm",
            "version",
            "owner",
            "expiry",
            "expires",
            "expiration",
            "method",
            "policy",
            "fingerprint",
            "scope",
            "audience",
            "provider",
            "level",
            "mode",
            "rate",
            "limit",
            "quota",
            "date",
            "time",
            "path",
            "dir",
            "directory",
            "url",
            "uri",
            "host",
            "port",
            "user",
            "account",
            "service",
            "system",
            "check",
            "test",
            "error",
            "message",
            "label",
            "title",
            "description",
            "note",
            "field",
            "column",
            "index",
            "order",
            "length",
            "size",
            "number",
            "valid",
            "invalid",
            "present",
            "missing",
            "configured",
            "active",
            "inactive",
            "revoked",
            "expired",
            "public",
            "publickey",
            "publickeys",
            "visible",
            "visibility",
            "address",
            "endpoint",
            "server",
            "cluster",
            "namespace",
            "role",
            "group",
            "department",
            "division",
            "team",
            "unit",
            "list",
            "set",
            "flag",
            "category",
            "class",
            "interface",
            "protocol",
            "suite",
            "standard",
            "process",
            "plan",
            "window",
            "interval",
            "cycle",
            "timeout",
            "attempt",
            "page",
            "form",
            "redirect",
            "callback",
            "balance",
            "currency",
            "source",
            "pool",
            "matrix",
            "model",
            "docs",
            "doc",
            "hold",
            "canary",
            "parent",
            "child",
            "github",
            "com",
            "org",
            "net",
            "io",
            "dev",
            "documentation",
            "base",
            "gateway",
            "response",
            "request",
            "spec",
            "schema",
            "contract",
            "health",
            "retries",
            "application",
            "app",
            "config",
            "configuration",
            "library",
            "region",
            "zone",
            "platform",
            "agent",
            "analysis",
            "report",
            "summary",
            "seconds",
            "second",
            "minutes",
            "minute",
            "hours",
            "hour",
            "days",
            "day",
            "weeks",
            "week",
            "months",
            "month",
            "years",
            "year",
            "at",
            "on",
            "in",
            "of",
            "for",
            "the",
            "a",
            "an",
            "and",
            "or",
            "to",
            "from",
            "with",
            "by",
            "per",
            "s",
            "es",
            "ed",
            "ing",
            "er",
            "ers",
            "ly",
            "ness",
            "ity",
            "ies",
            "y",
            "ible",
            "ibly",
            "ibility",
            "ment",
            "ments",
            "tion",
            "tions",
        ];
        let specific: &[&str] = match owner {
            "signing" => &[
                "bonus",
                "ceremony",
                "ceremonies",
                "party",
                "parties",
                "identity",
            ],
            "encryption" | "decryption" | "encrypted" => &["rest", "transit"],
            "crypto" => &[
                "currency",
                "currencies",
                "price",
                "prices",
                "market",
                "markets",
            ],
            "identity" => &["claims", "claim"],
            "vault" => &["engine", "engines", "mount", "mounts", "sealed", "unsealed"],
            "certificate" | "cert" => &[
                "issuer",
                "issuers",
                "subject",
                "subjects",
                "serial",
                "chain",
                "authority",
                "authorities",
                "ain",
                "ainty",
                "ainly",
                "ified",
                "ify",
                "ifies",
                "ifying",
                "ification",
                "ifications",
                "itude",
                "ificate",
                "ificates",
            ],
            "recovery" => &[
                "email",
                "emails",
                "phone",
                "phones",
                "point",
                "points",
                "objective",
            ],
            "private" => &[
                "repo",
                "repos",
                "repository",
                "repositories",
                "project",
                "projects",
                "package",
                "packages",
                "registry",
                "network",
                "networks",
                "subnet",
                "subnets",
                "ip",
                "cloud",
                "function",
                "functions",
                "variable",
                "variables",
                "property",
                "properties",
            ],
            "sealed" => &["envelope", "envelopes", "classes"],
            "access" => &[
                "control", "controls", "log", "logs", "pattern", "patterns", "point", "points",
                "layer", "layers", "denied", "granted", "ory", "ories",
            ],
            "master" => &[
                "branch", "branches", "node", "nodes", "degree", "degrees", "thesis", "copy",
                "copies", "record", "records", "piece", "pieces", "work", "works",
            ],
            "root" => &[
                "cause",
                "causes",
                "node",
                "nodes",
                "element",
                "elements",
                "object",
                "objects",
                "project",
                "projects",
                "repo",
                "repository",
                "authority",
                "package",
                "packages",
                "module",
                "modules",
                "folder",
                "folders",
                "device",
                "disk",
                "volume",
            ],
            "ssh" => &[
                "command",
                "commands",
                "option",
                "options",
                "connection",
                "connections",
            ],
            "login" => &["attempts"],
            "symmetric" => &["difference", "differences", "relation", "relations"],
            _ => &[],
        };
        if tail.is_empty() {
            return true;
        }
        if tail.len() > 64
            || !tail
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return false;
        }
        // An English word the owner itself forms when the suffix
        // stands glued to it (`accessibility`, `vaulting`,
        // `privately`, a plain plural). Separated, the same
        // fragment is no word at all: `signing_ing` and
        // `signing_s` sheltered a value exactly that way.
        if !separated
            && match owner {
                "confidential" => matches!(tail, "ly" | "ity"),
                "sensitive" => matches!(tail, "ly" | "ness"),
                "symmetric" => tail == "ally",
                "private" => matches!(tail, "ly" | "s"),
                "access" => matches!(tail, "es" | "ed" | "ing" | "ible" | "ibly" | "ibility"),
                "master" => matches!(tail, "s" | "ed" | "ing" | "y"),
                "refresh" => matches!(tail, "es" | "ed" | "ing"),
                "cipher" | "vault" | "root" => matches!(tail, "s" | "ed" | "ing"),
                "certificate" | "encryption" | "decryption" | "signing" | "client" | "wallet"
                | "login" | "cert" | "api" => tail == "s",
                _ => false,
            }
        {
            return true;
        }
        // The whole tail as ordinary words, plurals and an index
        // included, rather than a list of compounds. At least one
        // word has to be substantive, because an index or a
        // fragment on its own names an instance of the material
        // rather than a meaning beside it: `signing2`,
        // `signing_12`, `vault_on` and `api2` ran on the digits
        // and prepositions that keep `identity_provider2` and
        // `encryption_at_rest` ordinary.
        let fragment = |word: &str| {
            matches!(
                word,
                "at" | "on"
                    | "in"
                    | "of"
                    | "for"
                    | "the"
                    | "a"
                    | "an"
                    | "and"
                    | "or"
                    | "to"
                    | "from"
                    | "with"
                    | "by"
                    | "per"
                    | "s"
                    | "es"
                    | "ed"
                    | "ing"
                    | "er"
                    | "ers"
                    | "ly"
                    | "ness"
                    | "ity"
                    | "ies"
                    | "y"
                    | "ible"
                    | "ibly"
                    | "ibility"
                    | "ment"
                    | "ments"
                    | "tion"
                    | "tions"
            )
        };
        // Bit 1: reachable on fragments alone. Bit 2: reachable
        // with a substantive word in the reading.
        let mut reachable = vec![0u8; tail.len() + 1];
        reachable[0] = 1;
        for at in 0..tail.len() {
            let state = reachable[at];
            if state == 0 {
                continue;
            }
            if tail.as_bytes()[at].is_ascii_digit() {
                let mut end = at;
                while end < tail.len() && tail.as_bytes()[end].is_ascii_digit() {
                    end += 1;
                }
                if end - at <= 2 {
                    reachable[end] |= state;
                }
                continue;
            }
            for (word, substantive) in COMMON
                .iter()
                .map(|word| (*word, !fragment(word)))
                .chain(specific.iter().map(|word| (*word, true)))
            {
                if tail[at..].starts_with(word) {
                    let next = if substantive { 2 } else { state };
                    reachable[at + word.len()] |= next;
                    if tail[at + word.len()..].starts_with('s') {
                        reachable[at + word.len() + 1] |= next;
                    }
                }
            }
        }
        reachable[tail.len()] & 2 != 0
    };
    // Whether an owner occurrence counts, whatever prefix stands
    // glued in front of it. A short owner used to need a known
    // prefix, which is what let `frobapihex` and `acmecert_hex`
    // run beside `myapihex`; only the English words that merely
    // cross one stand in the way now, the way the short stems
    // already answered.
    let owner_counts = |owner: &str, before: &str, tail: &str, separated: bool| {
        if tail.is_empty() || benign_owner_tail(owner, tail, separated) {
            return false;
        }
        if owner.len() >= 5
            || before.is_empty()
            || matches!(
                before,
                "my" | "our"
                    | "your"
                    | "the"
                    | "x"
                    | "app"
                    | "gh"
                    | "github"
                    | "user"
                    | "service"
                    | "client"
                    | "server"
                    | "main"
                    | "default"
                    | "current"
                    | "new"
                    | "old"
                    | "un"
                    | "non"
                    | "a"
            )
        {
            return true;
        }
        !match owner {
            // `concert_hall`, and the words built on it.
            "cert" => before.ends_with("con"),
            // `uprooted`, `beetroot`, `grassroots` and their kin.
            "root" => [
                "up", "beet", "tap", "grass", "arrow", "blood", "square", "cube",
            ]
            .iter()
            .any(|word| before.ends_with(word)),
            // `capital`, `rapid`, `vapid`, `sapient`, `capillary`:
            // the tail is the rest of an English word, not material.
            "api" => matches!(
                tail,
                "tal"
                    | "tals"
                    | "talize"
                    | "talized"
                    | "talism"
                    | "talist"
                    | "talists"
                    | "d"
                    | "ds"
                    | "dly"
                    | "dity"
                    | "ent"
                    | "ence"
                    | "llary"
                    | "llaries"
                    | "llon"
                    | "culture"
                    | "arist"
                    | "arists"
                    | "cal"
                    | "cally"
            ),
            // `grasshopper` and `crosshatch`.
            "ssh" => tail.starts_with("opper") || tail.starts_with("atch"),
            _ => false,
        }
    };
    let part_credential = |part: &str| {
        // Plain English that ends in a short word. The list stays
        // this short on purpose: an unlisted word ending in `pin`
        // refuses, which is the price the other direction kept
        // charging to `userpin`.
        if matches!(
            part,
            "spin"
                | "spins"
                | "sacred"
                | "compat"
                | "compass"
                | "bypass"
                | "surpass"
                | "trespass"
                | "overpass"
                | "underpass"
                | "expat"
                | "keycode"
                | "keycodes"
                | "malarkey"
                | "crikey"
                | "underpin"
                | "linchpin"
                | "hairpin"
                | "clothespin"
                | "spindle"
                | "spindles"
                | "footpath"
                | "footpaths"
                | "basalt"
                | "obsidian"
                | "permalink"
                | "symlink"
                | "hyperlink"
        ) {
            return false;
        }
        if part == "basic"
            || part
                .strip_prefix("basic")
                .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
        {
            return true;
        }
        let stem = STEMS.iter().any(|stem| {
            part.match_indices(stem).any(|(at, _)| {
                let tail = &part[at + stem.len()..];
                // Only a tail that plainly makes another word saves
                // a stem. `authenticator` isn't on the list beside
                // `authenticated`, because an authenticator's value
                // is a credential and an adjective isn't.
                !match *stem {
                    "token" => matches!(
                        tail,
                        "izer"
                            | "izers"
                            | "ise"
                            | "ize"
                            | "ised"
                            | "ized"
                            | "ising"
                            | "izing"
                            | "isation"
                            | "ization"
                            | "isations"
                            | "izations"
                    ),
                    "secret" => matches!(
                        tail,
                        "ary"
                            | "aries"
                            | "ion"
                            | "ions"
                            | "ive"
                            | "ively"
                            | "e"
                            | "ed"
                            | "es"
                            | "ing"
                    ),
                    "auth" => matches!(
                        tail,
                        "or" | "ors"
                            | "ored"
                            | "oring"
                            | "orial"
                            | "ority"
                            | "oritative"
                            | "oritatively"
                            | "orship"
                            | "entic"
                            | "entically"
                            | "enticity"
                            | "enticated"
                            | "enticating"
                            | "enticate"
                            | "enticates"
                    ),
                    "pem" => tail == "das",
                    "credential" => tail == "ed",
                    _ => false,
                }
            })
        });
        if stem {
            return true;
        }
        if SHORT.iter().any(|word| {
            part.match_indices(word).any(|(at, _)| {
                !(*word == "sig" && part[at..].starts_with("signing"))
                    && !english_short(word, &part[..at], &part[at + word.len()..])
            })
        }) {
            return true;
        }
        if compounds.iter().any(|(word, benign_words, tails)| {
            part.match_indices(word).any(|(at, _)| {
                let (before, after) = (&part[..at], &part[at + word.len()..]);
                // Both directions fail closed. Any modifier that
                // isn't known-benign counts whatever tail follows it
                // (`rsakeyfoo`, `recoverycodexyz`, `pincodefoo`), and
                // a bare word counts with any tail that isn't an
                // exact benign one (`keystring`, `phrasevalue`).
                if before.is_empty() {
                    // The bare word itself is a cache key, a code or
                    // a phrase; `seed_value` and its kin are in the
                    // tails, with the bargain stated there. A glued
                    // `keycode` never reaches here, since that exact
                    // English word stands above.
                    let after = if *word == "key" && after == "code" {
                        ""
                    } else {
                        after
                    };
                    !benign_tail(after, tails)
                } else if !benign(before, benign_words) {
                    true
                } else {
                    // A benign modifier names the word, not whatever
                    // material stands behind it: `hashkeymaterial`
                    // and `sortkeydata` refuse, while the stated
                    // bargains `publickeydata` and a plain value
                    // (`statuscodevalue`) keep running.
                    !after.is_empty()
                        && !benign_tail(after, tails)
                        && !matches!(after, "value" | "values")
                        && !(*word == "key"
                            && before.ends_with("public")
                            && matches!(after, "data" | "material" | "text" | "string" | "bytes"))
                }
            })
        }) {
            return true;
        }
        // Algorithms and the files that hold them. `universal`
        // merely crosses `rsa`, so an algorithm needs to stand at an
        // end or beside a word that says what holds it, the way
        // `idrsa`, `rsadata` and a bare `ed25519` do.
        if [
            "rsa",
            "ecdsa",
            "ed25519",
            "ed448",
            "x25519",
            "x448",
            "ecdh",
            "dsa",
            "pgp",
            "gpg",
            "p12",
            "aes",
            "chacha",
            "secp256k1",
            "curve25519",
            "nistp256",
            "nistp384",
            "nistp521",
            "sr25519",
        ]
        .iter()
        .any(|algo| {
            part.match_indices(algo).any(|(at, _)| {
                let (before, after) = (&part[..at], &part[at + algo.len()..]);
                before.is_empty()
                    || after.is_empty()
                    || matches!(before, "id" | "my" | "the" | "x" | "ssh" | "private")
                    || glue(after)
            })
        }) {
            return true;
        }
        // An owner with anything after it that isn't known-benign,
        // however it's joined and whatever prefix stands glued in
        // front of it.
        if OWNERS.iter().any(|owner| {
            part.match_indices(owner)
                .any(|(at, _)| owner_counts(owner, &part[..at], &part[at + owner.len()..], false))
        }) {
            return true;
        }
        // A link that's itself the credential, with an invented
        // tail behind it as readily as at the end: `magiclinkfoo`
        // is the unknown glued tail one level out from `rsakeyfoo`.
        ["url", "uri", "link"].iter().any(|ending| {
            part.match_indices(ending).any(|(at, _)| {
                let before = &part[..at];
                !before.is_empty()
                    && URL_OWNERS.iter().any(|o| {
                        before == *o || before.ends_with(o) || (o.len() >= 4 && before.contains(o))
                    })
            })
        })
    };
    let parts = key_components(key);
    // A public algorithm identifier names a kind of key, not a key:
    // `public_key: ssh-ed25519 AAAA` and `id_rsa.pub` stay ordinary,
    // while `id_rsa`, `ssh_rsa_data` and `ed25519_key` hold material.
    let algos = ["rsa", "ecdsa", "ed25519", "ed448", "x25519", "dsa"];
    if (parts.len() >= 2
        && matches!(parts[0].as_str(), "ssh" | "sk")
        && parts.iter().any(|p| algos.contains(&p.as_str()))
        && parts.iter().all(|p| {
            matches!(
                p.as_str(),
                "ssh"
                    | "sk"
                    | "sha2"
                    | "nistp256"
                    | "nistp384"
                    | "nistp521"
                    | "openssh"
                    | "com"
                    | "pub"
                    | "public"
                    | "cert"
                    | "v01"
            ) || algos.contains(&p.as_str())
        }))
        || (parts.len() == 3
            && parts[0] == "id"
            && algos.contains(&parts[1].as_str())
            && matches!(parts[2].as_str(), "pub" | "public"))
    {
        return false;
    }
    // Exact metadata, and only that shape: a stem that names,
    // counts or reports on a credential holds none, while anything
    // standing beside it (`secret_name_value`, `my_secret_name`,
    // `auth_status_value`) answers through the shapes below.
    // `token_type` isn't here, since it refuses beside the token it
    // describes on the stated bargain, and an id is only metadata
    // for the stems whose ids are identifiers rather than sessions.
    let joined = parts.concat();
    let metadata = [
        "token",
        "secret",
        "session",
        "cookie",
        "password",
        "credential",
        "apikey",
        "auth",
        "authorization",
        "authentication",
        "passkey",
        "oauth",
        "jwt",
        "signature",
    ]
    .iter()
    .any(|stem| {
        [
            "name",
            "names",
            "count",
            "counts",
            "total",
            "totals",
            "status",
            "enabled",
            "disabled",
            "required",
            "expired",
            "valid",
            "invalid",
            "present",
            "missing",
            "configured",
            "revoked",
            "active",
            "format",
            "length",
            "version",
            "owner",
            "expiry",
            "expires",
            "method",
            "policy",
            "fingerprint",
            "algorithm",
            "scope",
            "audience",
            "provider",
            "providers",
            "rate",
            "rates",
            "limit",
            "limits",
            "quota",
            "mode",
        ]
        .iter()
        .any(|meta| {
            // No formatting here: the line reader asks this of
            // every word on a line, and hundreds of allocations a
            // word would make a long line cost seconds.
            joined.strip_prefix(stem).is_some_and(|rest| {
                // An index between the stem and its metadata is
                // still metadata: `session2_count` and
                // `secret2_name` refused beside `vault2_name`,
                // whose owner reading already knew an index.
                [rest, rest.strip_prefix('s').unwrap_or(rest)]
                    .iter()
                    .any(|rest| {
                        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                        let rest = if digits > 0 && digits <= 2 {
                            &rest[digits..]
                        } else {
                            rest
                        };
                        rest == *meta
                    })
            })
        })
    }) || matches!(
        joined.as_str(),
        "credentialid"
            | "credentialids"
            | "apikeyid"
            | "apikeyids"
            | "authtype"
            | "gpgkeyid"
            | "privatekeyid"
            | "publickeyid"
            | "keyfingerprint"
            | "authenticationtype"
            | "authorizationtype"
            // Plain idioms a stem merely crosses.
            | "cookierecipe"
            | "cookierecipes"
            | "cookieconsent"
            | "cookiebanner"
            | "secretsanta"
            | "tokeneconomy"
            | "authceremony"
            | "signaturedish"
            | "sessioncookiename"
    ) || ["token", "session", "cookie", "auth", "secret"]
        .iter()
        .any(|stem| {
            // A rate counts a credential the way a count does, so
            // `sessions_per_day` and `tokens_per_minute` are the
            // metadata shape with a unit, and only that shape.
            joined.strip_prefix(stem).is_some_and(|rest| {
                let rest = rest.strip_prefix('s').unwrap_or(rest);
                rest.strip_prefix("per").is_some_and(|unit| {
                    matches!(
                        unit,
                        "second"
                            | "seconds"
                            | "minute"
                            | "minutes"
                            | "hour"
                            | "hours"
                            | "day"
                            | "days"
                            | "week"
                            | "weeks"
                            | "month"
                            | "months"
                            | "year"
                            | "years"
                            | "user"
                            | "users"
                            | "request"
                            | "requests"
                    )
                })
            })
        });
    if metadata {
        return false;
    }
    // Where each component stands in the joined name, so a tail
    // is a slice rather than a copy. Joining the remainder again
    // for every component made one long bracketed name a square:
    // `graphql;` with `a[` eight thousand times took over a
    // second in release, almost all of it copying suffixes the
    // scrubber had already joined once. Whether a URL owner
    // stands in front of each component is decided in the same
    // pass, for the same reason.
    let mut offsets = Vec::with_capacity(parts.len() + 1);
    let mut url_owner_before = Vec::with_capacity(parts.len());
    let mut seen_url_owner = false;
    let mut at = 0;
    for part in &parts {
        offsets.push(at);
        at += part.len();
        url_owner_before.push(seen_url_owner);
        seen_url_owner |= URL_OWNERS.contains(&part.as_str());
    }
    offsets.push(at);
    // An indexed owner with an ordinary tail in the next
    // component: `vault2_name`, `api2_url` and `acmevault2_name`
    // name an instance, and neither reading joined the halves —
    // the separated check wanted a component to equal the owner,
    // and the component check saw an index standing alone, which
    // is material when nothing follows it (`vault2`, `api2` keep
    // refusing, as `vault2_hex` does). Only the component the
    // index stands in is excused, and only when its prefix names
    // no credential of its own, so `tokenvault2_name` still
    // answers for the token.
    let excused: Vec<bool> = parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            if i + 1 >= parts.len() {
                return false;
            }
            OWNERS.iter().any(|owner| {
                let Some(at) = part.rfind(owner) else {
                    return false;
                };
                let (before, after) = (&part[..at], &part[at + owner.len()..]);
                let digits = after.strip_prefix('s').unwrap_or(after);
                !digits.is_empty()
                    && digits.len() <= 2
                    && digits.bytes().all(|b| b.is_ascii_digit())
                    && (before.is_empty() || !part_credential(before))
                    && benign_owner_tail(owner, &joined[offsets[i] + at + owner.len()..], true)
            })
        })
        .collect();
    // The same compounds, separated. A known-benign modifier names
    // its word, not whatever material stands behind it, so
    // `hash_key_material` and `sort_key_data` refuse while the
    // stated bargains `public_key_data` and `status_code_value`
    // run. The tail is the whole remainder, so a benign first word
    // can't shelter what follows.
    for (i, part) in parts.iter().enumerate() {
        let before = i.checked_sub(1).map(|j| parts[j].as_str());
        let after = parts.get(i + 1).map(String::as_str);
        if let Some((word, benign_words, tails)) = compounds
            .iter()
            .find(|(word, _, _)| part == word || part.strip_suffix('s') == Some(word))
        {
            // A benign modifier doesn't survive a negation or a
            // credential word in front of it, separated any more
            // than glued: `non_public_key`, `private_public_key`
            // and `secret_sort_key_data` denied their own meaning
            // before the benign word arrived, while `user_public_key`
            // and `ssh_public_key` keep it.
            let denied = parts[..i.saturating_sub(1)].iter().any(|p| {
                matches!(
                    p.as_str(),
                    "non"
                        | "not"
                        | "no"
                        | "never"
                        | "un"
                        | "anti"
                        | "private"
                        | "secret"
                        | "hidden"
                        | "secure"
                        | "insecure"
                        | "vault"
                        | "token"
                        | "password"
                        | "credential"
                        | "auth"
                        | "rsa"
                        | "signing"
                        | "encryption"
                        | "master"
                        | "root"
                        // Every owner whose material is a credential
                        // denies the benign modifier behind it,
                        // `encrypted_public_key` and
                        // `confidential_sort_key` included; `ssh`,
                        // `client` and `api` keep their public keys.
                        | "encrypted"
                        | "sensitive"
                        | "confidential"
                        | "sealed"
                        | "decryption"
                        | "crypto"
                        | "cipher"
                        | "identity"
                        | "cert"
                        | "certificate"
                        | "recovery"
                        | "capability"
                        | "entropy"
                        | "symmetric"
                        | "sharedaccess"
                        | "aes"
                        | "ec"
                        | "dh"
                        | "ed25519"
                        | "ecdsa"
                        | "gpg"
                        | "pgp"
                ) || part_credential(p)
            });
            let tail = &joined[offsets[i + 1]..];
            match before {
                Some(b) if !benign(b, benign_words) || denied => return true,
                Some(b) => {
                    if !tail.is_empty()
                        && !benign_tail(tail, tails)
                        && !matches!(tail, "value" | "values")
                        && !(*word == "key"
                            && b.ends_with("public")
                            && matches!(tail, "data" | "material" | "text" | "string" | "bytes"))
                    {
                        return true;
                    }
                }
                None => {
                    // `keys_value` carries its plural in the word
                    // itself, so the tail answers on its own.
                    if !tail.is_empty() && !benign_tail(tail, tails) {
                        return true;
                    }
                }
            }
        }
        if matches!(part.as_str(), "conn" | "connection")
            && after.is_some_and(|a| matches!(a, "string" | "str" | "url" | "uri" | "dsn"))
        {
            return true;
        }
        if matches!(part.as_str(), "url" | "uri" | "link") && url_owner_before[i] {
            return true;
        }
        // `id_rsa` and its kin, which name the file rather than the
        // word `key`.
        if part == "id"
            && after.is_some_and(|a| {
                matches!(
                    a,
                    "rsa"
                        | "ecdsa"
                        | "ed25519"
                        | "ed448"
                        | "x25519"
                        | "dsa"
                        | "ssh"
                        | "pgp"
                        | "gpg"
                        | "identity"
                        | "private"
                        | "p12"
                )
            })
        {
            return true;
        }
        // An owner with anything after it that isn't known-benign,
        // separated the same way the glued reading answers, with
        // the short algorithms beside them.
        if let Some(owner) = OWNERS
            .iter()
            .find(|owner| part == *owner || part.strip_suffix('s') == Some(owner))
            .copied()
            .or_else(|| matches!(part.as_str(), "ec" | "dh").then_some("crypto"))
        {
            let tail = &joined[offsets[i + 1]..];
            if !tail.is_empty() && !benign_owner_tail(owner, tail, true) {
                return true;
            }
        }
        // The same owner behind a glued prefix, with its tail in
        // the next component: `acmesigning_hex` is what a company
        // prefix actually produces, and neither reading joined the
        // halves while the separated check wanted a component to
        // equal the owner and the component check saw nothing after
        // it. An index or a plural may stand between them
        // (`acmesigning2_hex`, `acmesignings_hex`), and the short
        // algorithms answer beside the owners.
        if i + 1 < parts.len() {
            for (spelling, owner) in OWNERS
                .iter()
                .map(|owner| (*owner, *owner))
                .chain([("ec", "crypto"), ("dh", "crypto")])
            {
                let Some(at) = part.rfind(spelling) else {
                    continue;
                };
                let (before, after) = (&part[..at], &part[at + spelling.len()..]);
                // `exec`, `codec` and `spec` merely cross `ec`.
                if before.is_empty()
                    || (spelling == "ec" && matches!(before, "ex" | "cod" | "sp" | "s"))
                    || !(after.is_empty()
                        || after == "s"
                        || after.bytes().all(|b| b.is_ascii_digit())
                        || (after.len() > 1
                            && after.starts_with('s')
                            && after[1..].bytes().all(|b| b.is_ascii_digit())))
                {
                    continue;
                }
                let tail = &joined[offsets[i] + at + spelling.len()..];
                if owner_counts(owner, before, tail, true) {
                    return true;
                }
            }
        }
    }
    // Components and the runs they came from both answer, since
    // camel case takes `2FA` and `SAMLResponse` apart in places no
    // compound stands.
    let excused_names: std::collections::HashSet<&str> = parts
        .iter()
        .enumerate()
        .filter(|(i, _)| excused[*i])
        .map(|(_, part)| part.as_str())
        .collect();
    parts
        .iter()
        .enumerate()
        .any(|(i, part)| !excused[i] && part_credential(part))
        || key
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|r| !r.is_empty())
            .any(|r| {
                let r = r.to_ascii_lowercase();
                !excused_names.contains(r.as_str()) && part_credential(&r)
            })
}

/// Whether an assignment is the Actions `id-token` permission
/// rather than a supplied token: the hyphenated name GitHub
/// spells, in any nesting or quoting, with `read`, `write` or
/// `none` behind it and nothing material beside that word. The
/// value decides, because `id_token` is an OIDC token's own name
/// and `id-token: FAKE-…` or `id-token: write # FAKE-…` can't be
/// told from one; a trailing comment in plain words, a comma and
/// the next permission, or quotes around the word keep the
/// workflow ordinary on every route that reads one.
/// The permission question for a value that stands whole — a JSON
/// string or a field's own value — where the first line decides
/// nothing on its own. `{"id-token":"write\nFAKE-…"}` ran because
/// the line reader's first-line bargain met a complete string, and
/// a string holds no next permission for a comma in it to
/// introduce either, so only the permission word with at most a
/// plain comment beside it is the permission there.
fn workflow_permission_value(key: &str, value: &str) -> bool {
    workflow_permission_with(key, value, Trailing::Whole, None, true, false)
}

fn workflow_permission_with(
    key: &str,
    rest: &str,
    mode: Trailing,
    index: Option<&LineIndex<'_>>,
    whole: bool,
    one_value: bool,
) -> bool {
    let key = key.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | ' '));
    let key = key
        .rsplit(['[', '.'])
        .next()
        .unwrap_or(key)
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ']' | ' '));
    if !key.eq_ignore_ascii_case("id-token") {
        return false;
    }
    // A complete string and one parameter value both hold their
    // newlines: `id-token=write%0AFAKE-…` is one value, not a
    // permission with a sentence underneath it. The parameter
    // reading still lets a real `&sha=` end the value, which the
    // whole-string reading has no field to do.
    let rest = if whole || one_value {
        rest
    } else {
        rest.split(['\n', '\r']).next().unwrap_or("")
    };
    let mut s = trim_spacing_start(rest);
    if let Some(r) = s.strip_prefix('=') {
        s = trim_spacing_start(r);
    }
    s = strip_yaml_prefixes_shared(s, index.map(|index| index.shared()));
    let (word, trailing) = if let Some((inner, len, _)) = quoted_run(s) {
        (inner, &s[len..])
    } else {
        // `write` is the longest permission, so a word still
        // running past it isn't one, however far its delimiter
        // stands.
        let mut end = s.len();
        for (at, c) in s.char_indices() {
            if spacing_char(c) || matches!(c, ',' | ';' | '|' | '}' | ']' | ')' | '#') {
                end = at;
                break;
            }
            if at >= 5 {
                return false;
            }
        }
        (&s[..end], &s[end..])
    };
    if word.trim().len() > 5
        || !matches!(
            word.trim().to_ascii_lowercase().as_str(),
            "read" | "write" | "none"
        )
    {
        return false;
    }
    if whole {
        let trailing = trim_spacing(trailing);
        return trailing.is_empty()
            || (comment_line(trailing) && !strong_shaped_with(trailing, Trailing::Whole, None));
    }
    !strict_trailing_with(trailing, mode, index)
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
    if !text.contains('%') {
        return Some(text.to_string());
    }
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

/// The key standing before the `=` or `:` at `at`, with where it
/// starts, when one does.
///
/// This is the one reader behind the credential scan, the method
/// override scan and the scrubber, because readers that disagreed
/// are what let a quoted or spaced key through: the quote right
/// before a JSON colon counted as a separator, so `"token": "…"`
/// read back empty and canonical TOML's `token = "…"` did the same
/// work with a space. Trailing spacing of every kind, quotes and
/// Markdown emphasis therefore come off first, and
/// what remains reads back over the characters a key is made of —
/// brackets included, so `a[token] = …` and `"a[secret]" : …` keep
/// their nesting — stopping at whatever separator stands before it,
/// which is why the caller doesn't need to know whether it was
/// reading a query, a matrix parameter, JSON, TOML or a header.
fn key_before_separator(text: &str, at: usize) -> Option<(usize, &str)> {
    key_before_separator_work(text, at, &mut 0)
}

/// [`key_before_separator`], charging `work` for the spacing and
/// the key it walks back over, so an index build that runs it at
/// every separator can't hide that walking inside a flat charge.
fn key_before_separator_work<'a>(
    text: &'a str,
    at: usize,
    work: &mut usize,
) -> Option<(usize, &'a str)> {
    // Characters rather than bytes, because the spacing that can
    // stand here isn't all ASCII: a decoded newline, vertical tab,
    // NUL, non-breaking space or zero-width space answers exactly
    // the way a space does. Quotes and Markdown emphasis come off
    // with it, so `**token:**` reads as the assignment it is.
    let mut end = at;
    while end > 0 {
        let Some((i, c)) = text[..end].char_indices().next_back() else {
            break;
        };
        if spacing_char(c) || matches!(c, '"' | '\'' | '`' | '*' | '~') {
            end = i;
        } else {
            break;
        }
    }
    let bytes = text.as_bytes();
    let mut start = end;
    while start > 0
        && (bytes[start - 1].is_ascii_alphanumeric()
            || matches!(
                bytes[start - 1],
                // Quotes inside the run, so `os.environ["TOKEN"] =`
                // keeps the name its brackets hold.
                b'_' | b'-' | b'.' | b'[' | b']' | b'+' | b'$' | b'"' | b'\''
            ))
    {
        start -= 1;
    }
    // The spacing that came off, the key, and the one character
    // each walk stopped at.
    *work += at - start + 2;
    (start < end).then_some((start, &text[start..end]))
}

/// Whether what follows a value is only furniture: another
/// parameter, a closing bracket, or a comment.
fn trailing_furniture(s: &str) -> bool {
    let s = trim_spacing_start(s);
    s.is_empty()
        || s.starts_with(['&', ';', ',', '|', '?', '}', ']', ')'])
        || s.starts_with("# ")
        || s.starts_with("#\t")
        || s == "#"
        || s.starts_with("//")
        || s.starts_with("/*")
        || s.starts_with("<!--")
        || s.starts_with("-->")
        || s.starts_with("?>")
        || s.starts_with("*/")
        || s.starts_with("/>")
        || s.starts_with('>')
}

/// Whether `s` is a block-scalar indicator with nothing after it
/// on its line (`|`, `>-`, `|2`, with a comment allowed). The
/// value stands on the lines below, and the text reader judges it
/// there rather than this one pretending the bar is a value.
fn block_scalar_indicator(s: &str) -> bool {
    let s = trim_spacing(s);
    let Some(rest) = s.strip_prefix(['|', '>']) else {
        return false;
    };
    let rest = rest.trim_start_matches(|c: char| matches!(c, '+' | '-') || c.is_ascii_digit());
    trailing_furniture(rest) || trim_spacing_start(rest).starts_with('#')
}

/// Whether anything material stands where an assignment's value
/// belongs, on the line the value opens on.
///
/// The reader looks past everything that holds nothing, in any
/// concatenation, order or repetition — empty and blank quoted
/// runs, `[]`, `{}`, `[null, ""]`, anchors and tags — because
/// stopping at the first quote is what let `token=""FAKE-…`,
/// `token=[] FAKE-…` and `_method=""DELETE` run everywhere and
/// land in the audit in full, this being the shared reader.
/// Shell concatenation makes that canonical rather than contrived.
/// A boolean, a status word, a variable reference or an angle
/// placeholder standing whole holds nothing either, while anything
/// material beside one does, so `${TOKEN}FAKE-…` and
/// `${TOKEN:-FAKE-…}` answer yes. Another parameter's separator
/// holds nothing, and a value on the next line counts, since YAML
/// puts one there; what follows on later lines doesn't, or
/// `Token: expired` would refuse for the sentence underneath it.
/// The strict value question, with the strict scans' bound
/// left to the caller. The reader trims first and then examines
/// the first 1,024 bytes, beginning with the first byte that
/// isn't spacing, so an endpoint's 1,100 spaces before a value
/// don't spend the bound; material whose first byte is the
/// 1,025th or later is the strict limit the guide names. The
/// scrubber holds an index of its text, so it reads the line
/// whole rather than keeping in the audit what the line reader
/// refused.
///
/// One parameter value isn't a config line, which is what
/// `one_value` says. Cutting every value at its first newline,
/// percent escapes already decoded, meant `token=expired%0A…`
/// travelled however close the shaped word stood, and nobody
/// should need 1,100 spaces when three bytes do the same work.
/// An endpoint, a header value or a positional therefore reads
/// its value through its newlines and carriage returns, inside
/// the same bound, with a real `&sha=` still ending it. A config
/// line keeps its first-line bargain, or `Token: expired` would
/// refuse for the sentence underneath it.
fn assignment_value_with(
    rest: &str,
    mode: Trailing,
    index: Option<&LineIndex<'_>>,
    bounded: bool,
    one_value: bool,
) -> bool {
    let rest = trim_spacing_start(rest);
    // Bounded before the line is cut, since scanning a long
    // remainder for its newline at every separator is quadratic
    // on a body of parameters, and a value's opening is what
    // decides material anyway.
    let mut end = if bounded {
        rest.len().min(1024)
    } else {
        rest.len()
    };
    // A character whose first byte stands inside the bound is
    // inside it whole. Clipping back to a boundary dropped an
    // `é` whose first byte was the 1,024th, where the plain word
    // in that position refused.
    while end < rest.len() && !rest.is_char_boundary(end) {
        end += 1;
    }
    let line = if one_value {
        &rest[..end]
    } else if let Some((index, at)) =
        index.and_then(|index| index.offset(rest).map(|at| (index, at)))
    {
        &rest[..(index.line_end(at) - at).min(end)]
    } else {
        rest[..end].split(['\n', '\r']).next().unwrap_or("")
    };
    value_material_with(line, mode, index)
}

fn value_material_with(s: &str, mode: Trailing, index: Option<&LineIndex<'_>>) -> bool {
    value_material_shared(s, mode, index, index.map(|index| index.shared()))
}

/// [`value_material_with`] with shared readings the caller holds
/// apart from an index. The anchor reader is that caller: its
/// trailing questions have always met an index of their own slice,
/// so it can't borrow a line index just to share a container, and
/// a scheme behind a chain of anchors has to borrow the same
/// readings or every anchor pays for the scheme's container.
fn value_material_shared(
    mut s: &str,
    mode: Trailing,
    index: Option<&LineIndex<'_>>,
    shared: Option<SharedValues<'_>>,
) -> bool {
    // `:=`, `=>` and `==` are one separator, not a value that
    // opens with punctuation.
    s = trim_spacing_start(s);
    if block_scalar_indicator(s) {
        return strong_shaped_with(s, mode, index);
    }
    if let Some(rest) = s.strip_prefix('=').or_else(|| {
        s.strip_prefix('>')
            .filter(|r| !r.is_empty() && !trim_spacing_start(r).is_empty())
    }) {
        s = trim_spacing_start(rest);
    }
    if (s.starts_with("**") || s.starts_with("__") || s.starts_with("~~"))
        && s[2..].bytes().any(|b| b.is_ascii_alphanumeric())
    {
        s = trim_spacing_start(&s[2..]);
    }
    loop {
        s = strip_yaml_prefixes_shared(s, shared);
        if block_scalar_indicator(s) {
            return strong_shaped_with(s, mode, index);
        }
        match empty_value_len_shared(s, shared) {
            Some(n) if n > 0 => s = trim_spacing_start(&s[n..]),
            _ => break,
        }
    }
    if s.is_empty() {
        return false;
    }
    // Furniture and a comment marker are places a shaped word can
    // stand, not the end of the question; a separator that
    // introduces the next named field still holds nothing.
    if s.starts_with(['&', ';', ',', '|', '?', '}', ']', ')', '#'])
        || ["//", "/*", "<!--", "-- ", "% ", "(*"]
            .iter()
            .any(|m| s.starts_with(m))
    {
        return trailing_material_with(s, mode, index);
    }
    if let Some(after) = scheme_opening(s) {
        return scheme_value_shared(after, true, index, shared);
    }
    if let Some(n) = variable_reference_len_with(s, index) {
        return strict_trailing_with(&s[n..], mode, index);
    }
    // A container the empty reading didn't excuse holds something
    // material, wherever in it that token stands. Reading on
    // from here threw that answer away: `[null` trims to a
    // nonmaterial word, so `[null,[null,hunter]]` and its deeper
    // spellings met only the trailing shaped test and ran in a
    // header and on a target, although a field file refused them
    // through its other readers and `[hunter]` refused
    // everywhere. A reference is asked first, since
    // `{{ env.TOKEN }}` opens with a brace too.
    if s.starts_with(['[', '{', '(']) {
        return true;
    }
    if let Some((inner, len, _)) = quoted_run(s) {
        if nonmaterial_value(inner) {
            return strict_trailing_with(&s[len..], mode, index);
        }
        return true;
    }
    if let Some(inner) = s.strip_prefix('<') {
        // The first of the three decides it, since an inner `<`
        // or `=` refuses the placeholder however far behind it
        // a `>` stands. Searching for the close alone read the
        // suffix behind every unclosed `<` on a line.
        if let Some(end) = inner
            .find(['>', '<', '='])
            .map(|at| at + 1)
            .filter(|at| s.as_bytes()[*at] == b'>')
        {
            return strong_shaped_word(&inner[..end - 1])
                || strict_trailing_with(&s[end + 1..], mode, index);
        }
    }
    if let Some(word_end) = status_word_len(s, |c| {
        spacing_char(c) || matches!(c, '&' | ';' | ',' | '|' | '?' | '}' | ']' | ')')
    }) {
        return strict_trailing_with(&s[word_end..], mode, index);
    }
    true
}

/// Whether any `=`, `:` or arrow in `text` has a key `wanted`
/// accepts and material behind it, in any spacing or quoting.
fn named_assignment(text: &str, wanted: impl Fn(&str) -> bool) -> bool {
    named_assignment_with(text, wanted, false)
}

/// [`named_assignment`], with every assignment read as a
/// parameter when `params` stands: a target's query isn't a
/// config line, so no colon in it introduces a field. Without
/// it, the separator itself says which reading the value meets —
/// an `=` value's later fields are parameters, a `:` value's are
/// config fields — which keeps `{token: expired, sha: …}` and
/// `token=expired,x:…` from having to share an answer.
fn named_assignment_with(text: &str, wanted: impl Fn(&str) -> bool, params: bool) -> bool {
    named_assignment_bounded(text, wanted, params, false)
}

fn named_assignment_bounded(
    text: &str,
    wanted: impl Fn(&str) -> bool,
    params: bool,
    bounded: bool,
) -> bool {
    let bytes = text.as_bytes();
    let spans = variable_spans(text);
    let index = LineIndex::new(text);
    (0..bytes.len()).any(|i| {
        let value_at = if matches!(bytes[i], b'=' | b':') {
            i + 1
        } else if (bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'>'))
            || (bytes[i] == b'<' && bytes.get(i + 1) == Some(&b'-'))
        {
            i + 2
        } else {
            return false;
        };
        let mode = if params || bytes[i] == b'=' {
            Trailing::Params
        } else {
            Trailing::Config
        };
        // The key first: it's the cheap question, and asking the
        // value reader about every separator in a long parameter
        // list charges its bounded window to names nobody wanted.
        value_at <= text.len()
            && text.is_char_boundary(i)
            && !in_variable(&spans, i)
            && key_before_separator(text, i).is_some_and(|(_, key)| {
                // A scheme's colon isn't an assignment, here as in
                // the line reader: `https://api.github.com:443/…`
                // is an address with a port.
                !KNOWN_SCHEMES.contains(&key.to_ascii_lowercase().as_str())
                    && wanted(key)
                    && assignment_value_with(&text[value_at..], mode, Some(&index), bounded, params)
                    && !workflow_permission_with(
                        key,
                        &text[value_at..],
                        mode,
                        Some(&index),
                        false,
                        params,
                    )
            })
    })
}

/// Whether decoded text carries a named credential anywhere a parameter
/// could stand. Every `=` and `:` answers through
/// [`key_before_separator`], so `?x=1,token=…`, `user/token=…`, a
/// nested `q=token=…`, a JSON `"token" : "…"`, TOML's
/// `token = "…"` and an endpoint's `token%20=…` are one question
/// rather than six lists. A comma isn't a standard query separator,
/// which doesn't matter here: a front end or a list parser that
/// treats it as one is exactly the habit the wrapper won't lean on.
/// The value has to hold something, so `token=`, `token=""` and
/// `token=&x=1` stay absent, and a colon doing ordinary work
/// (`https:`, a time, a search qualifier like `author:`) names no
/// credential.
fn named_credential(text: &str) -> bool {
    named_assignment(text, credential_key)
}

/// Whether a target's query, fragment or path parameters carry a
/// credential of their own. Every parameter answers, not only
/// `access_token`, and the escapes come off first, since
/// `user%3Faccess_token%3D…` is the same request spelled for a front
/// end that decodes it. Nesting past the decoding bound answers yes,
/// because a value nobody can finish reading isn't a clean one.
fn credential_parameter(value: &str) -> bool {
    credential_parameter_bounded(value, false)
}

/// [`credential_parameter`], with the strict 1,024-byte bound left
/// to the caller. The bound belongs to a target — an endpoint and
/// the places read as one — because every route that answered only
/// through this scan inherited it, so a benign-named header and a
/// clone branch let material past the bound travel exactly as the
/// priced endpoint did.
fn credential_parameter_bounded(value: &str, bounded: bool) -> bool {
    percent_decoded(value).is_none_or(|decoded| {
        named_assignment_bounded(&decoded, credential_key, true, bounded)
            // An unnamed scheme in a query isn't scanned by the
            // named reader at all, although a scheme under a
            // benign header name is: `user?x=Bearer …` ran beside
            // `user?authorization=Bearer …` refusing.
            || scheme_value_line_credential(&decoded)
    })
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
        Json::parse_work(bytes, &mut 0)
    }

    /// [`Json::parse`], counting the bytes the number scan
    /// examines. Serde goes first and the scan runs only on a
    /// document serde read whole, because the other order walked
    /// the remainder behind every assignment on a long line
    /// before serde rejected `{x` in a few bytes, and that square
    /// was the whole cost of a pasted minified config. Bytes serde
    /// won't read answer `None` either way, so nothing is lost by
    /// asking it first.
    fn parse_work(bytes: &[u8], work: &mut usize) -> Option<Json> {
        let value = serde_json::from_slice(bytes).ok()?;
        // The bytes still answer for numbers outside the finite
        // range, because which visitor a number reaches depends on
        // features another crate in the workspace may have turned
        // on: alone, serde reads `1e999` as infinity through
        // `visit_f64`, while `arbitrary_precision` never sends it
        // there at all. A body shouldn't parse in one build and
        // refuse in another.
        if json_number_out_of_range_work(bytes, work) {
            return None;
        }
        Some(value)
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
            Json::String(s) => !nonmaterial_value(s),
            Json::Number => true,
            Json::Array(items) => items.iter().any(Json::material),
            Json::Object(pairs) => pairs.iter().any(|(_, v)| v.material()),
            Json::Null | Json::Bool => false,
        }
    }
}

/// Whether a number outside a string names a value the finite range
/// can't hold.
///
/// A four-hundred digit integer refuses beside `1e999` and
/// `1.8e308`, because serde alone can't read it at all while an
/// arbitrary-precision build holds it exactly, and the same body
/// shouldn't answer two ways. A string's
/// contents aren't numbers however they're spelled, escaped quotes
/// included, and `1e-999` and `0e999` are finite values that happen
/// to be zero. A token that isn't a number at all is serde's to
/// refuse, so this scan only answers for well-formed ones.
fn json_number_out_of_range_work(bytes: &[u8], work: &mut usize) -> bool {
    *work += bytes.len();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                i += 1;
                while i < bytes.len()
                    && (bytes[i].is_ascii_digit()
                        || matches!(bytes[i], b'.' | b'e' | b'E' | b'+' | b'-'))
                {
                    i += 1;
                }
                let token = &bytes[start..i];
                if std::str::from_utf8(token)
                    .ok()
                    .and_then(|t| t.parse::<f64>().ok())
                    .is_some_and(|v| !v.is_finite())
                {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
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
                // The byte scan in `parse` answers for numbers
                // outside the finite range, once serde has read
                // the document whole.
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

/// Bytes with a UTF-16 or UTF-32 spelling, marked or not, folded to
/// the ASCII structure they carry. Non-ASCII units become `?`, since
/// only the furniture matters here and a string's contents don't.
/// An unmarked spelling is recognised by where its zero bytes stand,
/// which is the only thing that distinguishes it from prose that
/// happens to hold a NUL, and the first unit has to be ASCII (or a
/// non-breaking space, which keeps the same zeroes) either way
/// because a document opens with spacing, a comment or a bracket. A
/// first unit outside that — a letter, a zero-width space — isn't
/// recognised unmarked, which is the stated limit; the content
/// guard still decodes the escapes in such bytes where it can see
/// the wide pattern in the units behind the first.
/// A wide spelling's width, endianness and where its units begin.
struct WideStructure {
    offset: usize,
    width: usize,
    little: bool,
}

fn wide_structure(bytes: &[u8]) -> Option<WideStructure> {
    let ascii = |b: u8| {
        matches!(
            b,
            b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r' | 0x20..=0x7e | 0xa0
        )
    };
    for (mark, width, little) in [
        (&[0xff, 0xfe, 0, 0][..], 4, true),
        (&[0, 0, 0xfe, 0xff][..], 4, false),
        (&[0xff, 0xfe][..], 2, true),
        (&[0xfe, 0xff][..], 2, false),
    ] {
        if bytes.starts_with(mark) {
            return Some(WideStructure {
                offset: mark.len(),
                width,
                little,
            });
        }
    }
    let (width, little) = if bytes.len() >= 4 && ascii(bytes[0]) && bytes[1..4] == [0, 0, 0] {
        (4, true)
    } else if bytes.len() >= 4 && bytes[..3] == [0, 0, 0] && ascii(bytes[3]) {
        (4, false)
    } else if bytes.len() >= 2 && ascii(bytes[0]) && bytes[1] == 0 {
        (2, true)
    } else if bytes.len() >= 2 && bytes[0] == 0 && ascii(bytes[1]) {
        (2, false)
    } else {
        return None;
    };
    Some(WideStructure {
        offset: 0,
        width,
        little,
    })
}

/// Whether a scalar is spacing to the identity readers, by
/// [`spacing_char`]'s list: White_Space, controls and the
/// invisible marks. The wide decoders and the loose reader's
/// UTF-8 spacing answer from this one list, because a marked
/// U+2028 or U+200C in front of a document used to become `?`
/// where the UTF-8 spelling was spacing the line reader had
/// already trimmed.
pub(crate) fn spacing_scalar(scalar: u32) -> bool {
    char::from_u32(scalar).is_some_and(spacing_char)
}

/// One wide unit's value, and the scalar a surrogate pair spells.
/// Both wide decoders ask here, because judging UTF-16 one unit at
/// a time meant no astral spacing ever reached the predicate: a
/// marked Egyptian format character became two question marks
/// where its UTF-32 spelling was spacing.
pub(crate) fn wide_unit(unit: &[u8], width: usize, little: bool) -> u32 {
    let mut scalar = 0u32;
    for (i, b) in unit.iter().enumerate() {
        let shift = if little { i } else { width - 1 - i } * 8;
        scalar |= u32::from(*b) << shift;
    }
    scalar
}

pub(crate) fn surrogate_pair(high: u32, low: u32) -> Option<u32> {
    ((0xd800..0xdc00).contains(&high) && (0xdc00..0xe000).contains(&low))
        .then(|| 0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00))
}

fn decode_wide_structure(units: &[u8], wide: &WideStructure) -> Vec<u8> {
    let chunks: Vec<&[u8]> = units.chunks(wide.width).collect();
    let mut out = Vec::with_capacity(chunks.len());
    let mut at = 0;
    while at < chunks.len() {
        let unit = wide_unit(chunks[at], wide.width, wide.little);
        // A pair leaves one byte per unit, so a decoded line's
        // offsets still name units and a suffix still finds itself
        // in the line's one decoding. A growing prefix can cut a
        // pair in half; the lone half is a question mark at the
        // cut, which the growth margin reads past.
        if wide.width == 2 {
            if let Some(scalar) = chunks
                .get(at + 1)
                .filter(|next| next.len() == 2)
                .and_then(|next| surrogate_pair(unit, wide_unit(next, 2, wide.little)))
            {
                let byte = if spacing_scalar(scalar) { b' ' } else { b'?' };
                out.extend([byte, byte]);
                at += 2;
                continue;
            }
        }
        out.push(match unit {
            0..=0x7f => unit as u8,
            // Spacing stays spacing, so a mark or a
            // non-breaking space in front of a document
            // doesn't settle the question by accident.
            _ if spacing_scalar(unit) => b' ',
            _ => b'?',
        });
        at += 1;
    }
    out
}

fn json_structure_bytes(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    match wide_structure(bytes) {
        Some(wide) => decode_wide_structure(&bytes[wide.offset..], &wide).into(),
        // Ordinary bytes aren't copied: the line reader asks this of
        // every benign value on a line, and a copy of the remainder
        // each time would make a long line cost its square.
        None => bytes.into(),
    }
}

/// At most `limit` bytes of a wide spelling, decoded whole units
/// only, and whether that was all of it. Ordinary bytes answer
/// whole and uncopied, so only a wide reading ever grows.
fn json_structure_prefix(bytes: &[u8], limit: usize) -> (std::borrow::Cow<'_, [u8]>, bool) {
    let Some(wide) = wide_structure(bytes) else {
        return (bytes.into(), true);
    };
    let rest = &bytes[wide.offset..];
    if rest.len() <= limit {
        return (decode_wide_structure(rest, &wide).into(), true);
    }
    let take = limit / wide.width * wide.width;
    (decode_wide_structure(&rest[..take], &wide).into(), false)
}

/// The length of the spacing at the start of `rest`, in
/// [`spacing_char`]'s spellings: controls and ASCII spacing, a
/// byte-order mark, the Unicode spaces and invisible marks in
/// UTF-8, and the single byte a wide reading leaves behind.
fn spacing_len(rest: &[u8]) -> Option<usize> {
    // Controls stay out: a CJK unit's bytes are controls as
    // readily as `\x01` is, and spacing them away made unmarked
    // wide prose read as the document its marked spelling isn't.
    if rest
        .first()
        .is_some_and(|b| matches!(b, 0x09..=0x0d | 0x20 | 0xa0))
    {
        return Some(1);
    }
    if rest.starts_with(&[0xef, 0xbb, 0xbf]) || rest.starts_with(&[0xe3, 0x80, 0x80]) {
        return Some(3);
    }
    if rest.len() >= 3 && rest[0] >= 0xc2 {
        // Decode the one character and ask the shared predicate,
        // rather than keeping a second table of its UTF-8.
        if let Ok(text) = std::str::from_utf8(&rest[..rest.len().min(4)]) {
            if let Some(c) = text.chars().next().filter(|c| spacing_char(*c)) {
                return Some(c.len_utf8());
            }
            return None;
        }
        // The window may cut a later character, so try the
        // lengths a spacing character can take.
        for n in 2..=3 {
            if let Ok(text) = std::str::from_utf8(&rest[..n]) {
                if let Some(c) = text.chars().next().filter(|c| spacing_char(*c)) {
                    return Some(c.len_utf8());
                }
            }
        }
    } else if rest.len() == 2 && rest[0] >= 0xc2 {
        if let Ok(text) = std::str::from_utf8(rest) {
            if let Some(c) = text.chars().next().filter(|c| spacing_char(*c)) {
                return Some(c.len_utf8());
            }
        }
    }
    None
}

/// How a loose reading can stop. There is no "malformed" answer
/// any more, on purpose: the old reader had one for punctuation
/// where a separator belongs, and it refused `[2024-01-01] ERROR
/// …`, `[10:30] …`, `[1.2.3] …` and `[::1] …` as broken JSON,
/// which are as canonical an issue opener as the footnote was.
/// Punctuation inside a bracket isn't document furniture. Either
/// every token in the container fits the loose grammar below, or
/// some token in it is prose, and prose anywhere in the container
/// makes the whole thing prose however the tokens are ordered.
#[derive(Clone, Copy, PartialEq)]
enum LooseFail {
    /// The text ran out inside a container, a string or a comment.
    Incomplete,
    /// A bare word, an ellipsis, or punctuation prose makes.
    Prose,
}

/// What stands behind the first container. The old reading
/// answered one boolean here, and that was the whole of a
/// blocker's cause: comments alone and a second document both
/// answered yes, so `[] # no labels came back` became a whole
/// input of documents on the strength of its label.
#[derive(Clone, Copy, PartialEq)]
enum LooseRest {
    /// Prose stands somewhere in it, a heading's blank line
    /// included, exactly as the boolean used to decide.
    Prose,
    /// Nothing but spacing, or nothing but comments and spacing
    /// when the flag stands. A comment nobody closed counts here
    /// too, since nothing readable follows one.
    Comments(bool),
    /// At least one more document, a scalar included, with
    /// comments and spacing anywhere among them.
    Documents,
}

/// What one text's block comments share: where each opener's
/// comment ends, and, for the suffixes of one line, its wide
/// spelling decoded once. Suffixes of one line share an end and
/// nothing else, and without this every assignment inside a long
/// block searched for the same closer again, or decoded the wide
/// text as far as that closer again, which is the line's square
/// either way. A chain of comments that never balance is the same
/// square inside one reading, since each scan reads to the end to
/// learn that, so a reading with no line to share still carries
/// its own cache.
///
/// An answer belongs to the opener it was found for, never to a
/// search that started somewhere else. Borrowing an earlier
/// search's closer was sound only while a block ended at its first
/// closer; a nested block's matching closer isn't the inner
/// opener's, and lending it there would swallow the second
/// document the inner closer leaves standing, which is the
/// borrowed-closer bug in a new place. One scan therefore records
/// every opener it met — matched pairs as they close, and the
/// openers still standing at the end beside the first closer
/// behind each — and a scan that meets a known opener jumps a
/// matched comment whole or stops at an unmatched one, since
/// nothing standing in front of that opener can balance either.
/// Places are distances from the structure's end, which suffixes
/// of differing lengths and truncated wide prefixes all share. A
/// truncated prefix caches only matched pairs, because a comment
/// that hasn't balanced in a prefix may still balance behind it.
/// One marker's answers, by opener distance: whether the comment
/// balanced, its closer's distance where one stands, and the first
/// raw closer behind the opener. That last one is what an
/// unbalanced opener in front of a known comment falls back to,
/// so jumping the known comment whole can't lose it and make the
/// answer depend on which opener a scan met first.
type CloserSearches = std::collections::HashMap<
    &'static [u8],
    std::collections::HashMap<usize, (bool, Option<usize>, Option<usize>)>,
>;

#[derive(Default)]
struct BlockCache {
    /// By marker, each opener's own answer.
    closers: std::cell::RefCell<CloserSearches>,
    /// The line's wide spelling, decoded whole on the first wide
    /// suffix the reader meets.
    wide: std::cell::RefCell<Option<WideLine>>,
}

/// One wide line decoded once, with what a suffix needs to find
/// itself in it. The end of the original bytes is the proof of
/// identity while the line is alive, as it is for the whole life
/// of the cache: allocations don't overlap, so bytes ending
/// where these ended stand inside them, and a suffix in the same
/// width, endianness and unit alignment decodes to exactly the
/// tail of this decoding. Anything else keeps the growing-prefix
/// reading rather than borrowing a decoding it can't prove.
struct WideLine {
    end: usize,
    orig_len: usize,
    offset: usize,
    width: usize,
    little: bool,
    decoded: std::rc::Rc<Vec<u8>>,
}

impl BlockCache {
    /// The decoded line and where `bytes` stands in it, decoding
    /// the line whole the first time. Decoding whole costs the
    /// line's length once, which its index already paid; what it
    /// buys is every later suffix, including the assignments
    /// inside a long closed block, whose growing prefixes each
    /// decoded as far as the block's closer to read what followed
    /// it.
    fn wide_line(
        &self,
        bytes: &[u8],
        wide: &WideStructure,
        work: &mut usize,
    ) -> Option<(std::rc::Rc<Vec<u8>>, usize)> {
        let end = bytes.as_ptr() as usize + bytes.len();
        let mut slot = self.wide.borrow_mut();
        if slot.is_none() {
            let decoded = decode_wide_structure(&bytes[wide.offset..], wide);
            *work += decoded.len();
            *slot = Some(WideLine {
                end,
                orig_len: bytes.len(),
                offset: wide.offset,
                width: wide.width,
                little: wide.little,
                decoded: std::rc::Rc::new(decoded),
            });
        }
        let line = slot.as_ref()?;
        let start = line.orig_len.checked_sub(bytes.len())? + wide.offset;
        let units = start.checked_sub(line.offset)?;
        (line.end == end
            && line.width == wide.width
            && line.little == wide.little
            && units % line.width == 0
            && line.decoded.len() - units / line.width
                == (bytes.len() - wide.offset).div_ceil(wide.width))
        .then(|| (line.decoded.clone(), units / line.width))
    }
}

/// Where one block comment ends: whether its nesting balanced,
/// where the closer it ends at stands, and how many bytes the scan
/// actually examined, jumps over known comments aside.
struct BlockScan {
    matched: bool,
    closer: Option<usize>,
    examined: usize,
}

/// The block comment opening at `at`, in any marker, for every
/// reader of one.
///
/// `/* */` and `(* *)` nest, because Rust and OCaml write them
/// that way and a reader that stopped at the first closer read the
/// leftover `*)` as prose, which sheltered the document behind a
/// perfectly ordinary nested comment. HTML comments don't nest in
/// HTML, so `<!-- -->` still ends at its first closer. An OCaml
/// string or quoted string inside `(* *)` is a string, as it is to
/// OCaml, while a quote inside `/* */` decides nothing, as in C
/// and Rust.
///
/// A block whose nesting never balances ends at its first closer
/// instead of running to the end of the text. The text behind an
/// unclosed nested comment is exactly what a guard shouldn't wave
/// past, and the first closer is where C would have ended it
/// anyway; a block with no closer at all stays unclosed. That
/// answer needs the whole text, so a truncated wide prefix treats
/// an unbalanced block as unread and grows, rather than settling
/// for a closer the bytes behind the cut might have matched.
fn scan_block_comment(
    bytes: &[u8],
    at: usize,
    opening: &[u8],
    closing: &[u8],
    cache: Option<(&BlockCache, usize)>,
    complete: bool,
) -> BlockScan {
    let key: &'static [u8] = match opening {
        b"/*" => b"/*",
        b"(*" => b"(*",
        _ => b"<!--",
    };
    let known = |pos: usize| -> Option<(bool, Option<usize>, Option<usize>)> {
        let (cache, full_len) = cache?;
        let (matched, closer, first_raw) = cache
            .closers
            .borrow()
            .get(key)
            .and_then(|answers| answers.get(&full_len.checked_sub(pos)?))
            .copied()?;
        Some((
            matched,
            closer.and_then(|distance| full_len.checked_sub(distance)),
            first_raw.and_then(|distance| full_len.checked_sub(distance)),
        ))
    };
    let store = |pos: usize, matched: bool, closer: Option<usize>, first_raw: Option<usize>| {
        let Some((cache, full_len)) = cache else {
            return;
        };
        if !(complete || matched) {
            return;
        }
        let Some(distance) = full_len.checked_sub(pos) else {
            return;
        };
        cache.closers.borrow_mut().entry(key).or_default().insert(
            distance,
            (
                matched,
                closer.and_then(|closer| full_len.checked_sub(closer)),
                first_raw.and_then(|closer| full_len.checked_sub(closer)),
            ),
        );
    };
    if let Some((matched, closer, _)) = known(at) {
        return BlockScan {
            matched,
            closer,
            examined: 0,
        };
    }
    let mut examined = opening.len();
    if opening == b"<!--" {
        // The first closer ends every opener in front of it, so
        // one scan answers for all of them.
        let mut openers = vec![at];
        let mut i = at + opening.len();
        while i < bytes.len() {
            if bytes[i..].starts_with(closing) {
                examined += closing.len();
                for opener in openers {
                    store(opener, true, Some(i), Some(i));
                }
                return BlockScan {
                    matched: true,
                    closer: Some(i),
                    examined,
                };
            }
            if bytes[i..].starts_with(opening) {
                if let Some((matched, closer, first_raw)) = known(i) {
                    // No closer stood between the two openers, so
                    // the known answer is this opener's too.
                    for opener in openers {
                        store(opener, matched, closer, first_raw);
                    }
                    return BlockScan {
                        matched,
                        closer,
                        examined,
                    };
                }
                openers.push(i);
                i += opening.len();
                examined += opening.len();
            } else {
                i += 1;
                examined += 1;
            }
        }
        for opener in openers {
            store(opener, false, None, None);
        }
        return BlockScan {
            matched: false,
            closer: None,
            examined,
        };
    }
    enum InString {
        Double(bool),
        Quoted(Vec<u8>),
    }
    // Each opener beside how many raw closers stood in front of
    // it, so the first one behind it is a lookup rather than a
    // search of the closers a deep scan collected.
    let mut stack = vec![(at, 0)];
    let mut raw_closers: Vec<usize> = Vec::new();
    let mut string: Option<InString> = None;
    let mut i = at + opening.len();
    'scan: while i < bytes.len() {
        if let Some(state) = &mut string {
            // A closer inside a string still counts as the first
            // closer an unbalanced block can fall back to, which
            // is what keeps a quote inside a character literal
            // from sheltering the rest of the text.
            if bytes[i..].starts_with(closing) {
                raw_closers.push(i);
            }
            examined += 1;
            match state {
                InString::Double(escaped) => {
                    if *escaped {
                        *escaped = false;
                    } else if bytes[i] == b'\\' {
                        *escaped = true;
                    } else if bytes[i] == b'"' {
                        string = None;
                    }
                    i += 1;
                }
                InString::Quoted(terminator) => {
                    if bytes[i..].starts_with(terminator) {
                        examined += terminator.len() - 1;
                        i += terminator.len();
                        string = None;
                    } else {
                        i += 1;
                    }
                }
            }
            continue;
        }
        if bytes[i..].starts_with(opening) {
            if let Some((matched, closer, first_raw)) = known(i) {
                examined += opening.len();
                // The known comment's first raw closer stands for
                // every closer inside it: an unbalanced opener in
                // front of it falls back to that one, never to a
                // later one, and a fresh scan would have met it
                // in exactly this place.
                if let Some(raw) = first_raw {
                    raw_closers.push(raw);
                }
                match (matched, closer) {
                    (true, Some(closer)) => {
                        i = closer + closing.len();
                        continue;
                    }
                    _ => break 'scan,
                }
            }
            stack.push((i, raw_closers.len()));
            i += opening.len();
            examined += opening.len();
        } else if bytes[i..].starts_with(closing) {
            raw_closers.push(i);
            examined += closing.len();
            let (opener, raw_at) = stack.pop().unwrap_or((at, 0));
            store(opener, true, Some(i), raw_closers.get(raw_at).copied());
            i += closing.len();
            if stack.is_empty() {
                return BlockScan {
                    matched: true,
                    closer: Some(i - closing.len()),
                    examined,
                };
            }
        } else if opening == b"(*" && bytes[i] == b'"' {
            string = Some(InString::Double(false));
            i += 1;
            examined += 1;
        } else if opening == b"(*" && bytes[i] == b'{' {
            // An OCaml quoted string, `{id|…|id}` with the name
            // allowed to stand empty. Anything else opening with
            // a brace is ordinary comment text.
            let name_start = i + 1;
            let mut name_end = name_start;
            while bytes
                .get(name_end)
                .is_some_and(|b| b.is_ascii_lowercase() || *b == b'_')
            {
                name_end += 1;
            }
            if bytes.get(name_end) == Some(&b'|') {
                let mut terminator = vec![b'|'];
                terminator.extend_from_slice(&bytes[name_start..name_end]);
                terminator.push(b'}');
                examined += name_end + 1 - i;
                i = name_end + 1;
                string = Some(InString::Quoted(terminator));
            } else {
                i += 1;
                examined += 1;
            }
        } else {
            i += 1;
            examined += 1;
        }
    }
    let mut answer = None;
    for (opener, raw_at) in stack {
        let closer = raw_closers.get(raw_at).copied();
        store(opener, false, closer, closer);
        if opener == at {
            answer = closer;
        }
    }
    BlockScan {
        matched: false,
        closer: answer,
        examined,
    }
}

/// One loose reading, moving only forwards through the bytes, so
/// the work it does is the distance it travelled, less what it
/// jumped over without examining.
struct Loose<'a> {
    b: &'a [u8],
    i: usize,
    /// A double-quoted key with its separator, somewhere inside.
    double_quoted_key: bool,
    /// A `//` or `/* … */` comment inside the container.
    comment_inside: bool,
    /// A comma with the close behind it.
    trailing_comma: bool,
    /// Two items with nothing but spacing (or a quote) between them.
    missing_comma: bool,
    /// A quoted key with its separator or its value missing.
    missing_piece: bool,
    /// A mapping value that's a quoted variable reference whole —
    /// `"${{ secrets.GITHUB_TOKEN }}"`, `'$TOKEN'`, `"Bearer
    /// ${TOKEN}"` — somewhere inside. A reference isn't furniture;
    /// it's the opposite signal, because a loose mapping holding
    /// one is the config somebody templated rather than a JSON5
    /// document, as [`looks_like_json`] explains.
    reference_value: bool,
    /// The caller holds one line, so a line comment runs to the
    /// end of the bytes and searching for its newline would read
    /// the remainder behind every assignment in the comment.
    one_line: bool,
    /// A line comment took the reading to the end, which settles
    /// a truncated wide prefix as readily as a whole line.
    settled_by_comment: bool,
    /// The line's block closers, where the caller reads suffixes
    /// of one line and can share them.
    blocks: Option<&'a BlockCache>,
    /// This reading's own closers, where no line shares them: a
    /// chain of unbalanced comments shouldn't read to the end
    /// once per comment just because the caller held one text.
    own_blocks: BlockCache,
    /// Bytes the block scans examined, including the text behind
    /// a first closer that an unbalanced block fell back to.
    comment_work: usize,
    /// The structure's whole length, which a truncated wide
    /// prefix doesn't reach.
    full_len: usize,
    truncated: bool,
    /// Bytes the cursor jumped over without examining them: a
    /// line comment on a known line, and a block whose closer an
    /// earlier search already found. The distance travelled
    /// isn't the work where the line's cache did the travelling,
    /// and counting it made a linear reading cost its square in
    /// the counter alone.
    jumped: usize,
}

impl<'a> Loose<'a> {
    fn new(b: &'a [u8]) -> Loose<'a> {
        Loose {
            b,
            i: 0,
            double_quoted_key: false,
            comment_inside: false,
            trailing_comma: false,
            missing_comma: false,
            missing_piece: false,
            reference_value: false,
            one_line: false,
            settled_by_comment: false,
            blocks: None,
            own_blocks: BlockCache::default(),
            comment_work: 0,
            full_len: b.len(),
            truncated: false,
            jumped: 0,
        }
    }

    fn one_line(b: &'a [u8]) -> Loose<'a> {
        Loose {
            one_line: true,
            ..Loose::new(b)
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    /// Whether real document furniture stood inside the container.
    /// This is the whole list, and a key counts here only when it's
    /// double-quoted: `{'a': 1} is the dict it printed`, `{a: 1} is
    /// the object in the console`, `{count: 2} was in the config`
    /// and `{3:2} aspect ratio` are things people write in a
    /// sentence, while `{"a":1} is what came back` keeps paying the
    /// stated price. Numbers, single quotes, hex and `NaN` aren't
    /// furniture on their own either.
    fn furniture(&self) -> bool {
        self.double_quoted_key
            || self.comment_inside
            || self.trailing_comma
            || self.missing_comma
            || self.missing_piece
    }

    /// Spacing in every spelling the readers know, saying whether
    /// any stood here. The list is [`spacing_char`]'s, so a line
    /// separator, a zero-width joiner or a soft hyphen
    /// in front of a container answers the way the line reader's
    /// trimming already did, instead of sheltering a number
    /// behind spacing nobody could see.
    fn spacing(&mut self) -> bool {
        let start = self.i;
        while let Some(n) = spacing_len(&self.b[self.i..]) {
            self.i += n;
        }
        self.i > start
    }

    fn line_comment(&mut self) {
        // A line comment ends at its newline or carriage return,
        // here as in the shared boundary and the walk's interior.
        if self.one_line {
            self.settled_by_comment = true;
            self.jumped += self.b.len() - self.i;
            self.i = self.b.len();
            return;
        }
        self.i += self.b[self.i..]
            .iter()
            .position(|b| matches!(b, b'\n' | b'\r'))
            .unwrap_or(self.b.len() - self.i);
    }

    /// A block comment at the cursor, in any marker, nesting as
    /// [`scan_block_comment`] reads it. The cursor's travel over
    /// the comment isn't work here, because the scan's own examined
    /// bytes are: a known opener costs nothing, and an unbalanced
    /// block costs the text behind the closer it fell back to.
    fn block_comment(&mut self, opening: &[u8], closing: &[u8]) -> Result<(), LooseFail> {
        let start = self.i;
        let cache = self.blocks.unwrap_or(&self.own_blocks);
        let scan = scan_block_comment(
            self.b,
            start,
            opening,
            closing,
            Some((cache, self.full_len)),
            !self.truncated,
        );
        self.comment_work += scan.examined;
        // A prefix can't say whether an unbalanced block balances
        // behind the cut, and a closer past the cut isn't in these
        // bytes either, so both readings grow the prefix.
        if self.truncated
            && (!scan.matched
                || scan
                    .closer
                    .is_some_and(|at| at + closing.len() > self.b.len()))
        {
            self.jumped += self.b.len() - start;
            self.i = self.b.len();
            return Err(LooseFail::Incomplete);
        }
        match scan.closer {
            Some(at) if at + closing.len() <= self.b.len() => {
                self.jumped += at + closing.len() - start;
                self.i = at + closing.len();
                Ok(())
            }
            _ => {
                self.settled_by_comment = true;
                self.jumped += self.b.len() - start;
                self.i = self.b.len();
                Err(LooseFail::Incomplete)
            }
        }
    }

    /// Spacing and the comments a document can hold inside itself,
    /// saying whether anything stood here. A `#` isn't one of
    /// them, because `[#123] fixed it` opens far too many issues.
    fn skip_inside(&mut self) -> Result<bool, LooseFail> {
        let start = self.i;
        loop {
            self.spacing();
            if self.b[self.i..].starts_with(b"//") {
                self.comment_inside = true;
                self.line_comment();
            } else if self.b[self.i..].starts_with(b"/*") {
                self.comment_inside = true;
                self.block_comment(b"/*", b"*/")?;
            } else {
                return Ok(self.i > start);
            }
        }
    }

    /// Spacing and comments in front of (or between) documents.
    ///
    /// The markers are the shared boundary's whole list — `//`,
    /// `#`, `;`, `%`, `--` tight or document-marked, and the
    /// `/* */`, `<!-- -->` and `(* *)` blocks — because this
    /// reader gives the number walk its opening position, and a
    /// list of its own is what sheltered `[1e999]` behind a `%`
    /// note, a `(* *)` block, `---`, a tight `--note` and a
    /// carriage return, with furniture and a second document
    /// hiding behind the same markers. Inside a container only
    /// `//` and `/* */` comment, which [`Self::skip_inside`] still
    /// says: the boundary's state (an address, a program's flag,
    /// a marker glued to a word) has nothing to decide in front
    /// of a document, where spacing or the start is all that can
    /// stand before the marker. A `#` line or an HTML comment
    /// with a blank line behind it stops the skip, though, because
    /// that's a Markdown heading or an issue template's
    /// instructions with a snippet under it rather than a comment
    /// on the document, and clean JSON under a heading is an
    /// ordinary issue. The other markers keep no heading bargain,
    /// a blank line behind one included, exactly as `//` never
    /// had one. The escapes in such a snippet still answer to the
    /// content guard wherever they stand. The answer says whether
    /// a comment stood here, since a comment outside a plain
    /// container and mere spacing around one don't mean the same
    /// thing any more.
    fn skip_prefix(&mut self) -> Result<bool, LooseFail> {
        let blank_line_ahead = |bytes: &[u8]| {
            // Whole line endings, so CRLF counts once and two
            // carriage returns are a blank line the way two
            // newlines are.
            let mut endings = 0;
            let mut i = 0;
            while i < bytes.len() {
                match bytes[i] {
                    b'\r' => {
                        endings += 1;
                        i += if bytes.get(i + 1) == Some(&b'\n') {
                            2
                        } else {
                            1
                        };
                    }
                    b'\n' => {
                        endings += 1;
                        i += 1;
                    }
                    b' ' | 0x09 | 0x0b | 0x0c => i += 1,
                    _ => return false,
                }
                if endings >= 2 {
                    return true;
                }
            }
            false
        };
        let mut comment = false;
        loop {
            self.spacing();
            let rest = &self.b[self.i..];
            if rest.starts_with(b"//")
                || rest.starts_with(b";")
                || rest.starts_with(b"%")
                || rest.starts_with(b"--")
            {
                comment = true;
                self.line_comment();
            } else if rest.starts_with(b"#") {
                comment = true;
                self.line_comment();
                if blank_line_ahead(&self.b[self.i..]) {
                    return Ok(comment);
                }
            } else if rest.starts_with(b"/*") {
                comment = true;
                self.block_comment(b"/*", b"*/")?;
            } else if rest.starts_with(b"(*") {
                comment = true;
                self.block_comment(b"(*", b"*)")?;
            } else if rest.starts_with(b"<!--") {
                comment = true;
                self.block_comment(b"<!--", b"-->")?;
                if blank_line_ahead(&self.b[self.i..]) {
                    return Ok(comment);
                }
            } else {
                return Ok(comment);
            }
        }
    }

    fn string(&mut self) -> Result<u8, LooseFail> {
        let quote = self.peek().unwrap_or(b'"');
        self.i += 1;
        while let Some(b) = self.peek() {
            match b {
                b'\\' => self.i += 2,
                b'\n' | b'\r' if quote != b'`' => return Err(LooseFail::Prose),
                b if b == quote => {
                    self.i += 1;
                    return Ok(quote);
                }
                _ => self.i += 1,
            }
        }
        // An unterminated single quote or backtick is an apostrophe
        // or a code span (`{'tis the season}`), wherever it stands;
        // only a double-quoted string running out of text is a
        // document nobody finished.
        if quote == b'"' {
            Err(LooseFail::Incomplete)
        } else {
            Err(LooseFail::Prose)
        }
    }

    fn ident(&mut self) -> Option<&[u8]> {
        let start = self.i;
        if !self
            .peek()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$'))
        {
            return None;
        }
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
        {
            self.i += 1;
        }
        Some(&self.b[start..self.i])
    }

    fn number(&mut self) -> Result<(), LooseFail> {
        let start = self.i;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.i += 1;
        }
        if self.b[self.i..].starts_with(b"Infinity") {
            self.i += 8;
            return Ok(());
        }
        if self.b[self.i..].starts_with(b"NaN") {
            self.i += 3;
            return Ok(());
        }
        // The walk's own scan, so a hex float or an underscored
        // literal is a number to the shape reader exactly where
        // the walk judges one. Only one dot belongs to a number
        // there, which leaves `[1.2.3]` and `[192.168.1.1]` with
        // punctuation behind theirs rather than a second value.
        match number_scan(self.b, start) {
            Some(scan) => {
                self.i = scan.end;
                Ok(())
            }
            None => Err(LooseFail::Prose),
        }
    }

    /// One value that isn't a container.
    fn scalar(&mut self) -> Result<(), LooseFail> {
        match self.peek() {
            None => Err(LooseFail::Incomplete),
            Some(b'"' | b'\'' | b'`') => self.string().map(|_| ()),
            Some(b'-' | b'+' | b'.' | b'0'..=b'9') => self.number(),
            Some(b) if b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') => {
                match self.ident() {
                    Some(b"true" | b"false" | b"null" | b"NaN" | b"Infinity" | b"undefined") => {
                        Ok(())
                    }
                    // A bare word is prose, or a YAML flow value.
                    _ => Err(LooseFail::Prose),
                }
            }
            Some(_) => Err(LooseFail::Prose),
        }
    }

    fn value(&mut self, depth: usize) -> Result<(), LooseFail> {
        self.skip_inside()?;
        if depth > 100 {
            return Err(LooseFail::Incomplete);
        }
        match self.peek() {
            None => Err(LooseFail::Incomplete),
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            _ => self.scalar(),
        }
    }

    /// What follows one entry or element: a comma, the close, a
    /// missing comma, or the end. A missing comma needs spacing in
    /// front of the next plain value, or a quote or a bracket
    /// opening it, because `[3-1]`, `[1+2]`, `[1.2.3]` and
    /// `[2024-01-01]` all hold a second number-shaped run tight
    /// against the first and none of them is a document somebody
    /// got wrong. Everything else standing there — a bare word, a
    /// semicolon, a percent, a slash, a colon — is prose.
    fn after_item(&mut self, close: u8, object: bool) -> Result<Option<bool>, LooseFail> {
        let separated = self.skip_inside()?;
        match self.peek() {
            None => Err(LooseFail::Incomplete),
            Some(b',') => {
                self.i += 1;
                Ok(Some(true))
            }
            Some(b) if b == close => {
                self.i += 1;
                Ok(None)
            }
            Some(b) => {
                let quoted = matches!(b, b'"' | b'\'' | b'`');
                let starts = if object {
                    quoted || key_byte(b)
                } else {
                    quoted
                        || matches!(b, b'{' | b'[' | b'-' | b'+' | b'.' | b'0'..=b'9')
                        || b.is_ascii_alphabetic()
                        || matches!(b, b'_' | b'$')
                };
                let adjacent = quoted || (!object && matches!(b, b'{' | b'['));
                if starts && (separated || adjacent) {
                    self.missing_comma = true;
                    Ok(Some(false))
                } else {
                    Err(LooseFail::Prose)
                }
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<(), LooseFail> {
        self.i += 1;
        let mut pending_comma = false;
        loop {
            self.skip_inside()?;
            match self.peek() {
                None => return Err(LooseFail::Incomplete),
                Some(b'}') => {
                    self.trailing_comma |= pending_comma;
                    self.i += 1;
                    return Ok(());
                }
                // `{,}` and a doubled comma are punctuation, and
                // punctuation isn't furniture.
                Some(b',') => return Err(LooseFail::Prose),
                _ => {}
            }
            let quoted = if matches!(self.peek(), Some(b'"' | b'\'' | b'`')) {
                Some(self.string()?)
            } else {
                // One key run, however it's joined: `count`,
                // `data-x`, `my.key`, `a/b`, `@type`, `a@b.com`,
                // `2024-01-01`, `3`, and any non-ASCII spelling.
                // Splitting it at the hyphen used to stop the
                // reading before the colon, so `{data-x: "…"}`
                // wasn't a mapping to this reader at all.
                let start = self.i;
                while self.peek().is_some_and(key_byte) {
                    self.i += 1;
                }
                if self.i == start
                    || !self.b[start..self.i]
                        .iter()
                        .any(|b| b.is_ascii_alphanumeric() || *b >= 0x80)
                {
                    return Err(LooseFail::Prose);
                }
                None
            };
            self.skip_inside()?;
            let separator = match self.peek() {
                Some(b':') => {
                    self.i += 1;
                    true
                }
                Some(b'=') => {
                    self.i += 1;
                    if self.peek() == Some(b'>') {
                        self.i += 1;
                    }
                    true
                }
                None => return Err(LooseFail::Incomplete),
                Some(_) => false,
            };
            if !separator {
                // `{"a" 1}` lost its colon; `{viewer {login}}`,
                // `{owner}/{repo}` and a set such as `{"a", "b"}`
                // never had one.
                if quoted.is_some()
                    && self.peek().is_some_and(|b| {
                        matches!(
                            b,
                            b'{' | b'[' | b'"' | b'\'' | b'`' | b'-' | b'+' | b'.' | b'0'..=b'9'
                        ) || b.is_ascii_alphabetic()
                    })
                {
                    self.missing_piece = true;
                    self.value(depth)?;
                } else {
                    return Err(LooseFail::Prose);
                }
            } else {
                self.double_quoted_key |= quoted == Some(b'"');
                self.skip_inside()?;
                match self.peek() {
                    None => return Err(LooseFail::Incomplete),
                    // A double-quoted key with nothing behind it
                    // is a document somebody got wrong, while
                    // `{a:}` is a YAML null and reads as config.
                    Some(b'}' | b',') if quoted == Some(b'"') => {
                        self.missing_piece = true;
                    }
                    Some(b'}' | b',') => return Err(LooseFail::Prose),
                    // A bare word or an ellipsis behind the
                    // separator makes the mapping prose or config,
                    // wherever in the mapping it stands. The old
                    // reader returned at the first bare word only
                    // when no JSON value had come before it, so
                    // order decided whether a mapping counted at
                    // all; the content guard inspects the strings
                    // in either order now, and this reader doesn't
                    // have to claim the mapping to get that done.
                    _ => {
                        let start = self.i;
                        self.value(depth)?;
                        if matches!(self.b.get(start), Some(b'"' | b'\''))
                            && quoted_reference(&self.b[start..self.i])
                        {
                            self.reference_value = true;
                        }
                    }
                }
            }
            match self.after_item(b'}', true)? {
                None => return Ok(()),
                Some(comma) => pending_comma = comma,
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<(), LooseFail> {
        self.i += 1;
        let mut pending_comma = false;
        loop {
            self.skip_inside()?;
            match self.peek() {
                None => return Err(LooseFail::Incomplete),
                Some(b']') => {
                    self.trailing_comma |= pending_comma;
                    self.i += 1;
                    return Ok(());
                }
                Some(b',') => return Err(LooseFail::Prose),
                _ => {}
            }
            self.value(depth)?;
            match self.after_item(b']', false)? {
                None => return Ok(()),
                Some(comma) => pending_comma = comma,
            }
        }
    }

    /// What everything from here to the end is: prose, comments
    /// and spacing alone, or more documents, NDJSON and a second
    /// document of any shape included, a scalar beside them.
    /// Prose anywhere in it answers prose, which is what keeps
    /// `[1] [2] both papers agree` and `[1] 2 things went wrong`
    /// sentences while `[1]\n[2]\n` and `[1]\n2\n` stay the
    /// NDJSON they are. Comments alone answer for themselves
    /// instead of borrowing the documents answer, because a
    /// comment behind a plain container is a label on it rather
    /// than a second document.
    fn rest(&mut self) -> LooseRest {
        let mut documents = false;
        let mut comment = false;
        loop {
            match self.skip_prefix() {
                Ok(saw) => comment |= saw,
                Err(_) => {
                    // A comment nobody closed: nothing readable
                    // follows it, whether or not a document came
                    // before it.
                    return if documents {
                        LooseRest::Documents
                    } else {
                        LooseRest::Comments(true)
                    };
                }
            }
            match self.peek() {
                None => {
                    return if documents {
                        LooseRest::Documents
                    } else {
                        LooseRest::Comments(comment)
                    }
                }
                Some(b'{' | b'[') => match self.value(0) {
                    Ok(()) => documents = true,
                    Err(LooseFail::Incomplete) => return LooseRest::Documents,
                    Err(LooseFail::Prose) => return LooseRest::Prose,
                },
                Some(_) => {
                    if self.scalar().is_err() {
                        return LooseRest::Prose;
                    }
                    documents = true;
                    // A scalar has to end where a document can end,
                    // or `2024-01-01` behind a container would read
                    // as three numbers.
                    match self.peek() {
                        None => return LooseRest::Documents,
                        Some(b)
                            if matches!(b, b'{' | b'[' | b'#' | b';' | b'%')
                                || spacing_len(&self.b[self.i..]).is_some()
                                || [b"//".as_slice(), b"/*", b"<!--", b"(*", b"--"]
                                    .iter()
                                    .any(|marker| self.b[self.i..].starts_with(marker)) => {}
                        Some(_) => return LooseRest::Prose,
                    }
                }
            }
        }
    }
}

/// Whether a quoted run holds a variable reference and nothing
/// else, an authentication scheme standing in front of one
/// aside. The reference reader is the credential check's own, so
/// the two can't disagree about what a reference is: a literal
/// default (`${TOKEN:-hunter}`), a command substitution, a
/// shaped word inside the braces (`{{ FAKE-SYNTH-123456 }}`) and
/// material concatenated beside a reference aren't references
/// here either. Only a double- or single-quoted value counts,
/// because those are the quotes YAML and the config formats
/// write a flow value with.
fn quoted_reference(bytes: &[u8]) -> bool {
    let Some(inner) = bytes
        .strip_prefix(b"\"")
        .and_then(|b| b.strip_suffix(b"\""))
        .or_else(|| bytes.strip_prefix(b"'").and_then(|b| b.strip_suffix(b"'")))
    else {
        return false;
    };
    let Ok(inner) = std::str::from_utf8(inner) else {
        return false;
    };
    let inner = trim_spacing(inner);
    let reference = |s: &str| variable_reference_len(s).is_some_and(|n| n >= s.len());
    reference(inner) || scheme_opening(inner).is_some_and(|after| reference(trim_spacing(after)))
}

/// One byte a mapping key can hold unquoted.
fn key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(b, b'_' | b'$' | b'-' | b'.' | b'/' | b'@' | b'+')
        || b >= 0x80
}

/// Whether bytes hold a JSON object or array, or something that was
/// plainly meant to be one, whatever follows it.
///
/// One character of furniture behind the bracket isn't enough in
/// either direction. It refused `[1] First, we tried the cache…`,
/// `[true story]…`, `{} is what the API returned` and `[ ] unchecked
/// item` on the most ordinary call there is, while a comment or an
/// unquoted key behind the brace wasn't furniture at all, so
/// `{/*c*/"body":"…"}` ran beside the same body without the comment.
/// So this reads a loose document instead — comments before and
/// inside it, unquoted and single-quoted keys, single-quoted and
/// template strings, trailing commas, `NaN`, `Infinity`, hex and
/// signed numbers, `=` or `=>` where a colon belongs — and asks what
/// the reading found.
///
/// The reading now answers prose for any token the loose grammar
/// can't hold, wherever that token stands, because the previous
/// version of it called punctuation malformed and let furniture
/// seen earlier outvote a bare word seen later. A log date, a time, a
/// version, an address, a percent, a fraction, `[#123]`, `[?]`,
/// `{"key": ...} is the shape we send` and a bare-word flow mapping
/// in either order all stay the prose or config they are.
///
/// What counts as a document turns on furniture and on where the
/// container ends. A whole input that's one loose container, more
/// documents beside it, or text that runs out in the middle of
/// one, is a document however plain its contents are, so `[NaN]`,
/// `[1,2,]`, `{count: 2}`, `{data-x: 1}`, NDJSON and `[1` count.
/// Real furniture — a double-quoted key with its separator, a
/// comment inside, a trailing or missing comma, a quoted key with
/// a piece missing — counts wherever the text goes afterward, so
/// `{"a":1} is what came back` and `[{"a":1}] is what came back`
/// refuse; that's the stated price for catching trailing junk,
/// and it's the only price prose pays here. A complete container
/// with none of that, closing into prose, is prose: a footnote, a
/// year, a checkbox, `["quoted"] and then…`, `{'a': 1} is the dict
/// it printed`, `{3:2} aspect ratio`.
///
/// A comment outside the container isn't a document beside it,
/// which the boolean this reading used to answer couldn't say:
/// `[] # no labels came back`, `{} # empty result from the API`
/// and `# Title\n[1]` refused on every route for the label
/// somebody put on a pasted result, while adding a sentence after
/// the comment made the same body run. One complete container
/// with no furniture, with only comments around it in any
/// marker, therefore isn't
/// claimed here, and a loose one isn't claimed either: a label
/// says no more about `{'a': 1}`, `['bug','ui']`, `{3:2}` or
/// `[NaN]` than the sentence the same containers already closed
/// into, so `# the dict it printed` costs what `is the dict it
/// printed` doesn't. Furniture still refuses wherever the text
/// goes afterward, a second container or scalar beside the
/// comment is still NDJSON, and a container nobody labelled or
/// closed is still a document however loose it is. The strict
/// parse only decides whether there's a parsed container to
/// hand back, since nobody can hand back one that didn't parse;
/// the number walk and the escape and line readers still answer
/// for what a loose one plainly holds, exactly as they do behind
/// a prose tail. The
/// readers can still ask for the parsed container through
/// [`plain_container`] — closing into prose included, since a
/// stringified level shouldn't depend on what follows it — so its
/// strings answer the way they would alone.
///
/// A quoted variable reference as a mapping value says config in
/// the same spirit. `with: {token: "${{ secrets.GITHUB_TOKEN }}",
/// fetch-depth: 0}` is canonical workflow YAML, and claiming it
/// as loose JSON meant the config reading never saw a mapping the
/// bare-word spelling had already freed; a loose container with
/// no furniture and a reference standing whole as a value isn't
/// claimed, whether it's the whole input or only comments stand
/// around it. That's the one loose price that moves. A clean
/// numeric or quoted flow mapping without a reference (`{count:
/// 2}`, `{name: "build", count: 2}`), a reference beside real
/// furniture (a quoted key, a trailing comma), and a second
/// document behind a reference mapping all keep refusing, and the
/// credential reader judges the config it gets, so a shaped
/// literal in the same quoted flow still refuses there.
///
/// A prose answer here doesn't mean nobody inspected the body. The
/// content guard decodes the escapes in a source wherever they
/// stand and judges the numbers in an opening container, so an
/// escaped run behind a trailing word refuses for what it is rather
/// than needing this reader to claim the container around it.
///
/// The question is asked on bytes, because a mark, a UTF-16 or
/// UTF-32 spelling with or without one, and invalid UTF-8 beside
/// the token are exactly the cases a text reading turns into clean
/// prose. Depth and out-of-range numbers still look like JSON here,
/// which is the point: [`uninspectable_json`] decides what an
/// unparseable one means. The reading moves only forwards and never
/// copies ordinary bytes, and it no longer asks serde first, since
/// a valid document fits the loose grammar by construction and the
/// parse attempt walked the remainder behind every assignment on a
/// long line.
pub(crate) fn looks_like_json(bytes: &[u8]) -> bool {
    looks_like_json_work(bytes, &mut 0)
}

/// The one plain container the bytes open with, parsed, when
/// comments or prose stand around it rather than a document's
/// furniture. The content guard walks its strings the way it
/// walks a document's, because a comment or a trailing sentence
/// shouldn't shelter a stringified payload the same container
/// would answer for alone.
pub(crate) fn plain_container(bytes: &[u8]) -> Option<Json> {
    match shape_work(bytes, &mut 0) {
        Shape::Plain(json) => Some(json),
        Shape::Document | Shape::Prose => None,
    }
}

/// Whether that container carries a credential. The assignment
/// reader can't answer this on its own, since an escaped key
/// inside a string (`["{\"token\":\"…\"}"] # a note`) leaves it
/// no key to find, and freeing the comment shouldn't shelter the
/// stringified level with it. Callers still run their own text
/// reading afterwards, because the comment itself can carry what
/// the container doesn't.
fn plain_container_credential(bytes: &[u8]) -> bool {
    plain_container(bytes).is_some_and(|json| json_credential(&json))
}

/// The line reader's shape questions, where the caller knows no
/// newline stands in the bytes. A comment label on a container
/// therefore settles the reading where it opens, instead of
/// every assignment inside the comment reading the comment's
/// remainder to learn the same thing.
fn looks_like_json_line(bytes: &[u8], blocks: Option<&BlockCache>) -> bool {
    matches!(
        shape_work_line(bytes, &mut 0, true, blocks),
        Shape::Document
    )
}

fn plain_container_line_credential(bytes: &[u8], blocks: Option<&BlockCache>) -> bool {
    match shape_work_line(bytes, &mut 0, true, blocks) {
        Shape::Plain(json) => json_credential(&json),
        Shape::Document | Shape::Prose => false,
    }
}

/// Whether a strict container a line opens with — comments in
/// front of it aside, and a second container behind the first
/// included — carries a credential in its strings. A line reader
/// can't answer this from its assignments, because an escaped
/// key inside a string leaves it no key to find, and the shape
/// of the whole text can't either: a fence, a heading or a
/// paragraph in front of `["{\"token\":\"…\"}"]` made the
/// container nobody's value, where the same container behind
/// `Log:` or standing as the whole input refused. Only a
/// container that parses answers here, so a fenced `{"a":1,}`
/// keeps running for its shape and a loose container's strings
/// keep the reading they had.
fn opening_containers_credential(bytes: &[u8]) -> bool {
    let structure = json_structure_bytes(bytes);
    let mut loose = Loose::one_line(&structure);
    loop {
        if loose.skip_prefix().is_err() || !matches!(loose.peek(), Some(b'{' | b'[')) {
            return false;
        }
        let start = loose.i;
        if loose.value(0).is_err() {
            return false;
        }
        if Json::parse(&structure[start..loose.i]).is_some_and(|json| json_credential(&json)) {
            return true;
        }
    }
}

/// One Markdown line with its blockquote and list furniture off,
/// saying how deep the quote stood and where a list's content
/// begins. A quoted or listed example is still an example, and
/// a reader that only saw a fence at the very start of a line is
/// what kept the api price on both spellings.
fn markdown_content(line: &str) -> (&str, usize, Option<usize>) {
    // A pasted margin can be any spacing but a tab, which is an
    // indented block's own furniture.
    fn margin(line: &str) -> (usize, usize) {
        let mut chars = 0;
        let mut bytes = 0;
        for c in line.chars() {
            if spacing_char(c) && c != '\t' && !matches!(c, '\n' | '\r') {
                chars += 1;
                bytes += c.len_utf8();
            } else {
                break;
            }
        }
        (chars, bytes)
    }
    let mut rest = line;
    let mut quote = 0;
    loop {
        let (chars, bytes) = margin(rest);
        if chars <= 3 && rest[bytes..].starts_with('>') {
            quote += 1;
            rest = &rest[bytes + 1..];
            if rest.starts_with(' ') {
                rest = &rest[1..];
            }
        } else {
            break;
        }
    }
    let mut indent = None;
    loop {
        let (chars, bytes) = margin(rest);
        if chars > 3 {
            break;
        }
        let after = &rest[bytes..];
        let marker = if after.starts_with(['-', '+', '*']) {
            Some(1)
        } else {
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            (digits > 0 && digits <= 9 && matches!(after.as_bytes().get(digits), Some(b'.' | b')')))
                .then_some(digits + 1)
        };
        let Some(marker) = marker else { break };
        let behind = &after[marker..];
        let (spaces, space_bytes) = margin(behind);
        if spaces == 0 || spaces > 4 {
            break;
        }
        indent = Some(indent.unwrap_or(0) + chars + marker + spaces);
        rest = &behind[space_bytes..];
    }
    (rest, quote, indent)
}

/// What the shape reading found.
enum Shape {
    Document,
    Prose,
    /// One strict, furniture-free container with comments or
    /// prose around it, parsed so the guard doesn't read it twice
    /// in two grammars.
    Plain(Json),
}

/// [`looks_like_json`], counting examined bytes. The loose reading
/// only moves forwards, so its distance is its work, plus the copy
/// a wide spelling needs and the strict parse a plain container
/// asks for; that parse reads the first container alone rather
/// than the remainder behind it, so a test can still hold a long
/// line of assignments to a multiple of its own length without a
/// clock.
fn looks_like_json_work(bytes: &[u8], work: &mut usize) -> bool {
    matches!(shape_work(bytes, work), Shape::Document)
}

fn shape_work(bytes: &[u8], work: &mut usize) -> Shape {
    shape_work_line(bytes, work, false, None)
}

fn shape_work_line(
    bytes: &[u8],
    work: &mut usize,
    one_line: bool,
    blocks: Option<&BlockCache>,
) -> Shape {
    let wide = wide_structure(bytes);
    let full_len = match &wide {
        Some(wide) => (bytes.len() - wide.offset).div_ceil(wide.width),
        None => bytes.len(),
    };
    // Suffixes of one wide line share its one decoding. The
    // growing prefix below settles a suffix on its own, but an
    // assignment inside a long closed block has to read what
    // follows the block's closer, so its prefix grew as far as
    // that closer and the next assignment's did the same.
    if let (Some(blocks), Some(wide)) = (blocks, &wide) {
        if let Some((decoded, at)) = blocks.wide_line(bytes, wide, work) {
            return shape_structure(
                &decoded[at..],
                work,
                one_line,
                Some(blocks),
                full_len,
                false,
            )
            .0;
        }
    }
    // A wide spelling decodes only as far as the reading needs,
    // growing by fours. Decoding it whole made wide field text a
    // square, because the lossy reading leaves each assignment's
    // suffix looking wide again and the line reader asks about
    // every benign value, so a 480 KB UTF-16 line copied its own
    // square where the UTF-8 control copied nothing. A reading
    // that stopped well short of the prefix's end can't change
    // with more text — furniture settles a document where it
    // stands, and prose the reader already met stays prose — so
    // only a reading that ran into the cut grows it, and the
    // growth together costs a small multiple of the final prefix.
    // The margin covers a marker, a scalar or a blank-line check
    // the cut fell inside. Ordinary bytes arrive whole, so this
    // loop is the wide reading's alone.
    let mut limit = 128;
    loop {
        let (structure, complete) = json_structure_prefix(bytes, limit);
        if matches!(structure, std::borrow::Cow::Owned(_)) {
            *work += structure.len();
        }
        let (answer, consumed, furniture) =
            shape_structure(&structure, work, one_line, blocks, full_len, !complete);
        if complete || furniture || consumed + 8 < structure.len() {
            return answer;
        }
        limit *= 4;
    }
}

/// One shape reading of structure bytes, saying how far it
/// travelled and whether furniture settled it.
fn shape_structure(
    structure: &[u8],
    work: &mut usize,
    one_line: bool,
    blocks: Option<&BlockCache>,
    full_len: usize,
    truncated: bool,
) -> (Shape, usize, bool) {
    let mut loose = if one_line {
        Loose::one_line(structure)
    } else {
        Loose::new(structure)
    };
    loose.blocks = blocks;
    loose.full_len = full_len;
    loose.truncated = truncated;
    let mut furniture = false;
    let prefix = loose.skip_prefix();
    let answer = match prefix {
        Err(_) => Shape::Prose,
        Ok(_) if !matches!(loose.peek(), Some(b'{' | b'[')) => Shape::Prose,
        Ok(prefix_comment) => {
            let start = loose.i;
            match loose.value(0) {
                Ok(()) => {
                    // The first container alone decides what
                    // follows it, so a citation in front of a
                    // quoted object doesn't inherit the object's
                    // price and a reference in a later document
                    // doesn't excuse the first.
                    furniture = loose.furniture();
                    let reference = loose.reference_value;
                    let container = &structure[start..loose.i];
                    if furniture {
                        Shape::Document
                    } else {
                        let rest = loose.rest();
                        // A reference mapping is config however its
                        // tail reads, and a second document is a
                        // document however plain the first was.
                        if reference && rest != LooseRest::Documents {
                            Shape::Prose
                        } else {
                            match rest {
                                LooseRest::Documents => Shape::Document,
                                // One whole container, spacing aside.
                                LooseRest::Comments(false) if !prefix_comment => Shape::Document,
                                LooseRest::Prose | LooseRest::Comments(_) => {
                                    *work += container.len();
                                    match Json::parse_work(container, work) {
                                        Some(json) => Shape::Plain(json),
                                        // A comment label frees a loose
                                        // container the way a prose tail
                                        // already did. The parse decides
                                        // only whether its strings can be
                                        // handed back, not whether the
                                        // container is a document.
                                        None => Shape::Prose,
                                    }
                                }
                            }
                        }
                    }
                }
                Err(LooseFail::Incomplete) => Shape::Document,
                Err(LooseFail::Prose) => Shape::Prose,
            }
        }
    };
    *work += loose.i.min(structure.len()).saturating_sub(loose.jumped) + loose.comment_work;
    (
        answer,
        loose.i.min(structure.len()),
        furniture || loose.settled_by_comment,
    )
}

/// One number's pieces, as ranges into the bytes it stood in. The
/// shape reader needs only where a number ends, while the walk
/// also needs its value, and one scan for both is what keeps a hex
/// float from being a number in one reader and punctuation in the
/// other.
struct NumberScan {
    end: usize,
    base: Option<u32>,
    int: (usize, usize),
    fraction: Option<(usize, usize)>,
    /// Where the `e` or `p` stands, whether its sign is negative,
    /// and its decimal digits.
    exponent: Option<(usize, bool, (usize, usize))>,
}

fn number_scan(bytes: &[u8], at: usize) -> Option<NumberScan> {
    // Digits in one base, with underscores wherever Rust allows
    // them: a run between digits (`1__000` is Rust and Java, not
    // only a typo), behind a base prefix or an exponent marker,
    // and trailing a digit run, which is where `1_e999` and
    // `1e999_` put theirs. An underscore opening the whole token
    // or standing just behind a dot isn't one of these, because
    // no language this reader follows writes `_1e999` or `1._5` as
    // a number. A word behind the token still decides as a word,
    // so `1e999_ms` runs where `1_000e999` doesn't.
    fn digits(bytes: &[u8], i: &mut usize, valid: impl Fn(u8) -> bool, leading: bool) -> bool {
        if leading {
            while bytes.get(*i) == Some(&b'_') {
                *i += 1;
            }
        }
        let mut any = false;
        while let Some(b) = bytes.get(*i) {
            if valid(*b) {
                any = true;
                *i += 1;
            } else if *b == b'_' && any {
                *i += 1;
            } else {
                break;
            }
        }
        any
    }
    fn exponent(
        bytes: &[u8],
        i: &mut usize,
        marker: &[u8],
    ) -> Option<(usize, bool, (usize, usize))> {
        if !bytes.get(*i).is_some_and(|b| marker.contains(b)) {
            return None;
        }
        let save = *i;
        *i += 1;
        let negative = bytes.get(*i) == Some(&b'-');
        if matches!(bytes.get(*i), Some(b'+' | b'-')) {
            *i += 1;
        }
        let start = *i;
        if digits(bytes, i, |b| b.is_ascii_digit(), true) {
            Some((save, negative, (start, *i)))
        } else {
            *i = save;
            None
        }
    }
    let mut i = at;
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    // Hex, binary and octal answer beside decimal, since a
    // literal's base doesn't change whether the finite range can
    // hold it and every one of these is how code writes a mask. A
    // fraction and a binary exponent belong to those bases here
    // too: `0x1.8p9999` is how C, Go and Java write a hex float, a
    // bare `0x1.8` is Python's `float.fromhex`, and reading the
    // same pieces in binary and octal costs ordinary text nothing
    // while a `p` behind any base can't shelter its number. A dot
    // with another dot behind it stays a range in every base.
    if bytes.get(i) == Some(&b'0') {
        let base = match bytes.get(i + 1) {
            Some(b'x' | b'X') => Some(16),
            Some(b'b' | b'B') => Some(2),
            Some(b'o' | b'O') => Some(8),
            _ => None,
        };
        if let Some(base) = base {
            i += 2;
            let int_start = i;
            let int_any = digits(bytes, &mut i, |b| (b as char).is_digit(base), true);
            let int = (int_start, i);
            let mut fraction = None;
            if bytes.get(i) == Some(&b'.') && bytes.get(i + 1) != Some(&b'.') {
                let dot = i;
                i += 1;
                let start = i;
                let any = digits(bytes, &mut i, |b| (b as char).is_digit(base), false);
                if int_any || any {
                    fraction = Some((start, i));
                } else {
                    i = dot;
                }
            }
            if !int_any && fraction.is_none() {
                return None;
            }
            let exponent = exponent(bytes, &mut i, b"pP");
            return Some(NumberScan {
                end: i,
                base: Some(base),
                int,
                fraction,
                exponent,
            });
        }
    }
    let int_start = i;
    digits(bytes, &mut i, |b| b.is_ascii_digit(), false);
    let int_end = i;
    let mut fraction = None;
    // A dot with another dot behind it is a range, not a fraction:
    // `1..1e999` holds an integer, an operator and the number the
    // walk has to judge, where consuming the first dot left the
    // second one to shelter it.
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1) != Some(&b'.') {
        let dot = i;
        i += 1;
        let start = i;
        digits(bytes, &mut i, |b| b.is_ascii_digit(), false);
        if int_end == int_start && i == start {
            i = dot;
        } else {
            fraction = Some((start, i));
        }
    }
    if int_end == int_start && fraction.is_none_or(|(start, end)| start == end) {
        return None;
    }
    let exponent = exponent(bytes, &mut i, b"eE");
    Some(NumberScan {
        end: i,
        base: None,
        int: (int_start, int_end),
        fraction,
        exponent,
    })
}

/// One number token at `at`, as the byte after it and whether the
/// finite range can't hold it. Hex, binary, octal and
/// underscore-separated literals answer beside decimal, and a
/// token that isn't a number answers `None`.
///
/// Rust's `f64` parse doesn't get the last word near the edge,
/// because it accepts a sliver serde rejects —
/// `17976931348623157 * 10^292`, `f64::MAX` written out and
/// `1.7976931348623158e308` among them — and trusting it made the
/// same integer refuse inside `{"a":…}` and run alone, in
/// `[x,…]` and behind a tail. A finite decimal token at or past
/// `1e308` therefore meets serde itself, respelled as the strict
/// JSON number it is (`+`, leading zeros, a bare dot and `.5`
/// don't change a value), so every route answers the way the
/// document route does in the same build. The bound keeps ordinary
/// numbers off that path, and nothing below it is near the sliver.
/// A base literal needs no parse at all, since its bases are powers
/// of two: the mantissa's bits and the binary exponent say exactly
/// where it stands beside `f64::MAX`, however many digits stand on
/// either side of the dot, where a mantissa folded into an `f64`
/// first would overflow or vanish before its exponent could answer.
fn number_token(bytes: &[u8], at: usize) -> Option<(usize, bool)> {
    let scan = number_scan(bytes, at)?;
    let i = scan.end;
    if let Some(base) = scan.base {
        return Some((i, base_number_out_of_range(bytes, &scan, base)));
    }
    let (int_start, int_end) = scan.int;
    let fraction = scan.fraction;
    let exponent = scan.exponent.map(|(marker, _, _)| marker);
    let unseparated =
        |range: &[u8]| -> Vec<u8> { range.iter().copied().filter(|b| *b != b'_').collect() };
    let spelled = unseparated(&bytes[at..i]);
    let value = std::str::from_utf8(&spelled)
        .ok()
        .and_then(|t| t.parse::<f64>().ok());
    let out = match value {
        Some(v) if !v.is_finite() => true,
        Some(v) if v.abs() >= 1e308 => {
            let mut strict = Vec::with_capacity(i - at + 2);
            if bytes[at] == b'-' {
                strict.push(b'-');
            }
            let int = unseparated(&bytes[int_start..int_end]);
            let int = &int[int.iter().take_while(|b| **b == b'0').count()..];
            strict.extend_from_slice(if int.is_empty() { b"0" } else { int });
            if let Some((start, end)) = fraction.filter(|(start, end)| start < end) {
                strict.push(b'.');
                strict.extend(unseparated(&bytes[start..end]));
            }
            if let Some(start) = exponent {
                strict.extend(unseparated(&bytes[start..i]));
            }
            Json::parse(&strict).is_none()
        }
        _ => false,
    };
    Some((i, out))
}

/// Whether a binary, octal or hex literal stands past `f64::MAX`,
/// answered from its bits rather than from a parse. The highest
/// set bit decides everywhere except at 2^1023 itself, where the
/// first 53 bits and anything nonzero behind them do, so the
/// exact maximum runs and one bit behind it refuses.
fn base_number_out_of_range(bytes: &[u8], scan: &NumberScan, base: u32) -> bool {
    let bits = match base {
        2 => 1i64,
        8 => 3,
        _ => 4,
    };
    let digit_values = |range: (usize, usize)| -> Vec<u32> {
        bytes[range.0..range.1]
            .iter()
            .filter_map(|b| (*b as char).to_digit(base))
            .collect()
    };
    let mut digits = digit_values(scan.int);
    let fraction = scan.fraction.map(digit_values).unwrap_or_default();
    let fraction_bits = fraction.len() as i64 * bits;
    digits.extend(fraction);
    let Some(first) = digits.iter().position(|d| *d != 0) else {
        return false;
    };
    let digits = &digits[first..];
    let first_bits = 32 - digits[0].leading_zeros() as i64;
    let bit_len = (digits.len() as i64 - 1) * bits + first_bits;
    let mut power = 0i64;
    if let Some((_, negative, range)) = scan.exponent {
        for b in &bytes[range.0..range.1] {
            if let Some(d) = (*b as char).to_digit(10) {
                power = power.saturating_mul(10).saturating_add(i64::from(d));
            }
        }
        if negative {
            power = power.saturating_neg();
        }
    }
    let highest = power
        .saturating_sub(fraction_bits)
        .saturating_add(bit_len - 1);
    if highest != 1023 {
        return highest > 1023;
    }
    let mut top = 0u64;
    let mut taken = 0i64;
    let mut sticky = false;
    for (index, digit) in digits.iter().enumerate() {
        let width = if index == 0 { first_bits } else { bits };
        for shift in (0..width).rev() {
            let bit = u64::from((digit >> shift) & 1);
            if taken < 53 {
                top = (top << 1) | bit;
                taken += 1;
            } else if bit != 0 {
                sticky = true;
            }
        }
    }
    if taken < 53 {
        top <<= 53 - taken;
    }
    top == (1u64 << 53) - 1 && sticky
}

/// Structure bytes as text of exactly the same length, with a `?`
/// standing where invalid UTF-8 stood. The number walk needs
/// characters rather than bytes, because whether an apostrophe is
/// a quote turns on the letters beside it and those letters aren't
/// always ASCII; a lossy reading would move every offset behind a
/// bad byte, and the offsets are the walk's own.
fn structure_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.into();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.extend_from_slice(text.as_bytes());
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                out.extend_from_slice(&rest[..valid]);
                let bad = error.error_len().unwrap_or(rest.len() - valid);
                out.extend(std::iter::repeat_n(b'?', bad));
                rest = &rest[valid + bad..];
            }
        }
    }
    String::from_utf8(out).unwrap_or_default().into()
}

/// One character of a word, in any script. An apostrophe with a
/// word on either side of it is the word's own, which is the whole
/// distinction the number walk was missing. Spacing answers first,
/// because the Hangul and Egyptian blanks are alphanumeric in
/// Unicode and a blank inside a container separates a number
/// exactly as the same blank in front of one does.
fn word_char(c: char) -> bool {
    !spacing_char(c) && (c.is_alphanumeric() || matches!(c, '_' | '$'))
}

/// Whether a quote at `at` opens a string. A quote tight against a
/// word doesn't, because `don't`, `users'`, `O'Brien` and the
/// inch mark in `6'2"` aren't strings however many of them a
/// container holds, and pairing them up hid whatever stood
/// between two contractions. A Python string prefix is the one
/// exception, since `f'…'` and `rb"…"` are written tight on
/// purpose, and a backtick needs no boundary at all because a
/// tagged template stands against its tag.
fn quote_opens(text: &str, at: usize, quote: char) -> bool {
    if quote == '`' {
        return true;
    }
    let Some(before) = text[..at].chars().next_back() else {
        return true;
    };
    if !word_char(before) {
        return true;
    }
    // A contraction's suffix beats a Python prefix: `u's` and
    // `f's` are words with an apostrophe in them where `u'…'` is a
    // string, and only what follows the quote tells them apart.
    if quote == '\'' {
        let after = &text[at + 1..];
        // Three characters settle it: every suffix below is at
        // most two, so a longer word behind the quote isn't one.
        let word: String = after
            .chars()
            .take_while(|c| word_char(*c))
            .take(3)
            .collect();
        if matches!(
            word.to_ascii_lowercase().as_str(),
            "s" | "t" | "d" | "m" | "re" | "ve" | "ll" | "em"
        ) {
            return false;
        }
    }
    // At most two letters, so a long word in front of a quote
    // doesn't get read to answer for it.
    let run: Vec<char> = text[..at]
        .chars()
        .rev()
        .take(3)
        .take_while(|c| word_char(*c))
        .collect();
    let run: String = run.iter().rev().collect::<String>().to_ascii_lowercase();
    matches!(
        run.as_str(),
        "f" | "r" | "b" | "u" | "fr" | "rf" | "rb" | "br"
    )
}

/// Whether a quote at `at` stands where a word lost its opening
/// letters: an elision (`'tis`, `'cause`, `'90s`, `rock 'n roll`,
/// a dropped h) rather than a string's opening quote. The list
/// is the class English actually writes this way, decades and
/// single letters included, and it only ever decides together
/// with a possessive at the other end, so a word that can also
/// stand whole (`'our …'`, `'round …'`) keeps its string
/// wherever a real closer ends it.
fn elision_opener(text: &str, at: usize) -> bool {
    let Some(quote) = text[at..].chars().next() else {
        return false;
    };
    // Eight characters settle it: a decade is named by its
    // first digit and every word below is at most seven long.
    let word: String = text[at + quote.len_utf8()..]
        .chars()
        .take_while(|c| word_char(*c))
        .take(8)
        .collect();
    if word.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return true;
    }
    matches!(
        word.to_ascii_lowercase().as_str(),
        "n" | "o"
            | "e"
            | "s"
            | "t"
            | "d"
            | "k"
            | "tis"
            | "tisn"
            | "twas"
            | "twasn"
            | "twere"
            | "twill"
            | "taint"
            | "til"
            | "till"
            | "tween"
            | "twixt"
            | "cause"
            | "cos"
            | "coz"
            | "cuz"
            | "bout"
            | "round"
            | "gainst"
            | "neath"
            | "mid"
            | "mongst"
            | "mong"
            | "fraid"
            | "scuse"
            | "spose"
            | "sup"
            | "spect"
            | "member"
            | "sides"
            | "stead"
            | "em"
            | "im"
            | "er"
            | "fore"
            | "hind"
            | "long"
            | "bove"
            | "cross"
            | "gain"
            | "gin"
            | "gether"
            | "most"
            | "nuff"
            | "nough"
            | "cept"
            | "yond"
            | "kay"
            | "right"
            | "strewth"
            | "sblood"
            | "sdeath"
            | "ad"
            | "appy"
            | "ard"
            | "at"
            | "ave"
            | "ead"
            | "eard"
            | "eart"
            | "eaven"
            | "eavy"
            | "ell"
            | "ello"
            | "elp"
            | "ere"
            | "is"
            | "istory"
            | "it"
            | "old"
            | "ome"
            | "onest"
            | "orse"
            | "ospital"
            | "otel"
            | "ot"
            | "our"
            | "ouse"
            | "ow"
            | "uge"
            | "uman"
            | "ungry"
    )
}

/// Whether a quote at `at` is the apostrophe a plural possessive
/// ends on (`users'`, `dogs’`). Such a quote opens nothing, which
/// is why it could close the false string an elision in front of
/// it appeared to open.
fn possessive_closer(text: &str, at: usize) -> bool {
    // Two characters are the whole question: an `s` with a word
    // character in front of it.
    let word: String = text[..at]
        .chars()
        .rev()
        .take_while(|c| word_char(*c))
        .take(2)
        .collect();
    word.chars().count() >= 2 && word.chars().next().is_some_and(|c| matches!(c, 's' | 'S'))
}

/// Whether the pair at both ends of a quoted run is an elision in
/// front of a possessive rather than a string. Neither end
/// decides alone: `'tis 1e999 today'` and `'the 1e999 users'`
/// are strings somebody quoted, while `'tis, 1e999, users'`
/// holds no string at all, and a reading that paired its two
/// apostrophes sheltered the number between them.
fn elision_before_possessive(text: &str, open: usize, close: usize) -> bool {
    elision_opener(text, open) && possessive_closer(text, close)
}

/// What a quoted run at some offset turned out to be.
enum Quoted {
    /// The byte past its closing quote.
    Closed(usize),
    /// Nothing closed it. `Some` names where the reading stopped
    /// when no usable closer stood before there at all, so the
    /// walk doesn't ask the same question of every later quote on
    /// the line and pay for the line each time.
    Open(Option<usize>),
}

/// The quoted run at `at`, when the quote closes on the same line
/// (or at all, for a backtick).
///
/// A single quote closes only where a string can end. An
/// apostrophe with letters on both sides is a contraction inside
/// the string rather than its end, so `'don't'` reads whole, while
/// a quote with a word behind it and punctuation in front of it
/// opens something of its own — `'tis, 1e999, 'twas` has two
/// elisions in it rather than one string, and a reading that
/// searched past the second one would shelter the number behind
/// the next quoted word that happened to follow. That leaves a
/// real price worth stating: a string written tight against
/// letters (`'1e999'ms`) isn't a string token here, and neither is
/// one holding an unescaped quoted word of its own. Curly quotes
/// say which end they are, so they nest instead, with `’` between
/// letters staying the apostrophe it usually is.
fn closed_string_end(text: &str, at: usize, work: &mut usize) -> Quoted {
    let Some(quote) = text[at..].chars().next() else {
        return Quoted::Open(None);
    };
    let (closer, nested) = match quote {
        '‘' => ('’', true),
        '“' => ('”', true),
        c => (c, false),
    };
    let mut i = at + quote.len_utf8();
    let mut depth = 0usize;
    let mut saw_closer = false;
    while let Some(c) = text[i..].chars().next() {
        *work += c.len_utf8();
        match c {
            '\\' if !nested => {
                i += 1;
                if let Some(escaped) = text[i..].chars().next() {
                    i += escaped.len_utf8();
                }
                continue;
            }
            '\n' | '\r' if quote != '`' => {
                return Quoted::Open((!saw_closer).then_some(i));
            }
            c if nested && c == quote => depth += 1,
            c if c == closer => {
                let before = text[..i].chars().next_back();
                let after = text[i + c.len_utf8()..].chars().next();
                if c == '\'' && after.is_some_and(word_char) {
                    if !before.is_some_and(word_char) {
                        return Quoted::Open(None);
                    }
                } else if c == '’' && before.is_some_and(word_char) && after.is_some_and(word_char)
                {
                    // The apostrophe in `‘don’t’`.
                } else if depth > 0 {
                    depth -= 1;
                    saw_closer = true;
                } else if c == '\'' && elision_before_possessive(text, at, i) {
                    return Quoted::Open(None);
                } else {
                    return Quoted::Closed(i + c.len_utf8());
                }
            }
            _ => {}
        }
        i += c.len_utf8();
    }
    Quoted::Open((!saw_closer).then_some(text.len()))
}

/// Every curly quote of one kind from `at` to its line's end,
/// matched in one stack pass and remembered by opener.
///
/// Asking each opener for itself is a square however the failure
/// cache is spelled. One closer at the end of 32,000 openers
/// closes only the last of them, so remembering an unclosed
/// range can't cover the opener that does close, and groups of
/// openers with a closer apiece make each fresh scan read the
/// line behind it again. Nesting is deterministic, though: a
/// closer matches the most recent opener still standing, so one
/// pass over a line settles every opener in it, the apostrophe
/// in `don’t` aside, and the next scan of that kind can't begin
/// before the line this one finished.
fn nested_string_ends(
    text: &str,
    at: usize,
    quote: char,
    ends: &mut std::collections::HashMap<usize, Option<usize>>,
    work: &mut usize,
) {
    let closer = if quote == '‘' { '’' } else { '”' };
    let mut stack: Vec<usize> = Vec::new();
    let mut i = at;
    while let Some(c) = text[i..].chars().next() {
        if matches!(c, '\n' | '\r') {
            break;
        }
        *work += c.len_utf8();
        if c == quote {
            stack.push(i);
        } else if c == closer {
            let apostrophe = c == '’'
                && text[..i].chars().next_back().is_some_and(word_char)
                && text[i + c.len_utf8()..]
                    .chars()
                    .next()
                    .is_some_and(word_char);
            if !apostrophe {
                if let Some(open) = stack.pop() {
                    ends.insert(open, Some(i + c.len_utf8()));
                }
            }
        }
        i += c.len_utf8();
    }
    for open in stack {
        ends.insert(open, None);
    }
}

/// A pictograph an emoji domain can carry. The class is the
/// pictographic blocks rather than the Emoji property point by
/// point — miscellaneous technical, geometric shapes, miscellaneous
/// symbols and dingbats, miscellaneous symbols and arrows, and the
/// astral pictograph planes where flags, skin tones and hair live,
/// with the scattered emoji outside them named outright. A trigram,
/// a chess king or a black square in one of those blocks therefore
/// reads as a host where it stands as one, which is cheaper than
/// carrying a table that goes stale, while currency and mathematics
/// (`€`, `∑`), a plain arrow (`←`) and punctuation (`—`) don't. A
/// symbol with words behind it still comments, because the
/// authority test below is what decides, not this class alone.
fn pictographic(c: char) -> bool {
    matches!(
        c,
        '\u{a9}'
            | '\u{ae}'
            | '\u{203c}'
            | '\u{2049}'
            | '\u{2122}'
            | '\u{2139}'
            | '\u{2194}'..='\u{2199}'
            | '\u{21a9}'..='\u{21aa}'
            | '\u{2300}'..='\u{23ff}'
            | '\u{24c2}'
            | '\u{25a0}'..='\u{25ff}'
            | '\u{2600}'..='\u{27bf}'
            | '\u{2934}'..='\u{2935}'
            | '\u{2b00}'..='\u{2bff}'
            | '\u{3030}'
            | '\u{303d}'
            | '\u{3297}'
            | '\u{3299}'
            | '\u{1f000}'..='\u{1faff}'
            | '\u{1fc00}'..='\u{1fffd}'
    )
}

/// What joins one emoji to the next inside a sequence: a zero-width
/// joiner, a text or emoji variation selector, a keycap, and the
/// tag characters a subdivision flag is spelled with. Most of these
/// are spacing everywhere else, which is right between words and
/// wrong inside `👩‍💻.com`, so an authority keeps its sequences
/// together and an address already running doesn't end at one.
fn emoji_sequence_char(c: char) -> bool {
    matches!(
        c,
        '\u{200d}' | '\u{20e3}' | '\u{fe0e}'..='\u{fe0f}' | '\u{e0020}'..='\u{e007f}'
    )
}

/// Whether `//` opens an address nobody spelled a scheme for,
/// rather than a comment. The shared reader can't tell the two
/// apart on boundary alone, since `[//cdn.example.com, 1e999]`
/// puts the slashes exactly where a comment's would stand, and it
/// doesn't need to: a comment in the index only decides what
/// stands beside a credential, while here it would shelter the
/// rest of the line.
///
/// The authority answers as an authority, in every spelling one
/// takes: an international, emoji or percent-encoded host, with
/// an emoji sequence kept whole, userinfo
/// with or without a password, a port, a bracketed IPv6 host, a
/// path, query or fragment, and slashes past the second. A bare
/// host counts where a list puts one, since `//intranet,` stands
/// as an item and a path shouldn't be what saves it. The prices
/// sit where the ambiguity does. A comment written tight against
/// a domain or tight in front of a comma (`//example.com, …`,
/// `//note, …`) reads as the address it looks like, while a
/// spaced `// note`, a plain `//note` with words behind it and a
/// host no resolver would take (`//-e.com`) still comment. A
/// scheme's own slashes never reach this question.
fn protocol_relative_address(rest: &str) -> bool {
    let slashes = rest.bytes().take_while(|b| *b == b'/').count();
    if slashes < 2 {
        return false;
    }
    let after = &rest[slashes..];
    if let Some(bracketed) = after.strip_prefix('[') {
        // `//[::1]/x`, where the host is the one thing in
        // brackets. The search stops where an address would,
        // because a line of `//[` with no close anywhere
        // shouldn't cost the line once per marker.
        return bracketed
            .char_indices()
            .take_while(|(at, _)| *at <= 64)
            .find(|(_, c)| *c == ']')
            .is_some_and(|(at, _)| bracketed[..at].contains(':'));
    }
    // The authority ends where an address's does, so the slashes
    // in a path can't make this scan read a line twice.
    let end = after
        .find(|c: char| {
            (spacing_char(c) && !emoji_sequence_char(c))
                || matches!(
                    c,
                    '/' | '?'
                        | '#'
                        | ','
                        | ';'
                        | '|'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '"'
                        | '\''
                        | '`'
                        | '<'
                        | '>'
                        | '\\'
                )
        })
        .unwrap_or(after.len());
    let authority = &after[..end];
    let next = after[end..].chars().next();
    let (userinfo, host_port) = match authority.rsplit_once('@') {
        Some((userinfo, host_port)) => (Some(userinfo), host_port),
        None => (None, authority),
    };
    if userinfo.is_some_and(|userinfo| {
        userinfo.is_empty()
            || !userinfo.chars().all(|c| {
                c.is_alphanumeric()
                    || pictographic(c)
                    || emoji_sequence_char(c)
                    || matches!(c, '-' | '.' | '_' | '~' | '%' | ':' | '+')
            })
    }) {
        return false;
    }
    let (host, port) = match host_port.split_once(':') {
        Some((host, port)) => {
            if port.contains(':') || (!port.is_empty() && !port.bytes().all(|b| b.is_ascii_digit()))
            {
                return false;
            }
            (host, Some(port))
        }
        None => (host_port, None),
    };
    if !host.chars().any(|c| c.is_alphanumeric() || pictographic(c))
        || !host.chars().all(|c| {
            c.is_alphanumeric()
                || pictographic(c)
                || emoji_sequence_char(c)
                || matches!(c, '-' | '_' | '.' | '~' | '%')
        })
        || host.starts_with(['-', '.'])
        || host.ends_with('-')
    {
        return false;
    }
    userinfo.is_some()
        || port.is_some_and(|port| !port.is_empty())
        || host.trim_end_matches('.').contains('.')
        || host.eq_ignore_ascii_case("localhost")
        || matches!(next, Some('/' | '?' | '#'))
        // A bare intranet host standing as a list's item. The
        // delimiter is what tells it from a tight comment with
        // words behind it, so `//intranet, 1e999` refuses where
        // `//note 1e999` on its line still comments.
        || matches!(next, Some(',' | ';' | '|' | ']' | '}' | ')'))
}

/// Whether an opening container holds a number outside the finite
/// range, wherever the number stands in it and whatever follows
/// the container.
///
/// Shape alone can't answer this, because `[1e999] is what it
/// returned`, `[x, 1e999]` and `{"a": x, "b": 1e999}` are prose or
/// config to the shape reader and the number still travelled. So
/// this walks the first container by its brackets alone — strings
/// and comments respected, so a string's contents stay a string —
/// and judges every number token it can plainly see. A number in a
/// sentence doesn't count, because the source has to open as a
/// container, comments and spacing in front of it aside; a fenced
/// example and `the value 1e999 overflowed` stay prose.
///
/// What a string and a comment are isn't punctuation's to decide
/// alone, which is where the walk used to go wrong. Any `'` opened
/// a string when another stood on the line, so `[don't, 1e999,
/// can't]` travelled, and the `//` arm skipped to the newline
/// whatever the slashes belonged to, so `[https://example.com,
/// 1e999]` and `[a//b, 1e999]` travelled beside it. Quotes now
/// need the boundaries a string token is written with, as
/// [`quote_opens`] and [`closed_string_end`] explain, and comment
/// boundaries come from [`CommentReader`], the reader the
/// credential index uses, so an address stays an address in both
/// and a marker one reader learns is a marker in the other. The
/// walk drives that reader through the text itself, since part
/// of the boundary is state a position can't answer alone — an
/// address that opened a long way back, most of all — and it
/// tells the reader about the strings it skipped, which the
/// quote-blind span list couldn't have done for it. The
/// walk asks that reader only about `//` and `/* … */`, though,
/// since those are the comments a container can hold: `[1 # 1e999]`
/// and its `;`, `%`, `--`, `<!-- -->` and `(* *)` spellings keep
/// refusing, exactly as the shape reader's `skip_inside` has it,
/// because `[#123] fixed it` opens far too many issues for a `#`
/// inside a bracket to comment anything out. A number genuinely
/// inside a string or a real `//` or block comment beside a value
/// still runs, and a number in an address's own path or query
/// doesn't, since the walk reads the address rather than skipping
/// it.
///
/// The bracket stack tells the walk where a clean container ends
/// and nothing more. It used to end the walk on a mismatched close
/// too, so `[{] 1e999]`, `[} 1e999]` and `[(] 1e999]` travelled on
/// every write route beside the escapes in the same spellings,
/// which refused because no stack decides whether the escape
/// guard looks. Parentheses stand in the stack beside braces and
/// brackets now, a mismatched or unmatched close doesn't pop
/// anything, and once the brackets have disagreed nobody can name
/// where the container ends, so the walk reads the rest of the
/// source with strings and comments still respected. That's a
/// real price, stated plainly: an out-of-range number in a
/// sentence behind a mismatched opening container refuses too,
/// while the same sentence behind a container that closed cleanly
/// runs. An unclosed container already read to the end.
pub(crate) fn opening_container_number_out_of_range(bytes: &[u8]) -> bool {
    opening_container_number_work(bytes, &mut 0)
}

/// The walk, charging `work` for the string scans it runs, the
/// numbers it reads and the shared reader's own passes, so a test
/// can hold a line of curly quotes to its length without a clock.
fn opening_container_number_work(bytes: &[u8], work: &mut usize) -> bool {
    let structure = json_structure_bytes(bytes);
    let mut loose = Loose::new(&structure);
    if loose.skip_prefix().is_err() || !matches!(loose.peek(), Some(b'{' | b'[')) {
        return false;
    }
    let bytes: &[u8] = &structure;
    let text = structure_text(bytes);
    let text: &str = &text;
    let mut i = loose.i;
    let mut stack: Vec<u8> = Vec::new();
    let mut mismatched = false;
    // Quotes with no usable closer before some offset, so a line
    // of unclosed quotes costs the line once rather than once per
    // quote. At most one entry per quote character.
    let mut unclosed: Vec<(char, usize)> = Vec::new();
    // Curly openers and where each one closed, matched a line at
    // a time by [`nested_string_ends`].
    let mut nested_ends: std::collections::HashMap<usize, Option<usize>> =
        std::collections::HashMap::new();
    // The shared comment reader, driven from here rather than
    // asked for a span list. The walk decides strings, brackets
    // and numbers for itself, and the reader sees everything the
    // walk consumed, so the address state standing at a marker is
    // the state the index would have reached where no string
    // intervened. A fresh reader at the opening bracket loses
    // nothing: only comments and spacing can stand in front of
    // it, and the bracket itself ends any address.
    let mut comments = CommentReader::new();
    while i < text.len() {
        let rest = &text[i..];
        let Some(c) = rest.chars().next() else { break };
        // Strings first, because the walk reaches a string's
        // quote before any marker inside it, and the reader
        // shouldn't learn an address or a program from text
        // somebody quoted.
        if matches!(c, '"' | '\'' | '`' | '‘' | '“')
            && quote_opens(text, i, c)
            && !unclosed
                .iter()
                .any(|(quote, until)| *quote == c && i < *until)
        {
            let quoted = if matches!(c, '‘' | '“') {
                if !nested_ends.contains_key(&i) {
                    nested_string_ends(text, i, c, &mut nested_ends, work);
                }
                match nested_ends.get(&i).copied().flatten() {
                    // The closer a possessive ends on doesn't close
                    // an elision, curly as readily as straight.
                    Some(end)
                        if !(c == '‘'
                            && elision_before_possessive(text, i, end - '’'.len_utf8())) =>
                    {
                        Quoted::Closed(end)
                    }
                    _ => Quoted::Open(None),
                }
            } else {
                closed_string_end(text, i, work)
            };
            match quoted {
                Quoted::Closed(end) => {
                    comments.skipped_string(text, i, end);
                    i = end;
                }
                Quoted::Open(until) => {
                    if let Some(until) = until {
                        unclosed.retain(|(quote, _)| *quote != c);
                        unclosed.push((c, until));
                    }
                    comments.feed(text, i, i + c.len_utf8());
                    i += c.len_utf8();
                }
            }
            continue;
        }
        // Brackets next, in front of the reader's address branch:
        // a balanced pair belongs to a path and an unmatched close
        // ends an address, but the stack still has to
        // see it, so `[https://[::1]/x, 1e999]` keeps both its
        // brackets and its number.
        if matches!(c, '{' | '[' | '(' | '}' | ']' | ')') {
            comments.feed(text, i, i + 1);
            i += 1;
            match c {
                '{' | '[' | '(' => stack.push(c as u8),
                _ => {
                    let opening = match c {
                        '}' => b'{',
                        ']' => b'[',
                        _ => b'(',
                    };
                    if stack.last() == Some(&opening) {
                        stack.pop();
                    } else {
                        // `[{]`, `[} …]`, `[)] …]`, `[(] …]`: the
                        // close doesn't pop a container it didn't
                        // open, and it doesn't end the walk either.
                        mismatched = true;
                    }
                    if stack.is_empty() && !mismatched {
                        break;
                    }
                }
            }
            continue;
        }
        // Numbers in front of the reader's word branch, which
        // would otherwise swallow one as a word, and in front of
        // its address branch too: the walk reads an address
        // rather than skipping it, so a number in a path or a
        // query refuses.
        // A word character in any script in front of a number
        // makes it part of that word, and so does a single dot,
        // where a fraction or a version would stand. Two dots are
        // a range or an ellipsis, and a dollar sign is money, so
        // `1..1e999`, `[...1e999]` and `[$1e999]` judge the number
        // behind them where `x.1e999` and `é1e999` don't.
        // Two dots are the whole question, here as everywhere the
        // walk looks behind it: counting the run whole charged a
        // container of dots for its square, once per dot, and the
        // counter now sees the bounded look it makes instead.
        let boundary = matches!(c, '-' | '+' | '.' | '0'..='9') && {
            *work += 1;
            match text[..i].chars().next_back() {
                None => true,
                Some('.') => {
                    let dots = text[..i]
                        .bytes()
                        .rev()
                        .take(2)
                        .take_while(|b| *b == b'.')
                        .count();
                    *work += dots;
                    dots >= 2
                }
                Some(before) => {
                    spacing_char(before) || (!before.is_alphanumeric() && before != '_')
                }
            }
        };
        if boundary {
            if let Some((end, out)) = number_token(bytes, i) {
                *work += end - i;
                // `1e999ms`, `1e999µs` and `1e999abc` are words
                // with digits in them, in any script, not numbers
                // standing as values.
                if out
                    && !text[end..]
                        .chars()
                        .next()
                        .is_some_and(|c| !spacing_char(c) && (c.is_alphanumeric() || c == '_'))
                {
                    *work += comments.work + i;
                    return true;
                }
                comments.feed(text, i, end);
                i = end;
                continue;
            }
        }
        // A container's own comments, in the shared reader's
        // boundaries. Inside an address there's no marker
        // question at all, which is what keeps
        // `[https://e.com/*, 1e999]` and a fragment's slashes
        // from sheltering what follows; the reader takes the
        // byte as address punctuation below. A marker the reader
        // declines — `a//b`, a scheme nobody spelled — is
        // punctuation the walk reads past.
        if !comments.address && c == '/' && (rest.starts_with("//") || rest.starts_with("/*")) {
            if protocol_relative_address(rest) {
                comments.begin_address();
                i += 2;
                continue;
            }
            if let Some(end) = comments.comment_at(text, i) {
                i = end;
                continue;
            }
        }
        match comments.plain_at(text, i) {
            Some(next) => i = next,
            // Punctuation no state decides, the config markers
            // among it: a `#` inside a bracket isn't a comment
            // here, however the index reads one beside a
            // credential.
            None => i += c.len_utf8(),
        }
    }
    *work += comments.work + i;
    false
}

/// Whether the whole source is one number outside the finite
/// range, comments and spacing aside. A lone `1e999` or four
/// hundred nines ran on every route, `--input` included, despite
/// the finite-range claim, because shape only ever asked about
/// containers. This answers for the top of a source alone: a
/// string's contents aren't numbers, so `{"a":"1e999"}` keeps
/// running and the guard doesn't ask this of a string it decoded.
pub(crate) fn lone_number_out_of_range(bytes: &[u8]) -> bool {
    let structure = json_structure_bytes(bytes);
    let mut loose = Loose::new(&structure);
    if loose.skip_prefix().is_err() {
        return false;
    }
    let Some((end, true)) = number_token(&structure, loose.i) else {
        return false;
    };
    if structure
        .get(end)
        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
    {
        return false;
    }
    loose.i = end;
    loose.skip_prefix().is_ok() && loose.peek().is_none()
}

/// Whether bytes start like JSON and don't parse as it, so nobody
/// can say what's inside them.
///
/// A body that doesn't parse used to fall through to the raw scan,
/// where valid JSON one level past serde's recursion limit, NDJSON,
/// trailing bytes, a BOM and invalid UTF-8 were all read as clean
/// text beside the token they carried, and the content guard lost a
/// large escaped string the same way. Uninspectable isn't clean, in
/// either place.
pub(crate) fn uninspectable_json(bytes: &[u8]) -> bool {
    looks_like_json(bytes) && Json::parse(bytes).is_none()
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
/// counted, or a string carrying one under the field reading. Prose
/// inside a string stays prose, since a body that mentions a URL in
/// a sentence is a body, and a string that's wholly JSON-like but
/// won't parse is uninspectable there as anywhere. A `query` string
/// is the exception in the other direction: the key already says a
/// document belongs there, so it meets the code reading however it
/// opens, aliases and body sentences included.
fn json_credential(value: &Json) -> bool {
    match value {
        Json::Object(pairs) => pairs.iter().any(|(key, held)| {
            let decoded = percent_decoded(key);
            if matches!(held, Json::String(s) if workflow_permission_value(key, s)) {
                // A permissions mapping in JSON is the workflow
                // the line reader already runs.
            } else if (decoded.as_deref().is_none_or(credential_key) || method_override_key(key))
                && held.material()
            {
                return true;
            }
            if decoded.as_deref().is_some_and(query_key) {
                if let Json::String(s) = held {
                    return query_value_credential(s);
                }
            }
            json_credential(held)
        }),
        Json::Array(items) => items.iter().any(json_credential),
        Json::String(s) => field_value_credential(s),
        _ => false,
    }
}

/// The shaped scans a value with nothing sentence-like in it meets.
fn shaped_credential(text: &str) -> bool {
    named_credential(text)
        || password_shaped(text)
        || embedded_url_credential(text)
        || override_parameter(text)
}

/// Whether a word looks like a value rather than a word of a
/// sentence: a digit, the punctuation values carry, capitals past
/// the first letter, or real length.
/// The punctuation [`strong_shaped_atom`] trims off an atom's
/// ends, the quotes a word loses first, and the punctuation
/// [`credential_shaped_word`] trims after them. The line index
/// records where each set's runs stand, so a query can find the
/// core a predicate would judge by search rather than by trimming
/// a long run of closers once per assignment behind it.
fn strong_trim_char(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | '`'
            | ','
            | ';'
            | ')'
            | ']'
            | '}'
            | '.'
            | '('
            | '['
            | '{'
            | '<'
            | '>'
            | '#'
            | '!'
            | '-'
            | '*'
            | '='
            | ':'
    )
}

fn quote_trim_char(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

fn word_trim_char(c: char) -> bool {
    matches!(c, ',' | ';' | '.' | '!' | '?' | ')' | '(')
}

fn credential_shaped_word(word: &str) -> bool {
    let word = word.trim_matches(word_trim_char);
    word.len() >= 24
        || word
            .bytes()
            .any(|b| b.is_ascii_digit() || matches!(b, b'_' | b'+' | b'/' | b'=' | b'@' | b'\\'))
        || word.bytes().filter(|b| b.is_ascii_uppercase()).count() >= 2
}

/// Whether a word is shaped like the credential itself, narrowly
/// enough that a report keeps its dates, versions, URLs and
/// variable names. This is the test a word beside an empty, status
/// or reference value meets wherever it stands — a trailing
/// comment, what follows a comma, an indented line — so
/// `Authorization: failed with 401` and a comment naming a runbook
/// URL stay reports while a shaped value in either place counts.
/// Path and URL segments answer on their own, because a long
/// address isn't a long word and a shaped last segment still is.
fn strong_shaped_word(word: &str) -> bool {
    word.split([',', ';', '|', '&', '?', '/', '@', '\\', '#'])
        .any(strong_shaped_atom)
}

/// One path or URL segment of a word, judged as [`strong_shaped_word`]
/// judges it, so an index can answer for atoms without resplitting
/// the word they stood in.
const PROGRAMS: &[&str] = &[
    "curl",
    "wget",
    "gh",
    "git",
    "docker",
    "kubectl",
    "helm",
    "ssh",
    "scp",
    "rsync",
    "tar",
    "jq",
    "make",
    "cmake",
    "cargo",
    "npm",
    "npx",
    "node",
    "deno",
    "bun",
    "python",
    "python3",
    "pip",
    "pip3",
    "go",
    "java",
    "aws",
    "gcloud",
    "az",
    "terraform",
    "ansible",
    "grep",
    "rg",
    "sed",
    "awk",
    "find",
    "xargs",
    "sudo",
    "sh",
    "bash",
    "zsh",
    "fish",
    "openssl",
    "gpg",
    "helmfile",
    "podman",
    "systemctl",
    "journalctl",
    "brew",
    "apt",
    "dnf",
    "yum",
    "pacman",
];

fn strong_shaped_atom(candidate: &str) -> bool {
    let w = candidate.trim_matches(strong_trim_char);
    // A port or a file's line number isn't the value.
    let w = w
        .rsplit_once(':')
        .filter(|(head, port)| {
            head.contains('.') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
        })
        .map_or(w, |(head, _)| head);
    if w.is_empty() || !w.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let lower = w.to_ascii_lowercase();
    // A version, a date or a GitHub comment anchor, and a
    // shouting variable name, which is how the comments in
    // reports actually refer to the credential they name.
    let version = {
        let v = lower.strip_prefix('v').unwrap_or(&lower);
        let (head, tail) = v.split_once('-').unwrap_or((v, ""));
        head.contains('.')
            && head.bytes().next().is_some_and(|b| b.is_ascii_digit())
            && head.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && tail.len() <= 8
    };
    let dated = w.bytes().filter(|b| b.is_ascii_digit()).count() >= 8
        && w.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b':' | b'.' | b'+' | b'T' | b'Z'));
    if version
        || dated
        || lower
            .strip_prefix("issuecomment-")
            .is_some_and(|r| r.bytes().all(|b| b.is_ascii_digit()))
        || (w
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && w.bytes().filter(|b| b.is_ascii_digit()).count() < 4)
    {
        return false;
    }
    if ordinary_atom(w, &lower) {
        return false;
    }
    w.bytes().any(|b| b.is_ascii_digit()) && w.len() >= 6
        || w.bytes().filter(|b| b.is_ascii_uppercase()).count() >= 2 && w.contains(['-', '_'])
        || w.len() >= 24
        // Mixed-case base64 carries no digit a good share of the
        // time (`dXNlcjpwYXNz`), so the digit question alone let
        // it travel a word behind a scheme, a status or a
        // comment marker although the same value refused as the
        // scheme's first word. Every component answers, because
        // punctuation beside it doesn't change what it is.
        || w.split([':', '=', '.', '-', '_'])
            .any(mixed_case_base64)
}

/// Digits of at most `max`, and beside them a date, which is the
/// one long digit run ordinary names really carry:
/// `backup20240115`, `build-202401`. The calendar decides, so
/// `123456` and `20241340` stay shaped.
fn bounded_digits(t: &str, max: usize) -> bool {
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) && (t.len() <= max || date_digits(t))
}

fn date_digits(t: &str) -> bool {
    let number = |s: &str| s.parse::<u32>().unwrap_or(0);
    t.bytes().all(|b| b.is_ascii_digit())
        && matches!(t.len(), 6 | 8)
        && (1900..=2099).contains(&number(&t[..4]))
        && (1..=12).contains(&number(&t[4..6]))
        && (t.len() == 6 || (1..=31).contains(&number(&t[6..8])))
}

fn year_digits(t: &str) -> bool {
    t.len() == 4
        && t.bytes().all(|b| b.is_ascii_digit())
        && (1900..=2099).contains(&t.parse::<u32>().unwrap_or(0))
}

/// A known family with its number, hyphenated or not: `sha256`
/// and `sha-256`, `hs256`, `utf8`, `krb5`, `ntlmv2`,
/// `iso8859-1`, `chacha20-poly1305`, `base64`. This is a family
/// rather than a shape on purpose, since letters and three
/// digits in general are exactly what `abc123` is; the family
/// names the thing, and what may follow it stays short, so
/// `sha123456` and `sha-256-FAKE123456` don't ride along. The
/// atom test and scheme prose share it, because `jwt hs256
/// tokens` and `token: expired sha-256` ask one question.
fn family_word(lower: &str) -> bool {
    const FAMILIES: &[&str] = &[
        "sha", "md", "aes", "rs", "es", "hs", "ps", "tls", "http", "iso", "utf", "krb", "ntlm",
        "oauth", "saml", "fido", "crc", "base", "ipv", "pop", "ssh", "pkcs", "asn", "rsa", "ecdsa",
        "dsa", "hmac", "blake", "chacha", "argon", "pbkdf", "gb", "big", "koi", "windows", "latin",
        "euc", "dh", "ecdh", "ed", "curve", "poly", "salsa", "camellia", "aria", "sm", "ripemd",
        "shake", "keccak", "spnego", "socks", "grpc", "webrtc",
    ];
    if matches!(
        lower,
        "x509"
            | "x25519"
            | "x448"
            | "h264"
            | "h265"
            | "h266"
            | "vp8"
            | "vp9"
            | "av1"
            | "mp3"
            | "mp4"
            | "s3"
            | "ec2"
            | "k8s"
    ) {
        return true;
    }
    FAMILIES.iter().any(|family| {
        let Some(rest) = lower.strip_prefix(family) else {
            return false;
        };
        // An optional hyphen or `v`, then the number itself.
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let rest = rest
            .strip_prefix('v')
            .filter(|r| r.bytes().next().is_some_and(|b| b.is_ascii_digit()))
            .unwrap_or(rest);
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits == 0 || digits > 5 {
            return false;
        }
        let mut rest = &rest[digits..];
        // A short tail glued to the number: `argon2id`,
        // `utf8mb4`, `sha256sum`, `md5sess`.
        let letters = rest
            .find(|c: char| !c.is_ascii_lowercase())
            .unwrap_or(rest.len());
        if letters > 4 {
            return false;
        }
        rest = &rest[letters..];
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits > 2 {
            return false;
        }
        rest = &rest[digits..];
        // Further segments stay short whatever they hold.
        while let Some(after) = rest.strip_prefix(['-', '.']) {
            let end = after.find(['-', '.']).unwrap_or(after.len());
            let segment = &after[..end];
            let split = segment
                .find(|c: char| c.is_ascii_digit())
                .unwrap_or(segment.len());
            let (head, tail) = segment.split_at(split);
            if segment.is_empty()
                || !segment.bytes().all(|b| b.is_ascii_alphanumeric())
                || head.len() > 8
                || !head.bytes().all(|b| b.is_ascii_lowercase())
                || !(tail.is_empty() || bounded_digits(tail, 4))
            {
                return false;
            }
            rest = &after[end..];
        }
        rest.is_empty()
    })
}

/// An architecture, in the spellings builds write one:
/// `x86_64`, `aarch64`, `armv7l`, `ppc64le`, `s390x`,
/// `riscv64`. The set is finite the way the families are, and
/// naming it keeps a short alnum secret from becoming one.
fn architecture_word(lower: &str) -> bool {
    matches!(
        lower,
        "x86_64"
            | "x86-64"
            | "amd64"
            | "arm64"
            | "aarch64"
            | "armv7l"
            | "armv6l"
            | "armhf"
            | "armel"
            | "ppc64le"
            | "ppc64"
            | "s390x"
            | "riscv64"
            | "riscv32"
            | "mips64"
            | "mips"
            | "loong64"
            | "loongarch64"
            | "i386"
            | "i686"
            | "x86"
            | "x64"
            | "arm"
            | "sparc64"
            | "m68k"
            | "sh4"
            | "wasm32"
            | "wasm64"
            | "alpha"
            | "hppa"
            | "xtensa"
            | "arc"
            | "csky"
            | "openrisc"
            | "nios2"
            | "microblaze"
            | "arm64v8"
            | "x86_64_v2"
            | "x86_64_v3"
    )
}

/// A known program, runtime or distribution with its release
/// glued on: `ubuntu2204`, `python312`, `alpine319`,
/// `kubectl129`, `nginx125`. The name is finite the way the
/// families are, because three or four bare digits behind any
/// word at all are what `hunter123` is, and the release stays
/// short, so `python123456` doesn't ride along. The shape test
/// replaced a distribution list without keeping this part of
/// it, which made the spellings that list had always run refuse
/// beside the suffixed tags the shapes freed.
fn runtime_word(lower: &str) -> bool {
    const RUNTIMES: &[&str] = &[
        "ubuntu",
        "debian",
        "fedora",
        "centos",
        "alpine",
        "arch",
        "gentoo",
        "opensuse",
        "rhel",
        "windows",
        "macos",
        "python",
        "node",
        "golang",
        "ruby",
        "php",
        "rust",
        "java",
        "kotlin",
        "scala",
        "perl",
        "lua",
        "erlang",
        "elixir",
        "haskell",
        "dotnet",
        "nginx",
        "apache",
        "postgres",
        "postgresql",
        "mysql",
        "mariadb",
        "mongodb",
        "redis",
        "kafka",
        "spark",
        "hadoop",
        "airflow",
        "elasticsearch",
        "opensearch",
        "cassandra",
        "rabbitmq",
        "django",
        "flask",
        "rails",
        "laravel",
        "symfony",
        "angular",
        "react",
        "vue",
        "svelte",
        "nextjs",
        "nuxt",
        "gatsby",
        "hugo",
        "jekyll",
        "wordpress",
        "sqlite",
        "openssl",
        "glibc",
        "musl",
        "busybox",
        "systemd",
        "kernel",
        "linux",
        "freebsd",
        "openbsd",
        "netbsd",
    ];
    PROGRAMS.iter().chain(RUNTIMES).any(|name| {
        lower
            .strip_prefix(name)
            .is_some_and(|rest| bounded_digits(rest, 4))
    })
}

/// Letters written the way a name is: lowercase, shouting,
/// capitalised or CamelCase, with an acronym allowed where
/// names put one, at the start or the end. A capital cluster in
/// the middle is what base64 carries and a name ordinarily
/// doesn't, which is the line between `PostgreSQL` or
/// `XMLHttpRequest` and `dXNlcjpwYXNz`.
fn identifier_letters(s: &str) -> bool {
    if s.is_empty() || s.len() > 21 || !s.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let bytes = s.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_uppercase() {
            let start = at;
            while at < bytes.len() && bytes[at].is_ascii_uppercase() {
                at += 1;
            }
            if at - start > 1 && start > 0 && at < bytes.len() {
                return false;
            }
        } else {
            at += 1;
        }
    }
    true
}

/// One component of a name: a word, a word with a short number
/// glued to it (`openssl3`, `ubuntu22`, `response2024`), a
/// number with a unit (`64bit`, `1080p`), or the short
/// letter-digit-letter shapes code writes (`b64encode`,
/// `a11y`, `arm64v8`). `structured` says the component stands
/// where a filename, a tag or a key puts one, and there a stem
/// may carry three or four digits, because `test123.py` and
/// `backup2024.tar` are what files look like; standing bare,
/// `abc123` keeps refusing beside `openssl3`, since two digits
/// or a year is what a bare name ordinarily ends in. A long
/// word carrying a digit isn't one either way, which is what
/// keeps `syntheticsecret1` shaped however it's punctuated.
fn plain_component(s: &str, structured: bool) -> bool {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if family_word(&lower) || architecture_word(&lower) || runtime_word(&lower) {
        return true;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return bounded_digits(s, 4);
    }
    // The runs of letters and digits, in order.
    let mut runs: Vec<(bool, &str)> = Vec::new();
    let mut at = 0;
    while at < s.len() {
        let digit = s.as_bytes()[at].is_ascii_digit();
        let end = s[at..]
            .find(|c: char| c.is_ascii_digit() != digit)
            .map_or(s.len(), |e| at + e);
        runs.push((digit, &s[at..end]));
        at = end;
    }
    let letters_ok = |t: &str, max: usize| t.len() <= max && identifier_letters(t);
    match runs.as_slice() {
        // A bare long word stays shaped, while a key, a stem or
        // a suffix may be one (`StrictHostKeyChecking=no`).
        [(false, word)] => identifier_letters(word) && (structured || word.len() < 24),
        [(false, word), (true, digits)] => {
            letters_ok(word, 14)
                && (digits.len() <= 2
                    || year_digits(digits)
                    || date_digits(digits)
                    || (structured && digits.len() <= 4 && word.len() >= 4))
        }
        [(true, digits), (false, word)] => {
            // `64bit`, `3d`, `1080p`, `2fa`; a longer word behind
            // several digits is a value that starts with one.
            letters_ok(word, 8) && (digits.len() <= 2 || (digits.len() <= 4 && word.len() == 1))
        }
        [(false, head), (true, digits), (false, tail)] => {
            // The tail stays lowercase, because code writes
            // `b64encode` and `a11y` that way while base64 with
            // a digit in it (`U0VDUkVU`) doesn't.
            s.len() <= 12
                && digits.len() <= 3
                && letters_ok(head, 8)
                && tail.len() <= 8
                && tail.bytes().all(|b| b.is_ascii_lowercase())
                && (head.len() <= 2 || tail.len() <= 2)
        }
        [(false, head), (true, first), (false, middle), (true, last)] => {
            s.len() <= 10
                && first.len() <= 2
                && last.len() <= 2
                && letters_ok(head, 8)
                && middle.len() <= 2
                && middle.bytes().all(|b| b.is_ascii_lowercase())
        }
        _ => false,
    }
}

/// Hyphen and underscore segments, each plain on its own:
/// `slim-bookworm`, `cp-kafka`, `build-20240115`,
/// `my_long_configuration_key`. One shaped segment settles the
/// whole thing, since `FAKE-SYNTH-123456` is two plain words
/// and six digits.
fn plain_segments(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.split(['-', '_'])
            .all(|segment| plain_component(segment, true))
}

/// Dotted parts, each plain: a filename (`script2.py`,
/// `backup2024.tar.gz`, `app.min.js`), a host
/// (`api.example.com`) and a code path (`base64.b64encode`,
/// `os.environ`) are one shape here, and a shaped stem or
/// extension loses it.
fn plain_dotted(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.split('.').count() <= 8 && s.split('.').all(plain_segments)
}

/// A key or a name: dotted and segmented, with bracketed
/// sub-keys where a parameter writes them (`nested[key]`,
/// `key[0]`).
fn plain_name(s: &str) -> bool {
    let Some(open) = s.find('[') else {
        return plain_dotted(s);
    };
    if !plain_dotted(&s[..open]) {
        return false;
    }
    let mut rest = &s[open..];
    while !rest.is_empty() {
        let Some((inside, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) else {
            return false;
        };
        if !inside.is_empty() && !plain_dotted(inside) {
            return false;
        }
        rest = after;
    }
    true
}

/// Mixed-case base64 with no digit in it, which is the spelling
/// the digit question can't see. A name puts an acronym at an
/// end, so a capital cluster in the middle is most of the
/// answer; one cluster alone isn't, because `MySQLClient`
/// carries one too, and there the consonant run base64 writes
/// (`pbg`, `lcjpw`) or a second cluster decides. A `+` inside
/// is the alphabet itself talking. Base64 that happens to
/// read as a CamelCase name travels, which is the stated price
/// of `GitHubActions` running.
fn mixed_case_base64(s: &str) -> bool {
    if s.len() < 8
        || !s.bytes().all(|b| b.is_ascii_alphabetic() || b == b'+')
        || s.bytes().filter(|b| b.is_ascii_uppercase()).count() < 2
        || s.bytes().filter(|b| b.is_ascii_lowercase()).count() < 2
        || identifier_letters(s)
    {
        return false;
    }
    if s.contains('+') {
        return !s.starts_with('+') && !s.ends_with('+');
    }
    let bytes = s.as_bytes();
    let mut clusters = 0;
    let mut consonant_run = false;
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        if bytes[at].is_ascii_uppercase() {
            while at < bytes.len() && bytes[at].is_ascii_uppercase() {
                at += 1;
            }
            if at - start > 1 && start > 0 && at < bytes.len() {
                clusters += 1;
            }
        } else {
            while at < bytes.len() && bytes[at].is_ascii_lowercase() {
                at += 1;
            }
            consonant_run = consonant_run
                || (at - start >= 3
                    && !s[start..at]
                        .bytes()
                        .any(|b| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')));
        }
    }
    clusters >= 2 || consonant_run || (clusters >= 1 && s.len() % 4 == 0 && s.len() <= 12)
}

/// An atom ordinary command and version text writes, however
/// shaped the general test finds a digit in it. A listed program
/// is the clearest case — `python3` stood in [`PROGRAMS`] and
/// still refused beside a credential, because the flag exemption
/// never got to help a program that was itself shaped — and its
/// neighbours are shapes rather than a longer vocabulary: a
/// release carrying a plain suffix (`python:3.12-slim`,
/// `postgres:16.2-alpine3.19`), a filename with a digit in its
/// stem (`script2.py`, `backup2024.tar`), an architecture, a
/// family with its number, and a runtime with its release glued
/// on (`openssl3`, `sqlite3`, `ubuntu22`).
///
/// Both sides of every punctuation mark answer, because judging
/// one was the whole bug in the other direction. An assignment
/// used to be ordinary when its value was plain, whatever the
/// key was, and a tag when its tag was a release, whatever the
/// name was, so `FAKE-…=no`, `FAKE-…:20` and `abc123456:20`
/// travelled beside a credential, in a comment and a header
/// included, while the same value without the punctuation
/// refused. The exemptions were also cut to the examples
/// somebody had named, which is why the suffixed tag most people
/// paste still refused. Now the key and the value, the name and
/// the tag, and every segment of a dotted or hyphenated name
/// meet the same plain-component test, and a value meets the
/// shaped test itself, so a plain key shelters nothing shaped
/// and a shaped key is sheltered by nothing plain.
fn ordinary_atom(w: &str, lower: &str) -> bool {
    if PROGRAMS.contains(&lower) || family_word(lower) || architecture_word(lower) {
        return true;
    }
    // `key=value`, both sides: `--jobs=4`,
    // `StrictHostKeyChecking=no`, `--output=response2024.json`
    // and `tar --file=backup2024.tar` are settings, while
    // `FAKE-…=no` is a shaped key and `make FOO=FAKE-…` a shaped
    // value. Nested assignments walk rather than recurse, so
    // a long `a=a=a=…` atom costs its length once, and only the
    // final value meets the shaped test.
    if w.contains('=') {
        let mut rest = w;
        while let Some((key, value)) = rest.split_once('=') {
            if value.is_empty() || !(key.is_empty() || plain_name(key)) {
                return false;
            }
            rest = value;
        }
        return !strong_shaped_atom(rest);
    }
    // An image or runtime tag, a host and its port, or a file and
    // its line: the name is a name and the tag is a release, a
    // plain word, or a release with plain suffixes behind it,
    // build metadata included. A colon with a shaped word on
    // either side of it isn't a tag.
    if let Some((name, tag)) = w.rsplit_once(':') {
        return plain_name(name)
            && !tag.is_empty()
            && tag.len() <= 64
            && tag.split('+').all(plain_dotted);
    }
    if w.contains('.') {
        // A filename, a host or a code path, where something
        // alphabetical stands behind the last dot.
        let tail = w.rsplit_once('.').map_or("", |(_, tail)| tail);
        // A hyphenated release too (`chart-1.2.3`,
        // `my-app-2024.01`), where the number stands in a
        // segment of its own rather than glued to a word.
        let hyphenated_release = w.split_once('.').is_some_and(|(head, _)| {
            head.rsplit_once(['-', '_']).is_some_and(|(_, part)| {
                !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
            })
        });
        if (tail.bytes().any(|b| b.is_ascii_alphabetic()) || hyphenated_release) && plain_dotted(w)
        {
            return true;
        }
        // A release glued to a short word or a listed program:
        // `http1.1`, `tlsv1.3`, `python3.12`, `terraform1.5`.
        // The head stays short and unhyphenated on purpose,
        // because a long or hyphenated word with a dotted number
        // behind it (`syntheticsecret1.2`, `abc-defghij1.2`,
        // `elasticsearch8.11`) isn't a version flag anyone
        // writes, and the last of those is the price.
        let split = w.find(|c: char| c.is_ascii_digit()).unwrap_or(w.len());
        let (head, tail) = w.split_at(split);
        return !head.is_empty()
            && identifier_letters(head)
            && (head.len() <= 10 || PROGRAMS.contains(&head.to_ascii_lowercase().as_str()))
            && tail.contains('.')
            && tail.split('.').count() <= 4
            && tail.split('.').all(|part| bounded_digits(part, 4));
    }
    if w.contains(['-', '_']) {
        // A family already answered above with its own segments;
        // what stands here is a hyphenated name, a build or a
        // long key, each segment plain on its own.
        return architecture_word(lower) || plain_segments(w);
    }
    plain_component(w, false)
}

/// What may introduce the next real field behind a value.
///
/// A config line's comma introduces one (`{token: expired, sha:
/// abc123456}` puts the shaped word under its own name), while a
/// query's comma before a colon doesn't (`user?token=expired,x:…`
/// is one parameter value), a scheme's value isn't a field list at
/// all bar the URL query and parameters that follow a curl snippet,
/// and an error message or a comment holds no fields however its
/// punctuation reads. A comment hasn't introduced a field in any
/// of them, which is the part the old segment reader got wrong: it
/// cut at any later assignment a separator stood in front of, so
/// `token: expired # rotated, old: FAKE-…` ran and landed in the
/// audit because ordinary comment punctuation invented the field.
#[derive(Clone, Copy, PartialEq)]
enum Trailing {
    Config,
    Params,
    Scheme,
    Whole,
}

/// What one text holds, read once so that every value on a long
/// line can ask what stands behind it without rereading the line:
/// the atoms shaped like a credential, the words that merely look
/// like values, the comment spans in every marker, and the
/// assignments a separator introduces. The readers used to bound
/// a trailing segment at 2,048 bytes instead, and that bound did
/// two kinds of harm at once — a shaped word after a long comment
/// travelled in a config line the guide says is read whole, while
/// every five-byte `${x:?` opening still paid for a 2,048-byte
/// segment and an assignments pass over it. An index removes the
/// bound and the constant together, because a query here is a
/// binary search and the at most two atoms its ends clip, with
/// each clipped range answered once however many queries share
/// it. That last clause carries real weight: thousands of
/// `${x:?` openings share one close, so a long unbroken atom in
/// front of that close is the clipped tail of every one of them,
/// and judging it per query made an 80 KB body cost seven
/// seconds where the spaced spelling took sixty milliseconds.
///
/// `work` counts what the passes and queries examine, so a test
/// can hold a sweep to its length with the trailing work inside
/// the count rather than beside it. A slice one reader question
/// reads is charged at its width, however many fixed passes
/// that question makes over it — a shape predicate walks its
/// atom several times, and `prefix_class` asks several things
/// of a bounded prefix — while a binary search or a list item
/// visited is one unit per step or item. The build charges its
/// real passes rather than a flat multiple of the length, the
/// variable sweep inside [`line_assignments`] included, because
/// a fiat charge is exactly where a square can hide inside an
/// index build. The container and anchor passes the index shares
/// charge it too, because those were the squares hiding beside
/// it: a line of credential keys inside one container, and a line
/// of anchors in front of one value. What the counter still
/// doesn't see is the readers around the index: the scheme and
/// spaced-name line readers, the value questions beside their
/// trailing queries and their shared passes, and everything a
/// whole call does before and after one line's index.
struct LineIndex<'a> {
    text: &'a str,
    assignments: Vec<LineAssignment<'a>>,
    strong: Vec<(usize, usize)>,
    shaped: Vec<(usize, usize)>,
    comments: Vec<(usize, usize)>,
    /// (atom start, atom end, comment start, comment end) for
    /// every shaped atom a comment holds, merged once here so a
    /// value can ask about its line's trailing comment with a
    /// binary search rather than a walk over every later one.
    comment_strong: Vec<(usize, usize, usize, usize)>,
    /// Every newline's byte, so a line's end is a search rather
    /// than a scan of the suffix behind each value.
    breaks: Vec<usize>,
    /// Every `}` byte, so a variable error message finds its close
    /// by search rather than by reading the suffix behind every
    /// unclosed opening on a line.
    closes: Vec<usize>,
    /// (separator byte, key start, separator, assignment byte,
    /// whether the key stood in quotes)
    cuts: Vec<(usize, usize, u8, u8, bool)>,
    /// The cuts each mode counts as a field no comment holds, as
    /// (separator byte, key start), decided once at build time in
    /// [`Trailing`] order bar `Whole`. A segment query used to
    /// walk every later cut that wasn't a field for its mode, so
    /// clean Digest pairs and token fields in front of a comment
    /// full of cuts each cost their square; with the answer
    /// pre-decided, the query is one binary search.
    field_cuts: [Vec<(usize, usize)>; 3],
    /// Every atom boundary and every word boundary, as (byte,
    /// width), so a query finds the atoms its ends clip by search
    /// rather than by scanning to the next boundary — that scan
    /// alone re-read a shared long atom once per query, before
    /// the shape question even started.
    atom_boundaries: Vec<(usize, usize)>,
    word_boundaries: Vec<(usize, usize)>,
    /// The runs of characters each shape predicate's trim would
    /// keep, in trim order: an atom's punctuation, then a word's
    /// quotes and its punctuation behind them. A clipped range
    /// finds the core its predicate judges by searching these,
    /// because trimming the range itself is a scan of it, and
    /// every assignment inside an excused container asks about a
    /// different length of the same run of closing braces.
    trim_runs: [Vec<(usize, usize)>; 3],
    /// Clipped answers already given, atoms first and words
    /// second, keyed by the trimmed core judged. The shape
    /// question itself doesn't move: a range meets the same
    /// predicate it always met, on the same core that predicate
    /// would have trimmed it to, and ranges that differ only in
    /// the furniture at their ends share that core's answer.
    clipped: std::cell::RefCell<[std::collections::HashMap<(usize, usize), bool>; 2]>,
    /// Where the first tight `=` assignment stands, if any.
    /// `prefix_class` asks whether one stands in front of a
    /// credential key, and walking every earlier assignment per
    /// key made repeated token fields cost their square whenever
    /// no tight `=` had appeared — or whenever the first one
    /// stood late, behind thousands of colon fields.
    first_tight: Option<usize>,
    /// The containers and anchor chains this text's readers have
    /// already settled, as [`ValueCache`] explains.
    values: ValueCache,
    work: std::cell::Cell<usize>,
}

/// Whether one cut is a field for `mode`, before the comment
/// question. The mode's own rule stands here alone, so the build
/// can decide every cut once and a query never re-judges one.
fn cut_is_field(mode: Trailing, separator: u8, assignment: u8, quoted: bool) -> bool {
    match mode {
        Trailing::Config => separator != b'#',
        // A parameter list: `=` assignments a separator
        // introduces, and a quoted key, which is JSON standing
        // in a query rather than a colon in a value.
        Trailing::Params => {
            (assignment == b'=' && matches!(separator, b',' | b';' | b'&' | b'|' | b'?' | b'#'))
                || (quoted && assignment == b':')
        }
        // A curl snippet's address and a header's parameters are
        // real; a comma or a colon behind a scheme's value names
        // no field.
        Trailing::Scheme => {
            (assignment == b'=' && matches!(separator, b'?' | b'&' | b';'))
                || (quoted && assignment == b':')
        }
        Trailing::Whole => false,
    }
}

impl<'a> LineIndex<'a> {
    fn new(text: &'a str) -> Self {
        let mut index = Self::atoms_with(text, true);
        // The build's own passes, charged as they run. This used
        // to be a flat `text.len() * 2` for the two readers below,
        // and one of them runs the variable sweep itself, so the
        // fiat could hide the sweep's whole cost — square and
        // all, in the round where it had one — inside a build a
        // test called linear.
        let mut build_work = 0;
        index.assignments = line_assignments_work(text, &mut build_work);
        index.comments = comment_spans_work(text, &mut build_work);
        index.work.set(index.work.get() + build_work);
        index.work.set(index.work.get() + index.assignments.len());
        index.first_tight = index
            .assignments
            .iter()
            .position(|a| a.tight && text.as_bytes()[a.sep_at] == b'=');
        // Both lists stand in order, so one merge names every
        // shaped atom a comment holds. An atom a marker clips
        // answers as clipped, because a tight marker isn't an
        // atom boundary in every spelling: `}<!--FAKE-…-->`,
        // `}(*FAKE-…*)`, `}%FAKE-…` and `}--FAKE-…` all stand in
        // the atom the flow mapping opened, and wanting the atom
        // whole inside the comment left exactly those spellings
        // travelling with the value in the audit. The merge stays
        // one pass: the comment pointer only moves forward, each
        // atom looks at the comments that overlap it and the
        // first that doesn't, and the clipped ranges a shape
        // question reads don't overlap each other, since comments
        // don't and atoms don't. The counter charges the two
        // lists, one for each overlap, and the clipped width
        // wherever a clipped atom met the shape question.
        index
            .work
            .set(index.work.get() + index.strong.len() + index.comments.len());
        let mut clipped_work = 0;
        let mut comment_strong = Vec::new();
        let mut span_at = 0;
        for (from, to) in &index.strong {
            while index
                .comments
                .get(span_at)
                .is_some_and(|(_, end)| end <= from)
            {
                span_at += 1;
            }
            for (comment_from, comment_to) in &index.comments[span_at..] {
                if comment_from >= to {
                    break;
                }
                clipped_work += 1;
                let clipped = (*from.max(comment_from), *to.min(comment_to));
                if clipped.0 < clipped.1 {
                    let shaped = if clipped == (*from, *to) {
                        true
                    } else {
                        clipped_work += clipped.1 - clipped.0;
                        strong_shaped_atom(&text[clipped.0..clipped.1])
                    };
                    if shaped {
                        comment_strong.push((clipped.0, clipped.1, *comment_from, *comment_to));
                    }
                }
            }
        }
        index.comment_strong = comment_strong;
        index.work.set(index.work.get() + clipped_work);
        // The cuts, with the trim and each comment search charged
        // as they run. Reading back through ended comments costs
        // a search per comment skipped rather than the comment
        // itself, and the chains different keys read back through
        // don't overlap, because a key's own letters stand
        // between one chain and the next.
        let mut cut_work = index.assignments.len();
        let mut cuts = Vec::new();
        for assignment in &index.assignments {
            // A shaped key hasn't introduced a field. The atom
            // test judges both sides of its punctuation now, and
            // a comma in front of `FAKE-…:20` would otherwise
            // invent the field the comment reader refuses to
            // invent, leaving the shaped key outside the segment
            // its credential answers for. A plain key keeps its
            // bargain, `sha: abc123456` and `thing123: x`
            // included, and a key nobody can shape (`$sha`, a
            // quoted bracket) stays a field as it did.
            cut_work += assignment.key.len();
            let key = assignment.key.trim_start_matches(['$', '+']);
            if !plain_name(key) && strong_shaped_atom(key) {
                continue;
            }
            let trim = |end: usize| {
                text[..end]
                    .trim_end_matches(|c: char| spacing_char(c) || matches!(c, '"' | '\'' | '`'))
                    .len()
            };
            let mut end = trim(assignment.key_start);
            cut_work += assignment.key_start - end;
            // Whether the key itself stood in quotes, asked before
            // any comment comes off: a quote inside a comment
            // between the separator and the key isn't the key's.
            let quoted = text[end..assignment.key_start].contains(['"', '\'', '`']);
            // A comment that ended between the separator and the
            // key hasn't taken the separator with it.
            // `{token: expired, /* build */ sha: ...}` is the
            // ordinary JS and JSONC placement, and reading back
            // through spacing and quotes alone found the closer
            // where a separator belonged, so the field behind a
            // closed block refused while the comment before its
            // comma ran. Read back through every ended comment, a
            // line comment that ended at its newline included,
            // however many stand in a row. What a comment holds
            // still answers, because the segment runs through it
            // to the key and a shaped word inside it stands in
            // the segment; a comment that never ended holds the
            // key itself, and the field cuts below won't take a
            // field from inside one.
            loop {
                cut_work += (index.comments.len() + 1).ilog2() as usize + 1;
                let upto = index.comments.partition_point(|(_, to)| *to <= end);
                match upto.checked_sub(1).and_then(|at| index.comments.get(at)) {
                    Some((from, to)) if *to == end => {
                        let trimmed = trim(*from);
                        cut_work += from - trimmed;
                        end = trimmed;
                    }
                    _ => break,
                }
            }
            cut_work += 1;
            let before = &text[..end];
            let Some(separator) = before.as_bytes().last().copied() else {
                continue;
            };
            if matches!(
                separator,
                b',' | b';' | b'&' | b'|' | b'?' | b'{' | b'[' | b'(' | b'}' | b']' | b')' | b'#'
            ) {
                cuts.push((
                    before.len() - 1,
                    assignment.key_start,
                    separator,
                    text.as_bytes()[assignment.sep_at],
                    quoted,
                ));
            }
        }
        index.cuts = cuts;
        index.work.set(index.work.get() + cut_work);
        // Which cuts are fields, per mode, with the comment
        // question asked once per cut rather than once per query
        // that walks past it. The comment searches charge
        // themselves through `in_comment`, the way a query's did.
        for at in 0..index.cuts.len() {
            let (sep_at, key_start, separator, assignment, quoted) = index.cuts[at];
            index.work.set(index.work.get() + 1);
            if index.in_comment(sep_at) || index.in_comment(key_start) {
                continue;
            }
            for (slot, mode) in [Trailing::Config, Trailing::Params, Trailing::Scheme]
                .into_iter()
                .enumerate()
            {
                if cut_is_field(mode, separator, assignment, quoted) {
                    index.field_cuts[slot].push((sep_at, key_start));
                }
            }
        }
        index
    }

    /// The shaped atoms alone, for a sweep whose questions hold no
    /// fields: an error message is one message however many
    /// openings share its close, so it needs no cuts and no
    /// comments, and building them would ask the assignments
    /// reader for the very sweep that's calling.
    fn atoms(text: &'a str) -> Self {
        Self::atoms_with(text, false)
    }

    fn atoms_with(text: &'a str, words: bool) -> Self {
        let mut strong = Vec::new();
        let mut shaped = Vec::new();
        let mut breaks = Vec::new();
        let mut closes = Vec::new();
        let mut atom_boundaries = Vec::new();
        let mut word_boundaries = Vec::new();
        let mut atom = None;
        let mut word = None;
        let mut trim_runs: [Vec<(usize, usize)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut trim_open: [Option<usize>; 3] = [None, None, None];
        let mut examined = text.len();
        let finish = |at: usize,
                      atom: &mut Option<usize>,
                      word: &mut Option<usize>,
                      strong: &mut Vec<(usize, usize)>,
                      shaped: &mut Vec<(usize, usize)>,
                      examined: &mut usize,
                      spacing: bool| {
            if let Some(start) = atom.take() {
                *examined += at - start;
                if strong_shaped_atom(&text[start..at]) {
                    strong.push((start, at));
                }
            }
            if spacing && words {
                if let Some(start) = word.take() {
                    // The word's own bytes were counted with its
                    // atoms; its shape question reads it once more.
                    *examined += at - start;
                    if credential_shaped_word(text[start..at].trim_matches(['"', '\'', '`'])) {
                        shaped.push((start, at));
                    }
                }
            }
        };
        for (at, c) in text.char_indices() {
            // The build already reads every character, so the trim
            // runs ride this pass inside the width it charged.
            for (slot, trims) in [strong_trim_char, quote_trim_char, word_trim_char]
                .into_iter()
                .enumerate()
            {
                if trims(c) {
                    if let Some(start) = trim_open[slot].take() {
                        trim_runs[slot].push((start, at));
                    }
                } else {
                    trim_open[slot].get_or_insert(at);
                }
            }
            if matches!(c, '\n' | '\r') {
                breaks.push(at);
            }
            if c == '}' {
                closes.push(at);
            }
            if spacing_char(c) {
                atom_boundaries.push((at, c.len_utf8()));
                word_boundaries.push((at, c.len_utf8()));
                finish(
                    at,
                    &mut atom,
                    &mut word,
                    &mut strong,
                    &mut shaped,
                    &mut examined,
                    true,
                );
            } else if matches!(c, ',' | ';' | '|' | '&' | '?' | '/' | '@' | '\\' | '#') {
                atom_boundaries.push((at, c.len_utf8()));
                finish(
                    at,
                    &mut atom,
                    &mut word,
                    &mut strong,
                    &mut shaped,
                    &mut examined,
                    false,
                );
                word.get_or_insert(at);
            } else {
                atom.get_or_insert(at);
                word.get_or_insert(at);
            }
        }
        finish(
            text.len(),
            &mut atom,
            &mut word,
            &mut strong,
            &mut shaped,
            &mut examined,
            true,
        );
        for slot in 0..3 {
            if let Some(start) = trim_open[slot].take() {
                trim_runs[slot].push((start, text.len()));
            }
        }
        Self {
            text,
            assignments: Vec::new(),
            strong,
            shaped,
            comments: Vec::new(),
            comment_strong: Vec::new(),
            breaks,
            closes,
            cuts: Vec::new(),
            field_cuts: [Vec::new(), Vec::new(), Vec::new()],
            atom_boundaries,
            word_boundaries,
            trim_runs,
            clipped: std::cell::RefCell::new([
                std::collections::HashMap::new(),
                std::collections::HashMap::new(),
            ]),
            first_tight: None,
            values: ValueCache::default(),
            work: std::cell::Cell::new(examined),
        }
    }

    fn offset(&self, slice: &str) -> Option<usize> {
        let start = (slice.as_ptr() as usize).checked_sub(self.text.as_ptr() as usize)?;
        (start <= self.text.len() && start + slice.len() <= self.text.len()).then_some(start)
    }

    fn shared(&self) -> SharedValues<'_> {
        SharedValues {
            text: self.text,
            cache: &self.values,
            work: &self.work,
        }
    }

    /// The first line break at or after `at`, or the text's end.
    /// The index recorded every break in its build, so cutting a
    /// value's line is a search rather than a scan of the suffix
    /// behind it — that scan, at every separator in a long
    /// endpoint with no newline in it, was a square the index
    /// counter couldn't see.
    fn line_end(&self, at: usize) -> usize {
        self.note_search(self.breaks.len());
        self.breaks
            .get(self.breaks.partition_point(|break_at| *break_at < at))
            .copied()
            .unwrap_or(self.text.len())
    }

    fn note_search(&self, len: usize) {
        self.work
            .set(self.work.get() + (len + 1).ilog2() as usize + 1);
    }

    fn in_comment(&self, at: usize) -> bool {
        self.note_search(self.comments.len());
        let upto = self.comments.partition_point(|(start, _)| *start <= at);
        upto > 0 && at < self.comments[upto - 1].1
    }

    /// Where the value's segment ends: the next assignment the
    /// mode counts as a field, provided no comment holds it. A
    /// line comment runs to its newline and a block comment to its
    /// closer, so `expired /* note */, sha: …` still finds its
    /// field while nothing behind a `#` on the line can be one.
    fn segment_end(&self, start: usize, end: usize, mode: Trailing) -> usize {
        let slot = match mode {
            Trailing::Config => 0,
            Trailing::Params => 1,
            Trailing::Scheme => 2,
            Trailing::Whole => return end,
        };
        // The build already decided which cuts are fields for
        // this mode and which a comment holds, so the query
        // doesn't walk the ones that aren't. At most one field
        // cut can straddle `end` with its key past it, because
        // the next cut's separator stands after that key's
        // letters, so this loop looks at a cut or two rather
        // than at the suffix.
        let cuts = &self.field_cuts[slot];
        self.note_search(cuts.len());
        let first = cuts.partition_point(|(sep, _)| *sep < start);
        for (sep_at, key_start) in &cuts[first..] {
            self.work.set(self.work.get() + 1);
            if *sep_at >= end {
                break;
            }
            if *key_start <= end {
                return *key_start;
            }
        }
        end
    }

    /// The core `from..to` keeps after the trims in `slots`, in
    /// order, found by searching the runs the build recorded. The
    /// order matters for a word, whose quotes come off before its
    /// punctuation, so `,\"x\",` keeps its quotes exactly as the
    /// predicate kept them. An empty core answers as the empty
    /// range the predicate would have judged.
    fn trimmed_core(&self, slots: &[usize], from: usize, to: usize) -> (usize, usize) {
        let (mut from, mut to) = (from, to);
        for slot in slots {
            if from >= to {
                return (to, to);
            }
            let trims = [strong_trim_char, quote_trim_char, word_trim_char][*slot];
            // A short range is cheaper to trim than to search for,
            // and thousands of openings clipping a few bytes apiece
            // shouldn't pay a search depth each for them.
            if to - from <= 64 {
                self.work.set(self.work.get() + (to - from));
                let range = &self.text[from..to];
                let core = range.trim_matches(trims);
                from += core.as_ptr() as usize - range.as_ptr() as usize;
                to = from + core.len();
                continue;
            }
            let runs = &self.trim_runs[*slot];
            if self.text[from..to].chars().next().is_some_and(trims) {
                self.note_search(runs.len());
                let first = runs.partition_point(|(_, run_end)| *run_end <= from);
                let Some((run_start, _)) =
                    runs.get(first).copied().filter(|(start, _)| *start < to)
                else {
                    return (to, to);
                };
                from = run_start;
            }
            if from < to && self.text[from..to].chars().next_back().is_some_and(trims) {
                self.note_search(runs.len());
                let upto = runs.partition_point(|(run_start, _)| *run_start < to);
                if upto == 0 {
                    return (to, to);
                }
                to = runs[upto - 1].1.max(from);
            }
        }
        if from >= to {
            (to, to)
        } else {
            (from, to)
        }
    }

    /// Whether a span from `spans` stands shaped inside the
    /// interval, the two spans its ends may clip judged as
    /// clipped, since a query that starts or ends inside an atom
    /// can't lean on the whole atom's answer either way.
    fn any_shaped(
        &self,
        spans: &[(usize, usize)],
        boundaries: &[(usize, usize)],
        cache: usize,
        start: usize,
        end: usize,
        clipped: fn(&str) -> bool,
    ) -> bool {
        if start >= end {
            return false;
        }
        // Atoms first and words second, in the cache's own order:
        // an atom's punctuation, then a word's quotes and the
        // punctuation behind them.
        let trims: &[usize] = if cache == 0 { &[0] } else { &[1, 2] };
        self.note_search(spans.len());
        let first = spans.partition_point(|(_, at)| *at <= start);
        for (from, to) in spans.get(first..).unwrap_or(&[]) {
            self.work.set(self.work.get() + 1);
            if *from >= end {
                break;
            }
            if *from >= start && *to <= end {
                return true;
            }
        }
        // The clipped ends, found by search and judged once per
        // trimmed core. Scanning to the next boundary and then
        // judging the range, both per query, is what made one
        // long atom quadratic: it's true that a clean suffix
        // costs its first atom rather than itself, and that's
        // exactly the problem when thousands of openings share
        // one atom. Caching the exact range wasn't enough either,
        // because each assignment inside an excused container
        // asks about a different length of the same closing
        // braces, and the predicate trimmed every one of them
        // before it could say there was nothing there. The core
        // comes from a search now, so those ranges share an
        // empty core, and a shaped word behind the braces is one
        // core however many braces stand in front of it. The
        // predicate doesn't change, so a shaped atom answers the
        // same at its start, its middle and its end.
        self.note_search(boundaries.len());
        self.note_search(boundaries.len());
        let first = boundaries.partition_point(|(at, _)| *at < start);
        let upto = boundaries.partition_point(|(at, _)| *at < end);
        let head_end = boundaries
            .get(first)
            .map(|(at, _)| *at)
            .filter(|at| *at < end)
            .unwrap_or(end);
        let tail_start = if upto > first {
            let (at, width) = boundaries[upto - 1];
            at + width
        } else {
            start
        };
        for (at, (from, to)) in [(start, head_end), (tail_start, end)]
            .into_iter()
            .enumerate()
        {
            // One atom holding the whole interval clips to the same
            // range at both ends, which is one question rather
            // than two.
            if from >= to || (at == 1 && (from, to) == (start, head_end)) {
                continue;
            }
            let (from, to) = self.trimmed_core(trims, from, to);
            if from >= to {
                continue;
            }
            self.work.set(self.work.get() + 1);
            // A short range is cheaper to judge again than to
            // look up, and judging it per query stays bounded by
            // that same short width.
            let held = (to - from > 64)
                .then(|| self.clipped.borrow()[cache].get(&(from, to)).copied())
                .flatten();
            let answer = match held {
                Some(answer) => answer,
                None => {
                    self.work.set(self.work.get() + (to - from));
                    let answer = clipped(&self.text[from..to]);
                    if to - from > 64 {
                        self.clipped.borrow_mut()[cache].insert((from, to), answer);
                    }
                    answer
                }
            };
            if answer {
                return true;
            }
        }
        false
    }

    fn strong_in(&self, start: usize, end: usize) -> bool {
        self.any_shaped(
            &self.strong,
            &self.atom_boundaries,
            0,
            start,
            end,
            strong_shaped_atom,
        )
    }

    /// Whether a comment that opens on the value's own line holds
    /// a shaped atom, wherever the next real field stood. A flow
    /// mapping is what makes this a separate question from the
    /// segment: `env: {TOKEN: "$TOKEN", CI: "true"} # old, x: …`
    /// ends the token's segment at `CI`, a field a separator
    /// really introduced, yet the trailing comment still stands
    /// beside the credential key on its line, and a comment holds
    /// no fields for that word to be data under. A shaped word
    /// under its own later name outside a comment keeps its
    /// bargain, and a comment on a later line isn't this line's:
    /// the pending-key reading answers for what stands under a
    /// key, with a named field ending that wait.
    fn strong_comment_on_line(&self, start: usize, end: usize) -> bool {
        self.strong_comment_end(start, end).is_some()
    }

    /// Where that comment ends, for a scrubber that has to lose
    /// it whole when it closes lines after the value.
    fn strong_comment_end(&self, start: usize, end: usize) -> Option<usize> {
        if start >= end {
            return None;
        }
        self.note_search(self.breaks.len());
        let line_end = self
            .breaks
            .get(self.breaks.partition_point(|at| *at < start))
            .copied()
            .filter(|at| *at < end)
            .unwrap_or(end);
        self.note_search(self.comment_strong.len());
        let first = self
            .comment_strong
            .partition_point(|(from, ..)| *from < start);
        self.comment_strong
            .get(first)
            .filter(|(from, _, comment_from, _)| *from < end && *comment_from < line_end)
            .map(|(_, _, _, comment_to)| *comment_to)
    }

    fn shaped_in(&self, start: usize, end: usize) -> bool {
        // The core already lost its quotes and then its
        // punctuation, which is the order this question always
        // trimmed in, so the word predicate judges it as it
        // stands.
        self.any_shaped(
            &self.shaped,
            &self.word_boundaries,
            1,
            start,
            end,
            credential_shaped_word,
        )
    }
}

/// The comment spans a text holds, in every marker the readers
/// know.
///
/// The boundary rule is one sentence, and the number walk and both
/// scrubbers share it with the call: a block marker (`/*`, `<!--`,
/// `(*`) opens a comment wherever it stands outside an address,
/// and a line marker (`#`, `//`, `%`, `--`, `;`) opens one unless
/// the punctuation is plainly doing another job where it stands.
/// That other job is spelled out rather than guessed at from the
/// spacing alone, because needing spacing or an opening bracket
/// in front of a marker is what made `}/* old, x: … */`,
/// `token: $TOKEN// old, x: …` and `%% old, x: …` travel and land
/// in the audit, tight being how JS, C and LaTeX actually write
/// them:
///
/// - An address keeps its punctuation. Once a scheme's `://`
///   stands, nothing is a marker until spacing, a quote, an
///   unmatched close or a list delimiter outside any bracket the
///   path opened ends the address, so a URL's `//`, its
///   fragment's `#`, a parenthesised title, an IPv6 host and its
///   query stay one address however they're spelled.
/// - A line marker glued to a word character — a letter, a digit
///   or `_` — on both sides belongs to that word, a run of
///   slashes counting as one marker: `[a//b, 1e999]` and
///   `[a///b, 1e999]` don't hide the number, `${TOKEN#prefix}` and `a#b` aren't
///   comments, and `$TOKEN//old, x: …` reads the same way, with
///   the comma introducing a real field whose shaped word keeps
///   its own-name bargain. One side is enough for a comment, so
///   `// old`, `}#FAKE-…`, `"%old`, `1# note` and `$/* …` all
///   count, in any spacing and against any punctuation.
/// - `--` behind a known program on its line is that program's
///   long flag or its end of options, so `curl --url …?sha=…`
///   runs, while `---`, a flag in front of the program and `--`
///   anywhere else is the comment. The order is the rule: the
///   reader carries the program as it walks, so naming curl later
///   on the line doesn't reach back for a flag already judged.
///   A program this reader doesn't name pays for its long flags
///   where a shaped word stands behind one on a credential's
///   line, and that's stated rather than hidden.
/// - A tight `;` that introduces an assignment is the separator
///   it looks like (`token=expired;sha=…`, `}; sha: …`), while a
///   spaced `;` is an INI comment whatever follows it, and a
///   tight one in front of anything else (`}; old, x: …`) is a
///   comment too. The spaced reading keeps its old price:
///   `TOKEN=expired ; SHA=…` answers as a comment holding a
///   shaped word.
///
/// A block comment nests as [`scan_block_comment`] reads it, so
/// a shaped word between a nested comment's first closer and its
/// matching one stands inside the comment where Rust and OCaml
/// put it; a C comment written that way, with a field behind its
/// first closer and a stray closer behind the field, pays that
/// price. A block that never balances ends at its first closer,
/// and the comma after a genuinely closed comment really does
/// introduce a field. A line comment ends at its newline or
/// carriage return. This list knows nothing about quotes, so a
/// marker inside quotes (`NOTE: "# abc123456"`) is a comment on
/// the stated price; the number walk, which does know strings,
/// doesn't ask this list at all. It drives the same
/// [`CommentReader`] itself and tells the reader when it skipped
/// a string, which is the only way the two can share the boundary
/// without the list's quote-blindness coming along.
#[cfg(test)]
fn comment_spans(text: &str) -> Vec<(usize, usize)> {
    let mut work = 0;
    comment_spans_work(text, &mut work)
}

/// The comment spans, charging `work` for the bytes the reader
/// consumed, the closer and newline searches it ran, and the
/// lookback and lookahead a scheme and a tight `;` cost it. A
/// span one question reads counts at its width however many
/// fixed passes that question makes over it, so a block's scan
/// and the check for a newline inside it charge their own widths.
/// The reader's cache answers every opener a scan met, so a chain
/// of unbalanced blocks reads the text once rather than once per
/// block, although the reader still walks the tail an unbalanced
/// scan fell back from; the
/// lookback and lookahead can reread bytes the reader then walks
/// itself, and the charge says so rather than assuming it away.
fn comment_spans_work(text: &str, work: &mut usize) -> Vec<(usize, usize)> {
    let mut reader = CommentReader::new();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < text.len() {
        if let Some(next) = reader.plain_at(text, i) {
            i = next;
        } else if let Some(end) = reader.comment_at(text, i) {
            spans.push((i, end));
            i = end;
        } else {
            let len = text[i..].chars().next().map_or(1, char::len_utf8);
            reader.work += len;
            i += len;
        }
    }
    *work += reader.work;
    spans
}

/// The one comment reader, with the state its boundary rule
/// needs.
///
/// Most of the rule is local to a position: a block marker stands
/// where it stands, and whether a line marker is glued to a word
/// on both sides, or a tight `;` introduces an assignment, can be
/// read off the text around it. Two parts aren't local at all. An
/// address runs from a scheme's `://` to whatever ends it, which
/// can be a long way back, and `--` is a flag only where the line
/// already named a known program. Neither can be derived again
/// at every marker without costing a long line its square, so the
/// reader carries both, and a caller that wants the shared
/// boundary has to let the reader see the text in front of the
/// marker as well as the marker itself.
///
/// That's the whole contract. The span list above hands the
/// reader everything. The number walk hands it every plain chunk,
/// bracket and number it consumes, and tells it about the strings
/// it skipped, because a span list read quote-blind can't answer
/// a walk that interleaves comments with strings: in
/// `["/*", /* 1e999 */ 1]` the list's first block opens inside
/// the string and swallows the real one, and recomputing the list
/// behind every such string would cost a long source its square.
/// In exchange, each byte reaches the reader once, apart from the
/// bounded lookback and lookahead its work charge names, so both
/// callers stay linear in the text.
///
/// The walk asks only about `//` and `/* … */`, so of the two
/// pieces of state only the address can change its answers. It
/// still carries the program state as the reader walks, which
/// costs it nothing and means there isn't a second, smaller
/// reader to drift away from this one.
struct CommentReader {
    /// A scheme's `://` stood and nothing has ended the address
    /// yet, so no punctuation here is a marker.
    address: bool,
    /// Brackets an address opened and hasn't closed. A balanced
    /// pair belongs to the path — a Wikipedia title, an IPv6 host,
    /// a URI template — so its punctuation and whatever follows
    /// the close stay in the address, where an unmatched close is
    /// the delimiter prose put around one.
    address_brackets: Vec<char>,
    /// The line named a known program, so `--` on it is that
    /// program's flag rather than a comment.
    command: bool,
    /// Every block opener this text's scans have met.
    blocks: BlockCache,
    work: usize,
}

impl CommentReader {
    fn new() -> Self {
        Self {
            address: false,
            address_brackets: Vec::new(),
            command: false,
            blocks: BlockCache::default(),
            work: 0,
        }
    }

    /// The byte past the plain text at `i`, when the reader's
    /// state decides that text without a marker question: a
    /// newline, spacing, a whole word, one byte of an address, or
    /// a scheme's `://`. `None` says punctuation stands there
    /// outside an address, which is where [`Self::comment_at`]
    /// gets asked.
    ///
    /// The branch order is the boundary rule's, and it matters. A
    /// word inside an address doesn't name a program, and spacing
    /// ends an address before the address branch could swallow
    /// it.
    fn plain_at(&mut self, text: &str, i: usize) -> Option<usize> {
        // Programs whose long flags a line may carry. Shell
        // furniture such as `env`, `run` or `set` isn't here on
        // purpose: those are YAML keys and English words as often
        // as commands, and `env: {…}--old` has to stay a comment.
        let rest = &text[i..];
        let c = rest.chars().next()?;
        // A slash run glued to a word on both sides is the word's,
        // whole: consuming one slash would leave the rest standing
        // where a comment's would. Inside an address the run
        // isn't a question at all, though, and counting it there
        // charged a long path for its square: the address branch
        // takes one slash at a time, so each one recounted every
        // slash still behind it. Only a slash outside an address
        // pays for its run, and the reading that counts one
        // consumes it whole or hands it to the comment question.
        let slashes = if c == '/' && !self.address {
            rest.bytes().take_while(|b| *b == b'/').count()
        } else {
            0
        };
        self.work += slashes;
        let glued_slashes = slashes >= 2
            && text[..i].chars().next_back().is_some_and(comment_word_char)
            && rest[slashes..]
                .chars()
                .next()
                .is_some_and(comment_word_char);
        let next = if matches!(c, '\n' | '\r') {
            self.address = false;
            self.address_brackets.clear();
            self.command = false;
            i + c.len_utf8()
        } else if spacing_char(c) && !(self.address && emoji_sequence_char(c)) {
            self.address = false;
            self.address_brackets.clear();
            i + c.len_utf8()
        } else if comment_word_char(c) {
            let end = rest
                .find(|c: char| !comment_word_char(c))
                .unwrap_or(rest.len());
            let word = &rest[..end];
            if !self.address
                && word.len() <= 10
                && word.is_ascii()
                && PROGRAMS.iter().any(|p| word.eq_ignore_ascii_case(p))
            {
                self.command = true;
            }
            i + end
        } else if self.address {
            // The address ends at its delimiter, and that byte
            // isn't a marker either: a matrix parameter's `;`
            // belongs to the address, while the `/*` behind a
            // closing brace nobody opened in it is a comment again.
            // A balanced pair is the path's own, though, so
            // `(computing)#fragment`, `[::1]/x` and `{id}` keep
            // the address running and a marker behind the close
            // shelters nothing. A quote, an angle bracket or a
            // backslash still ends one wherever it stands, since
            // no address spells those unencoded.
            if matches!(c, '(' | '[' | '{') {
                self.address_brackets.push(c);
            } else if matches!(c, ')' | ']' | '}') {
                let opening = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if self.address_brackets.last() == Some(&opening) {
                    self.address_brackets.pop();
                } else {
                    self.address = false;
                    self.address_brackets.clear();
                }
            } else if matches!(c, '"' | '\'' | '`' | '<' | '>' | '\\')
                || (self.address_brackets.is_empty() && matches!(c, ',' | ';' | '|'))
            {
                self.address = false;
                self.address_brackets.clear();
            }
            i + c.len_utf8()
        } else if glued_slashes {
            i + slashes
        } else if rest.starts_with("://") && self.scheme_before(text, i) {
            self.address = true;
            self.address_brackets.clear();
            i + 3
        } else {
            return None;
        };
        self.work += next - i;
        Some(next)
    }

    /// Whether a scheme stands in front of the `://` at `at`: the
    /// run of scheme characters behind the colon, opening with a
    /// letter. `1://` and `}://` name no scheme.
    ///
    /// The lookback can't run away with the total. A run it reads
    /// ends at its colon, and behind that colon the reader either
    /// enters the address or takes the `//` as a line comment, so
    /// no later colon reads the same run again.
    fn scheme_before(&mut self, text: &str, at: usize) -> bool {
        let mut start = at;
        while start > 0 {
            let c = text[..start].chars().next_back().unwrap_or(' ');
            if c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.') {
                start -= c.len_utf8();
            } else {
                break;
            }
        }
        self.work += at - start;
        start < at
            && text[start..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
    }

    /// The byte past the comment that opens at `i`, when one does.
    /// Ask this only where [`Self::plain_at`] answered `None`, or
    /// where the caller knows an address isn't running: inside an
    /// address, spacing and words have already had their say, and
    /// a marker question would find comments in a URL's fragment.
    fn comment_at(&mut self, text: &str, i: usize) -> Option<usize> {
        let rest = &text[i..];
        let before = text[..i].chars().next_back();
        let glued = |marker: &str| {
            before.is_some_and(comment_word_char)
                && rest[marker.len()..]
                    .chars()
                    .next()
                    .is_some_and(comment_word_char)
        };
        let block = [("/*", "*/"), ("<!--", "-->"), ("(*", "*)")]
            .iter()
            .find(|(marker, _)| rest.starts_with(marker));
        if let Some((marker, closer)) = block {
            let scan = scan_block_comment(
                text.as_bytes(),
                i,
                marker.as_bytes(),
                closer.as_bytes(),
                Some((&self.blocks, text.len())),
                true,
            );
            let end = scan.closer.map_or(text.len(), |at| at + closer.len());
            self.work += scan.examined + (end - i);
            if text[i..end].contains(['\n', '\r']) {
                self.command = false;
            }
            return Some(end);
        }
        // A run of slashes is one marker or one path, however
        // long it is: `a///b` is glued to its word on both sides
        // the way `a//b` is, and asking only about the first two
        // let the third slash unglue it into a comment.
        let slashes = rest.bytes().take_while(|b| *b == b'/').count();
        let slashes_glued = slashes >= 2
            && before.is_some_and(comment_word_char)
            && rest[slashes..]
                .chars()
                .next()
                .is_some_and(comment_word_char);
        let line = (rest.starts_with('#') && !glued("#"))
            || (slashes >= 2 && !slashes_glued)
            || (rest.starts_with('%') && !glued("%") && !windows_reference_percent(text, i))
            || (rest.starts_with("--")
                && !glued("--")
                && !(self.command && !rest.starts_with("---")))
            || (rest.starts_with(';')
                && (before.is_none_or(spacing_char)
                    || (!glued(";") && !self.introduces_assignment(text, i + 1))));
        line.then(|| {
            let end = rest.find(['\n', '\r']).map_or(text.len(), |at| i + at);
            self.work += end - i + 1;
            end
        })
    }

    /// Whether what follows a tight `;` is an assignment it could
    /// introduce: a key, quoted or nested, with `:`, `=` or an
    /// arrow behind it.
    ///
    /// The lookahead stays a fixed number of passes over what it
    /// reads. Where it says no, the `;` comments out the rest of
    /// the line, so nothing there gets looked at again; where it
    /// says yes, the reader walks the same closed blocks and key
    /// once more itself.
    fn introduces_assignment(&mut self, text: &str, at: usize) -> bool {
        let rest = &text[at..];
        let whole = rest.len();
        let mut rest = trim_spacing_start(rest);
        // A closed block between the separator and its field
        // hasn't taken the separator with it, here as in the
        // cuts: `token=expired;/*note*/sha=…` is a parameter
        // list, not a comment that happens to contain one.
        while let Some((marker, closer)) = [("/*", "*/"), ("<!--", "-->"), ("(*", "*)")]
            .iter()
            .find(|(marker, _)| rest.starts_with(marker))
        {
            let scan = scan_block_comment(
                text.as_bytes(),
                text.len() - rest.len(),
                marker.as_bytes(),
                closer.as_bytes(),
                Some((&self.blocks, text.len())),
                true,
            );
            self.work += scan.examined;
            let Some(closer_at) = scan.closer else {
                return false;
            };
            rest = trim_spacing_start(&text[closer_at + closer.len()..]);
        }
        let rest = rest.strip_prefix(['"', '\'', '`']).unwrap_or(rest);
        let key_end = rest
            .find(|c: char| {
                !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '[' | ']' | '$' | '+'))
            })
            .unwrap_or(rest.len());
        let after = rest[key_end..].trim_start_matches(|c: char| {
            spacing_char(c) || matches!(c, '"' | '\'' | '`' | '*' | '~')
        });
        self.work += whole - after.len();
        key_end > 0
            && rest[..key_end].bytes().any(|b| b.is_ascii_alphabetic())
            && (after.starts_with([':', '=']) || after.starts_with("->") || after.starts_with("<-"))
    }

    /// Take in a span the caller consumed for its own reasons — a
    /// bracket, a number, a quote that opened nothing — so the
    /// state at whatever follows is the state this reader would
    /// have reached on its own. No comment can open in such a
    /// span, which is the caller's to guarantee, so punctuation
    /// the state doesn't decide just passes through.
    fn feed(&mut self, text: &str, start: usize, end: usize) {
        let mut i = start;
        while i < end {
            match self.plain_at(text, i) {
                // A word can run past the span, as the letters
                // behind `1e999abc` do. The state they decide is
                // already set, and the caller still owns them.
                Some(next) => i = next.min(end),
                None => i += text[i..].chars().next().map_or(1, char::len_utf8),
            }
        }
    }

    /// A string the caller skipped whole. Its opening quote ends
    /// any address, the way a delimiter would, and nothing inside
    /// it names a program or opens another address, because the
    /// caller knows it's a string where the span list can't. A
    /// backtick can hold newlines, so a program named in front of
    /// one doesn't reach the line behind it.
    fn skipped_string(&mut self, text: &str, start: usize, end: usize) {
        self.address = false;
        self.address_brackets.clear();
        if text[start..end].contains(['\n', '\r']) {
            self.command = false;
        }
    }

    /// An address the caller recognized where this reader
    /// couldn't: the number walk's protocol-relative
    /// `//cdn.example.com`, whose slashes stand exactly where a
    /// comment's would. Telling the reader, rather than just
    /// declining the comment, is what keeps the address's own
    /// punctuation out of the marker question — a declined
    /// comment alone would leave `[//cdn.example.com/*, 1e999]`
    /// to lose its number to a block that opened in a path.
    fn begin_address(&mut self) {
        self.address = true;
        self.address_brackets.clear();
        self.work += 2;
    }
}

/// Whether the `%` at `i` opens or closes a Windows reference
/// (`%TOKEN%`). The opening percent read as a line marker and the
/// closing one kept the rest of the line a comment, so
/// `token: %TOKEN%, sha: abc123456` refused for a shaped word
/// under its own later name. A reference is a name between two
/// percents; `% old,`, `%% old,` and a percent sign in prose name
/// nothing and stay comments.
fn windows_reference_percent(text: &str, i: usize) -> bool {
    let name = |w: &str| {
        !w.is_empty()
            && w.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    let after = &text[i + 1..];
    let opening = after.find('%').is_some_and(|e| name(&after[..e]));
    let before = &text[..i];
    let closing = before.rfind('%').is_some_and(|e| name(&before[e + 1..]));
    opening || closing
}

/// A word character for the comment boundary: a letter, a digit
/// or `_`. `$` isn't one here, which is why this isn't
/// [`word_char`]: `$TOKEN// old` and `$/* …` are comments, and
/// the name in front of the marker shouldn't be able to hide
/// them.
fn comment_word_char(c: char) -> bool {
    !spacing_char(c) && (c.is_alphanumeric() || c == '_')
}

/// Whether a trimmed line opens with a comment marker in any
/// spelling, so what stands on it is comment text rather than a
/// field of its own.
fn comment_line(trimmed: &str) -> bool {
    trimmed.starts_with(['#', ';', '%'])
        || ["//", "/*", "<!--", "--", "(*"]
            .iter()
            .any(|marker| trimmed.starts_with(marker))
}

/// One trailing question, answered from the line's index when the
/// caller holds one and the slice stands in it, and from an index
/// of the slice itself otherwise. Either way the whole slice is
/// read: no bound cuts a long comment short any more.
fn with_index<T>(
    trailing: &str,
    mode: Trailing,
    index: Option<&LineIndex<'_>>,
    ask: impl Fn(&LineIndex<'_>, usize, usize) -> T,
) -> T {
    if let Some(index) = index {
        if let Some(start) = index.offset(trailing) {
            return ask(index, start, start + trailing.len());
        }
    }
    let own = if mode == Trailing::Whole {
        LineIndex::atoms(trailing)
    } else {
        LineIndex::new(trailing)
    };
    ask(&own, 0, trailing.len())
}

fn strong_shaped_with(trailing: &str, mode: Trailing, index: Option<&LineIndex<'_>>) -> bool {
    with_index(trailing, mode, index, |index, start, end| {
        index.strong_in(start, index.segment_end(start, end, mode))
            // The segment isn't the whole question where a real
            // field follows the value and a comment follows that
            // field, as a flow mapping writes it. An error
            // message's whole reading needs no second ask, since
            // its segment already is the text.
            || (mode != Trailing::Whole && index.strong_comment_on_line(start, end))
    })
}

/// What stands behind a `+` concatenation of a reference or a
/// code expression, when that's what the `+` joins:
/// `+ os.environ['TOKEN']`, `+ process.env.TOKEN`,
/// `+ os.getenv("TOKEN")`, `+ token`, `+ $OTHER`. Python and JS
/// write a header exactly this way, so
/// `{'Authorization': 'Bearer ' + os.environ['TOKEN']}` refused
/// while the f-string beside it ran, the quoted scheme reading as
/// a value and the expression as whatever trailed it. A quoted
/// literal behind the `+` isn't an expression, and neither is a
/// call that isn't reading the environment or standing empty, so
/// `'Bearer ' + "hunter"` and `+ echo("hunter")` stay material.
fn concatenated_expression(s: &str) -> Option<&str> {
    let rest = trim_spacing_start(trim_spacing_start(s).strip_prefix('+')?);
    if let Some(n) = variable_reference_len(rest) {
        return Some(&rest[n..]);
    }
    fn ident(s: &str) -> Option<(&str, &str)> {
        let end = s
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(s.len());
        (end > 0
            && s.bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_'))
        .then_some((&s[..end], &s[end..]))
    }
    let (first, mut rest) = ident(rest)?;
    let mut last = first;
    let mut environment = false;
    let note = |name: &str, environment: &mut bool| {
        *environment = *environment
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "env"
                    | "environ"
                    | "getenv"
                    | "getenvvar"
                    | "config"
                    | "settings"
                    | "secrets"
                    | "vault"
                    | "keyring"
                    | "credential"
                    | "credentials"
            );
    };
    note(first, &mut environment);
    loop {
        if let Some(after) = rest.strip_prefix('.') {
            let (name, after) = ident(after)?;
            last = name;
            note(name, &mut environment);
            rest = after;
        } else if rest.starts_with('[') {
            let end = rest.find(']')?;
            let inner = trim_spacing(&rest[1..end]);
            let quoted = quoted_run(inner).is_some_and(|(_, len, _)| len >= inner.len());
            if !quoted
                && ident(inner).is_none_or(|(_, after)| !after.is_empty())
                && !inner.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            rest = &rest[end + 1..];
        } else if rest.starts_with('(') {
            let end = rest.find(')')?;
            let inner = trim_spacing(&rest[1..end]);
            if strong_shaped_word(inner) {
                return None;
            }
            if !inner.is_empty()
                && !(environment
                    || matches!(
                        last.to_ascii_lowercase().as_str(),
                        "getenv" | "fetch" | "get" | "read" | "b64encode" | "encode" | "decode"
                    ))
            {
                return None;
            }
            rest = &rest[end + 1..];
        } else {
            break;
        }
    }
    Some(rest)
}

/// Whether anything counts beside an empty, boolean, status,
/// reference or redaction value. Furniture used to end the
/// question, which is what let `token: "" # FAKE-…`,
/// `user?token=expired,FAKE-…` and `Bearer [REDACTED] extra
/// FAKE-…` run and land in the audit; now a shaped word counts
/// wherever it stands in the value's segment, and material
/// concatenated tight against the value — or tight behind a
/// separator that introduces no assignment, as a comma in a
/// query — counts however plain it is. A closing quote, a
/// bracket, a comment in plain words and the next named field
/// still hold nothing.
fn trailing_material_with(trailing: &str, mode: Trailing, index: Option<&LineIndex<'_>>) -> bool {
    // A concatenation answers as code first, since
    // `base64.b64encode(creds)` is shaped to any atom test and
    // an expression to the reader that knows it; a shaped
    // literal inside the call isn't an expression here.
    if trim_spacing_start(trailing).starts_with('+') && concatenated_expression(trailing).is_some()
    {
        return trailing_material_with(concatenated_expression(trailing).unwrap(), mode, index);
    }
    if strong_shaped_with(trailing, mode, index) {
        return true;
    }
    if trim_spacing_start(trailing).starts_with('+') {
        return match concatenated_expression(trailing) {
            Some(rest) => trailing_material_with(rest, mode, index),
            None => trailing.bytes().any(|b| b.is_ascii_alphanumeric()),
        };
    }
    let Some(first) = trailing.chars().next() else {
        return false;
    };
    if first.is_ascii_alphanumeric() || first == '_' {
        return true;
    }
    if matches!(first, '"' | '\'' | '`' | '$' | '\\') {
        // `""hunter"`-shaped concatenation counts; the closing
        // quote of a curl header, with spacing or furniture
        // behind it, is a boundary rather than a value.
        return trailing[first.len_utf8()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '{');
    }
    if matches!(first, ',' | ';' | '|' | '&') {
        let rest = trailing.trim_start_matches([',', ';', '|', '&']);
        // Tight behind the separator, in this value's segment:
        // `expired,hunter` is one query value, while
        // `expired, name: x` and `expired, and a sentence` have
        // the spacing a list or prose writes.
        return rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '"' | '\'' | '<'))
            && with_index(trailing, mode, index, |index, start, end| {
                // Material in the segment is material outside a
                // comment: `,<!--note-->sha: …` holds only the
                // comment, and its own text isn't the tight value
                // the comma was asked about.
                let segment = index.segment_end(start, end, mode);
                let mut at = start;
                let mut seen = false;
                let first = index.comments.partition_point(|(_, to)| *to <= start);
                for (from, to) in &index.comments[first..] {
                    if *from >= segment {
                        break;
                    }
                    seen = seen
                        || index.text[at..(*from).min(segment)]
                            .bytes()
                            .any(|b| b.is_ascii_alphanumeric());
                    at = at.max((*to).min(segment));
                }
                seen || index.text[at..segment]
                    .bytes()
                    .any(|b| b.is_ascii_alphanumeric())
            });
    }
    false
}

/// [`trailing_material_with`] for the strict scans, where a
/// plain word spaced beside a status is material too because an
/// endpoint or a request body isn't a place for prose. A comment
/// in plain words, a closing quote and the next named field hold
/// nothing there either.
fn strict_trailing_with(trailing: &str, mode: Trailing, index: Option<&LineIndex<'_>>) -> bool {
    if trailing_material_with(trailing, mode, index) {
        return true;
    }
    if let Some(rest) = concatenated_expression(trailing) {
        return strict_trailing_with(rest, mode, index);
    }
    let t = trim_spacing_start(trailing);
    !t.is_empty()
        && !trailing_furniture(t)
        && !t.starts_with(['"', '\'', '`', '#'])
        && !["//", "/*", "<!--", "--", "%", "(*"]
            .iter()
            .any(|m| t.starts_with(m))
}

/// The authentication schemes a header or a config line can carry.
/// Bearer, Basic and Token were the whole list, so `Negotiate`,
/// `NTLM`, `HOBA` and a `Digest` with its `response=` pair ran
/// through `-H` and a field alike, and leaked into the audit.
const AUTH_SCHEMES: &[&str] = &[
    "bearer",
    "basic",
    "token",
    "negotiate",
    "ntlm",
    "hoba",
    "digest",
    "oauth",
    "hawk",
    "signature",
    "aws4-hmac-sha256",
    "scram-sha-256",
    "scram-sha-1",
    "apikey",
    "api-key",
    "jwt",
    "kerberos",
    "spnego",
    "mutual",
    "vapid",
    "gnap",
    "private-token",
    "dpop",
    "concealed",
];

/// Words that can stand between a scheme and its value in prose
/// about the scheme (`Bearer token …`). The reader looks past them
/// rather than stopping there, because `Accept: Bearer token FAKE-…`
/// is a header with a noun in it, not a sentence.
fn scheme_prose_word(word: &str) -> bool {
    let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    // `authentication` is the longest noun below.
    if word.len() > 14 {
        return false;
    }
    matches!(
        word.to_ascii_lowercase().as_str(),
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
            | "value"
            | "key"
    )
}

/// What follows a scheme, with the prose nouns off: the rest of the
/// text, and whether anything came off.
fn scheme_rest(rest: &str) -> &str {
    let mut rest = trim_spacing_start(rest);
    loop {
        // The bare letters at the front decide this from their
        // own bytes. Searching the remainder for spacing instead
        // made a line with no spacing in it cost its square: every
        // scheme name in `token=expired;` repeated read the suffix
        // behind it looking for a space that wasn't there, and the
        // index counter couldn't see it because this reader stands
        // outside the index. Only a bare noun comes off either
        // way, since `$TOKEN` trims to the word `token` and
        // skipping the reference itself is what left a curl
        // snippet's URL standing as the value, so punctuation or
        // a digit behind the letters answers no exactly as the
        // search did.
        let word_end = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        if word_end == 0
            || !rest[word_end..].chars().next().is_some_and(spacing_char)
            || !scheme_prose_word(&rest[..word_end])
        {
            return rest;
        }
        rest = trim_spacing_start(&rest[word_end..]);
    }
}

/// Whether the text behind a scheme name holds a credential: a
/// material value, or the `name=value` pairs Digest, Hawk and
/// Signature carry, `response=` included. A variable reference and
/// a status word hold nothing, so `Bearer $TOKEN` in a curl snippet
/// runs the way it should.
fn scheme_value_credential(rest: &str) -> bool {
    scheme_value_with(rest, false, None)
}

/// The `name=value` pairs a scheme's value opens with, when it
/// opens with one. A Digest, Hawk or Signature value is pairs
/// from its first word; an `=` somewhere behind a reference is a
/// curl snippet's query string, and reading the whole suffix for
/// one at every scheme on a line was both the wrong answer and a
/// square.
fn scheme_pair_assignments(rest: &str) -> Vec<LineAssignment<'_>> {
    scheme_pairs(rest).0
}

/// The pairs and the byte behind the last of them, read one pair
/// at a time from the first word. The reading stops where the
/// pairs do — at a bare word, a comment, or the next scheme — so
/// a line of challenges costs its length rather than the square
/// of it, and what stands behind the pairs answers as trailing
/// text instead of lending the first scheme every later pair.
fn scheme_pairs(rest: &str) -> (Vec<LineAssignment<'_>>, usize) {
    let mut out = Vec::new();
    let mut at = rest.len() - rest.trim_start_matches(['"', '\'', '`']).len();
    loop {
        let head = &rest[at..];
        let key_end = head
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .unwrap_or(head.len());
        if key_end == 0 {
            break;
        }
        let after_key = at + key_end;
        let sep_at =
            after_key + (rest[after_key..].len() - trim_spacing_start(&rest[after_key..]).len());
        if !rest[sep_at..].starts_with('=') {
            break;
        }
        let value_at = sep_at + 1;
        out.push(LineAssignment {
            key_start: at,
            key: &rest[at..after_key],
            sep_at,
            value_at,
            tight: sep_at == after_key,
        });
        // The value, quoted whole or up to its separator, and then
        // the separator itself when one stands there.
        let value = trim_spacing_start(&rest[value_at..]);
        let value_start = rest.len() - value.len();
        let mut end = if let Some((_, len, _)) = quoted_run(value) {
            value_start + len
        } else {
            value_start
                + value
                    .find(|c: char| spacing_char(c) || matches!(c, ',' | ';' | '}' | ']' | ')'))
                    .unwrap_or(value.len())
        };
        let tail = trim_spacing_start(&rest[end..]);
        let tail_at = rest.len() - tail.len();
        if tail.starts_with([',', ';']) {
            end = tail_at + 1;
            at = end + (rest[end..].len() - trim_spacing_start(&rest[end..]).len());
            // A comment behind the separator isn't another pair.
            if comment_line(&rest[at..]) {
                return (out, at);
            }
            continue;
        }
        // Space-separated pairs continue; anything else is the
        // trailing text.
        if tail_at > end && !tail.is_empty() && !comment_line(tail) {
            at = tail_at;
            // Peek: only a pair continues the reading, which the
            // loop's own key question decides, so a bare word ends
            // it here with the trailing text intact.
            let key_end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
                .unwrap_or(tail.len());
            if key_end > 0 && trim_spacing_start(&tail[key_end..]).starts_with('=') {
                continue;
            }
        }
        return (out, end);
    }
    (out, at)
}
fn descriptive_pair(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "realm" | "algorithm" | "charset" | "qop" | "type" | "scope"
    )
}

/// Whether a descriptive pair carries a shaped value nobody
/// describes a challenge with. The exemption used to depend on
/// nobody noticing an opaque value there, so `qop=FAKE-…` and its
/// kin travelled and leaked; the challenge's own spellings keep
/// running, `qop=auth` and `auth-int`, `algorithm=SHA-256` or
/// `MD5-sess`, and `charset=ISO-8859-1` included, however shaped
/// the general reader finds a hyphen and digits. The realm alone
/// still doesn't answer, however it's spelled, since a realm
/// names a place rather than holding a credential.
fn descriptive_pair_shaped(key: &str, rest: &str) -> bool {
    let key = key.to_ascii_lowercase();
    if key == "realm" {
        return false;
    }
    let rest = trim_spacing_start(rest);
    let value = if let Some((inner, _, _)) = quoted_run(rest) {
        inner
    } else {
        let end = rest
            .find(|c: char| spacing_char(c) || matches!(c, ',' | ';' | '}' | ']' | ')'))
            .unwrap_or(rest.len());
        &rest[..end]
    };
    let value = trim_spacing(value);
    if value.is_empty() || nonmaterial_value(value) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    // A known family with short segments behind it: `sha-512-256`
    // and `iso-8859-1` are spellings, while a long segment behind
    // the family is the opaque value wearing its name.
    let family = |families: &[&str]| {
        let mut segments = lower.split('-');
        let Some(first) = segments.next() else {
            return false;
        };
        families.iter().any(|family| {
            first.strip_prefix(family).is_some_and(|rest| {
                rest.len() <= 4 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        }) && lower.split('-').skip(1).all(|segment| {
            !segment.is_empty()
                && segment.len() <= 5
                && segment.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    };
    let ordinary = match key.as_str() {
        "qop" => lower
            .split([',', ' '])
            .filter(|part| !part.is_empty())
            .all(|part| matches!(part, "auth" | "auth-int")),
        "algorithm" => family(&[
            "md5", "sha", "rs", "es", "hs", "ps", "blake", "eddsa", "ed25519", "x25519", "aes",
            "chacha", "bcrypt", "scrypt", "argon", "pbkdf", "hmac", "rsa", "ecdsa", "dsa", "none",
        ]),
        "charset" => family(&[
            "utf", "iso", "ascii", "windows", "shift", "euc", "gb", "big5", "koi8", "mac", "x",
            "us", "latin",
        ]),
        _ => false,
    };
    !ordinary && strong_shaped_word(value)
}

/// [`scheme_value_credential`], with the strict scans' trailing
/// question when `strict` stands: a plain word spaced beside a
/// redaction marker is material in a header or a request body,
/// while a sentence about the marker keeps running in a field.
fn scheme_value_with(rest: &str, strict: bool, index: Option<&LineIndex<'_>>) -> bool {
    scheme_value_shared(rest, strict, index, index.map(|index| index.shared()))
}

fn scheme_value_shared(
    rest: &str,
    strict: bool,
    index: Option<&LineIndex<'_>>,
    shared: Option<SharedValues<'_>>,
) -> bool {
    let bounds =
        shared.and_then(|shared| shared.offset(rest).map(|at| (shared, at, at + rest.len())));
    if let Some((shared, at, end)) = bounds {
        if let Some(answer) = shared
            .cache
            .schemes
            .borrow()
            .get(&(at, end, strict))
            .copied()
        {
            shared.note(1);
            return answer;
        }
    }
    let answer = scheme_value_inner(rest, strict, index, shared);
    if let Some((shared, at, end)) = bounds {
        shared
            .cache
            .schemes
            .borrow_mut()
            .insert((at, end, strict), answer);
    }
    answer
}

fn scheme_value_inner(
    rest: &str,
    strict: bool,
    index: Option<&LineIndex<'_>>,
    shared: Option<SharedValues<'_>>,
) -> bool {
    let trailing = |t: &str| {
        if strict {
            strict_trailing_with(t, Trailing::Scheme, index)
        } else {
            trailing_material_with(t, Trailing::Scheme, index)
        }
    };
    let rest = scheme_rest(rest);
    if rest.is_empty() {
        return false;
    }
    // `'Bearer ' + os.environ['TOKEN']`: the closing quote of
    // the scheme's own string, then the concatenation, which
    // the trailing reading judges — an expression runs and a
    // quoted literal doesn't, in the scrubber as in the call.
    let joined = trim_spacing_start(rest.trim_start_matches(['"', '\'', '`']));
    if joined.starts_with('+') {
        return trailing(joined);
    }
    // Pairs first, since a Digest value is never one opaque run.
    // A challenge's `realm=` and `algorithm=` describe the scheme;
    // anything else with something in it is the credential or the
    // nonce it answers, and a descriptive pair holding a shaped
    // value answers for that value too.
    let (assignments, pairs_end) = scheme_pairs(rest);
    if !assignments.is_empty() {
        if assignments.iter().any(|a| {
            if descriptive_pair(a.key) {
                descriptive_pair_shaped(a.key, &rest[a.value_at..])
            } else {
                value_material_shared(&rest[a.value_at..], Trailing::Scheme, index, shared)
            }
        }) {
            return true;
        }
        if assignments.iter().all(|a| descriptive_pair(a.key)) {
            // A challenge describing itself holds no credential,
            // though a shaped word standing bare beside its pairs
            // or in a comment after them still counts. The realm's
            // own value doesn't answer here, however it's spelled,
            // because the pairs themselves already answered.
            return strong_shaped_with(&rest[pairs_end..], Trailing::Scheme, index);
        }
        if !contains_spacing_shared(rest, shared) {
            // One opaque run that happens to hold `=` padding.
            return value_material_shared(rest, Trailing::Scheme, index, shared);
        }
        // Padding with words behind it is still one opaque value,
        // so it meets the word reading below rather than running
        // for having an `=` in it.
        if assignments.len() > 1 {
            return false;
        }
    }
    let rest = trim_spacing_start(rest.trim_start_matches(['"', '\'', '`']));
    // A reference in any spelling code writes one, an f-string's
    // `{token}` included, with the same trailing question every
    // other nonmaterial value answers: the closing quote of a
    // curl header is a boundary, and a shaped word beside the
    // reference counts wherever it stands.
    let interpolation = rest.strip_prefix('{').and_then(|inner| {
        let end = inner.find('}')?;
        let name = inner[..end].trim();
        (!name.is_empty()
            && name
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && name.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'[' | b']' | b'\'' | b'"')
            })
            && name.bytes().filter(|b| b.is_ascii_digit()).count() < 4
            && !name.contains('-'))
        .then_some(1 + end + 1)
    });
    if let Some(n) = variable_reference_len_with(rest, index).or(interpolation) {
        return trailing(&rest[n..]);
    }
    let word_end = rest
        .find(|c: char| spacing_char(c) || matches!(c, ',' | ';' | '|' | '}' | ']' | ')'))
        .unwrap_or(rest.len());
    let word = rest[..word_end].trim_matches(['"', '\'', '`']);
    if word.is_empty() || scheme_prose_word(word) {
        return false;
    }
    // A redaction marker, a status or a placeholder ends the value
    // rather than the reader's interest in the line, so
    // `Bearer [REDACTED] extra FAKE-…` answers like the shaped
    // word it carries while the noun in a sentence keeps running.
    if nonmaterial_word(word) || nonmaterial_value(word) {
        return trailing(&rest[word_end..]);
    }
    word.chars().any(|c| c.is_alphanumeric())
}

/// An authentication scheme with material after it, in any
/// whitespace, where the value opens with the scheme. A tab is
/// whitespace here, which is the whole reason `Accept: Bearer\t…`
/// used to run, and extra words after the value don't excuse it.
fn scheme_credential(value: &str) -> bool {
    scheme_opening(value).is_some_and(|after| scheme_value_with(after, true, None))
}

/// What follows the scheme a value opens with, when it opens with
/// one. The scheme's own reader then finishes the value question
/// in either direction, which a plain-word path treating `Bearer`
/// as the value couldn't: that disagreement is what refused the
/// curl reference the guide promises.
fn scheme_opening(value: &str) -> Option<&str> {
    let value = trim_spacing(value).trim_start_matches(['"', '\'', '`', '(', '[']);
    // The name decides this from its own bytes, because a scheme
    // is ASCII letters, digits and hyphens with a colon, comma or
    // semicolon allowed tight behind it and spacing behind that.
    // Searching the whole remainder for its spacing instead made
    // a line with no spacing in it cost its square: every
    // credential value in `token=expired;/*note*/sha=…` repeated
    // read the suffix behind it looking for a space that wasn't
    // there, and the index counter couldn't see it, since this
    // reader stands outside the index. A name longer than every
    // scheme, punctuation inside it, or anything but spacing
    // behind it answers no here exactly as the search did.
    let bytes = value.as_bytes();
    let mut at = 0;
    while bytes
        .get(at)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'-')
    {
        at += 1;
        if at
            > AUTH_SCHEMES
                .iter()
                .map(|scheme| scheme.len())
                .max()
                .unwrap_or(0)
        {
            return None;
        }
    }
    let name = value[..at].to_ascii_lowercase();
    while bytes
        .get(at)
        .is_some_and(|b| matches!(b, b':' | b',' | b';'))
    {
        at += 1;
    }
    (value[at..].chars().next().is_some_and(spacing_char) && AUTH_SCHEMES.contains(&name.as_str()))
        .then_some(&value[at..])
}

/// One assignment on a line: where its key starts, the key, where
/// the separator stands, where the value opens, and whether the
/// separator was written tight against the key (`TOKEN=…` rather
/// than `token: …`), which is how a shell line announces itself.
struct LineAssignment<'a> {
    key_start: usize,
    key: &'a str,
    sep_at: usize,
    value_at: usize,
    tight: bool,
}

/// Every assignment on a line, wherever it stands. Requiring the key
/// to open its segment is what left two shell assignments, a flow
/// mapping, a trailing comment and a Markdown table row running
/// beside the one-assignment spelling of each, so the line reader
/// finds them all and judges each one where it stands instead.
/// A scheme's colon and a time aren't assignments.
fn line_assignments(line: &str) -> Vec<LineAssignment<'_>> {
    line_assignments_work(line, &mut 0)
}

/// [`line_assignments`], charging `work` for the variable sweep
/// it runs, the byte walk, and the key behind every separator.
/// The sweep's spans walk beside the byte pointer rather than
/// answering a binary search per byte, which is the same answer
/// [`in_variable`] gives: only the last few spans starting
/// before a byte can hold it.
fn line_assignments_work<'a>(line: &'a str, work: &mut usize) -> Vec<LineAssignment<'a>> {
    let bytes = line.as_bytes();
    let spans = variable_spans_work(line, work);
    *work += bytes.len() + spans.len();
    let mut upto = 0;
    let mut out: Vec<LineAssignment<'_>> = Vec::new();
    for i in 0..bytes.len() {
        while spans.get(upto).is_some_and(|(start, _)| *start < i) {
            upto += 1;
        }
        if !line.is_char_boundary(i)
            || spans[upto.saturating_sub(4)..upto]
                .iter()
                .any(|(_, end)| i < *end)
        {
            continue;
        }
        let value_at = if matches!(bytes[i], b'=' | b':') {
            i + 1
        } else if (bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'>'))
            || (bytes[i] == b'<' && bytes.get(i + 1) == Some(&b'-'))
        {
            i + 2
        } else {
            continue;
        };
        let Some((key_start, key)) = key_before_separator_work(line, i, work) else {
            continue;
        };
        // The key's own questions and the gap the tight question
        // reads, each at its width.
        *work += key.len() + (i - key_start - key.len());
        if !key.bytes().any(|b| b.is_ascii_alphabetic())
            || KNOWN_SCHEMES.contains(&key.to_ascii_lowercase().as_str())
            // `:=`, `==` and `::` are one assignment, and only the
            // last one can be its other half.
            || out
                .last()
                .is_some_and(|a| a.key_start == key_start && i <= a.value_at + 1)
        {
            continue;
        }
        let tight = line[key_start + key.len()..i]
            .chars()
            .all(|c| !spacing_char(c));
        out.push(LineAssignment {
            key_start,
            key,
            sep_at: i,
            value_at,
            tight,
        });
    }
    out
}

/// Whether the text in front of an assignment makes it config, and
/// whether it bounds the value tightly enough that the first token
/// is the whole value.
///
/// This is where the sentence exemption lives now, judged per
/// assignment rather than by whether a key happened to open a line.
/// Markers, a command, a comment, flow furniture, a segment
/// separator or a nested separator in front of the key say config,
/// while plain words say prose; a command, flow furniture, a
/// previous tight shell assignment or a trailing comment also say
/// where the value ends, which is what `sudo TOKEN=hunter cmd` and
/// `{name: x, token: hunter, other: y}` need and a passphrase
/// doesn't have.
fn prefix_class(line: &str, at: usize, line_index: &LineIndex<'_>, index: usize) -> (bool, bool) {
    let assignments = &line_index.assignments;
    // Only the nearby prefix can say anything, and a long line of
    // parameters shouldn't cost the square of its length.
    let from = at.saturating_sub(512);
    let from = (from..=at)
        .find(|i| line.is_char_boundary(*i))
        .unwrap_or(at);
    let prefix = &line[from..at];
    // The bounded prefix at its width, inside the index's
    // counter: the fixed number of questions below read it, and
    // the previous-tight answer beside them is one comparison
    // the build decided, so a line of credential fields costs a
    // bounded amount per field and the counter says which.
    line_index
        .work
        .set(line_index.work.get() + prefix.len() + 1);
    let trimmed = trim_spacing(prefix);
    let markers_only = spacing_words(trimmed).iter().all(|(_, token)| {
        token.chars().all(|c| !c.is_alphabetic())
            || matches!(
                token
                    .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                    .to_ascii_lowercase()
                    .as_str(),
                "x" | "php"
                    | "xml"
                    | "sh"
                    | "bash"
                    | "zsh"
                    | "yaml"
                    | "yml"
                    | "toml"
                    | "ini"
                    | "json"
                    | "env"
                    | "text"
                    | ""
            )
    });
    let words: Vec<&str> = spacing_words(trimmed).into_iter().map(|(_, w)| w).collect();
    let command = words.first().is_some_and(|first| {
        matches!(
            first
                .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_ascii_lowercase()
                .as_str(),
            "sudo"
                | "doas"
                | "pkexec"
                | "env"
                | "export"
                | "declare"
                | "local"
                | "readonly"
                | "typeset"
                | "set"
                | "unset"
                | "run"
                | "exec"
                | "command"
                | "xargs"
                | "nohup"
                | "time"
                | "nice"
                | "stdbuf"
                | "busybox"
                | "sh"
                | "bash"
                | "zsh"
                | "fish"
                | "curl"
                | "wget"
                | "docker"
                | "kubectl"
                | "helm"
                | "arg"
                | "let"
                | "var"
                | "const"
                | "final"
                | "static"
                | "public"
                | "private"
        )
    }) && words.len() <= 10;
    let leading_comment = ["//", "/*", "<!--", "#", "--", "%", ";", "(*", "/*"]
        .iter()
        .any(|m| trimmed.starts_with(m));
    let trailing_comment = [" #", "\t#", " //", " /*", "<!--", " -- ", " % ", " ;"]
        .iter()
        .any(|m| prefix.rfind(m).is_some_and(|p| p > 0));
    let flow =
        trimmed.contains('{') || (trimmed.contains('[') && !markers_only) || trimmed.contains("<?");
    let segment = trimmed.ends_with([';', '&', '|', ',', '(', '{', '['])
        || prefix.rfind([';', '&', '|', ',']).is_some_and(|p| {
            trim_spacing(&prefix[p + 1..])
                .chars()
                .all(|c| !c.is_alphabetic())
        });
    let nested = trimmed.ends_with([':', '=', '"', '\'', '`']) && index > 0;
    let quoted = line[..at]
        .chars()
        .next_back()
        .is_some_and(|c| matches!(c, '"' | '\'' | '`' | '*'));
    let previous_tight = line_index.first_tight.is_some_and(|first| first < index)
        && assignments[index].tight
        && line.as_bytes()[assignments[index].sep_at] == b'=';
    let anchored = markers_only
        || command
        || leading_comment
        || trailing_comment
        || flow
        || segment
        || nested
        || quoted
        || previous_tight;
    let structured = command || flow || segment || previous_tight || trailing_comment;
    (anchored, structured)
}

/// Whether the value behind a credential-named key, or a method
/// override, holds a credential where it stands.
///
/// An empty, boolean, status or variable value holds nothing however
/// it's dressed, and the reader looks past empties in any
/// concatenation first. A quoted value, a value shaped like one, a
/// scheme and a single value refuse wherever they stand, even in a
/// sentence — `a token=FAKE-SYNTH-123456 in prose` carries a shaped
/// credential, while `a token=example in prose` keeps running,
/// because plain words around a plain word are notes. That last
/// bargain is the stated limit, and an unquoted passphrase of plain
/// words travels for the same reason; a block scalar or a quoted
/// string doesn't, since somebody spelled the value out as one.
fn credential_value_with(
    rest: &str,
    anchored: bool,
    structured: bool,
    anchors: &[(String, bool)],
    mode: Trailing,
    index: Option<&LineIndex<'_>>,
) -> bool {
    let mut s = trim_spacing_start(rest);
    if block_scalar_indicator(s) {
        return strong_shaped_with(s, mode, index);
    }
    if let Some(r) = s.strip_prefix('=').or_else(|| {
        s.strip_prefix('>')
            .filter(|r| !trim_spacing_start(r).is_empty())
    }) {
        s = trim_spacing_start(r);
    }
    let shared = index.map(|index| index.shared());
    s = strip_yaml_prefixes_shared(s, shared);
    if block_scalar_indicator(s) {
        return strong_shaped_with(s, mode, index);
    }
    // Markdown emphasis closing a bold key (`**token:** hunter`)
    // isn't the value, and neither is its opening half. A single
    // `*` tight against a name stays, since that's a YAML alias.
    if (s.starts_with("**") || s.starts_with("__") || s.starts_with("~~"))
        && s[2..].bytes().any(|b| b.is_ascii_alphanumeric())
    {
        s = trim_spacing_start(&s[2..]);
    }
    // A YAML alias refers to a value the document already holds.
    // One the document defines as empty or a boolean runs; a
    // material or an undefined one is the credential by reference.
    if let Some(alias) = s.strip_prefix('*') {
        let name: String = alias
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect();
        if !name.is_empty() {
            // A clean alias still answers for a shaped word beside
            // it, in a comment or anywhere else it stands.
            return !anchors.iter().any(|(n, material)| *n == name && !material)
                || trailing_material_with(&alias[name.len()..], mode, index);
        }
    }
    loop {
        s = strip_yaml_prefixes_shared(s, shared);
        match empty_value_len_shared(s, shared) {
            Some(n) if n > 0 => s = trim_spacing_start(&s[n..]),
            _ => break,
        }
    }
    if s.is_empty() {
        return false;
    }
    if s.starts_with(['&', ';', ',', '|', '?', '}', ']', ')', '#'])
        || ["//", "/*", "<!--", "-- ", "% ", "(*"]
            .iter()
            .any(|m| s.starts_with(m))
    {
        return trailing_material_with(s, mode, index);
    }
    // The line's index answers for the whole remainder, so a
    // shaped word behind a long sentence counts however far
    // along it stands and however many assignments share the line.
    let trailing_shaped = |trailing: &str| {
        with_index(trailing, mode, index, |index, start, end| {
            index.shaped_in(start, end)
        })
    };
    if s.starts_with("$(") && variable_reference_len_with(s, index).is_none() {
        // A command substitution runs a command for the value
        // (`$(gh auth token)`); only a bare `$(NAME)` is a reference.
        return true;
    }
    if let Some(n) = variable_reference_len_with(s, index) {
        // Concatenated material, or a shaped word beside the
        // reference wherever it stands; a comment or a sentence
        // about it runs.
        return trailing_material_with(&s[n..], mode, index);
    }
    // An f-string's letter isn't the value it quotes.
    if s.len() > 1
        && matches!(s.as_bytes()[0], b'f' | b'F')
        && matches!(s.as_bytes()[1], b'"' | b'\'' | b'`')
    {
        s = &s[1..];
    }
    if let Some((inner, len, _)) = quoted_run(s) {
        if nonmaterial_value(inner) {
            return trailing_material_with(&s[len..], mode, index);
        }
        return true;
    }
    // The scheme's reader finishes the question in either
    // direction: `Bearer $TOKEN` in a curl snippet is a reference
    // with a closing quote behind it, not a plain word with a
    // shaped one trailing it.
    if let Some(after) = scheme_opening(s) {
        return scheme_value_with(after, false, index);
    }
    // A container with anything in it, since the empties came off
    // above: `token: {value: hunter}` holds the credential one
    // level in, the same answer the JSON reader gives.
    // The opening bracket is the whole question here, since a
    // container starting with one always has a length; asking
    // for that length rescanned a material container once per
    // assignment inside it, shared reading or not.
    if s.starts_with(['{', '[']) {
        return true;
    }
    // The word is judged on its first 1,024 bytes, so its end is
    // only worth finding where the trailing text can still
    // decide the answer. Finding it first read a line with no
    // spacing in it once per assignment standing in that one
    // long word, although a shaped or structured word had already
    // settled every one of them.
    let delimiter =
        |c: char| spacing_char(c) || matches!(c, '&' | ';' | ',' | '|' | '}' | ']' | ')');
    let mut word_end = None;
    for (at, c) in s.char_indices() {
        if delimiter(c) {
            word_end = Some(at);
            break;
        }
        if at >= 1024 {
            break;
        }
    }
    let word_end = word_end.or_else(|| (s.len() <= 1024).then_some(s.len()));
    let word = {
        let mut end = word_end.unwrap_or(1024).min(1024);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        &s[..end]
    };
    let trailing = || {
        &s[word_end
            .unwrap_or_else(|| s.find(delimiter).unwrap_or(s.len()))
            .min(s.len())..]
    };
    if word.is_empty() {
        return false;
    }
    if nonmaterial_word(word) || nonmaterial_value(word) {
        return trailing_material_with(trailing(), mode, index);
    }
    if credential_shaped_word(word) || shaped_credential(word) || structured {
        return true;
    }
    let trailing = trailing();
    if trailing_furniture(trailing) || trim_spacing_start(trailing).starts_with('#') {
        return true;
    }
    // Several plain words: a sentence or a passphrase, unless the
    // assignment is config and a word in it is shaped like a value.
    anchored && trailing_shaped(trailing)
}

/// What a benign name still answers for: a value that opens with a
/// URL carrying userinfo, a quoted string holding one, or a
/// document standing whole under it. `callback: //…@evil.example/x`
/// doesn't become prose for having a benign name, while `Link: see
/// https://u:…@evil.example/ for the details` stays a sentence,
/// because the value opens with a word of it.
///
/// Inside a Markdown fence the document shape alone isn't the
/// answer, since a fence is how somebody shows an example and
/// the bare `{"a":1,}` there already ran while `Log: {"a":1,} x`
/// refused for the name in front of it. Only the shape stands
/// down: a credential-named key in the container still answers
/// as its own assignment on the line, a plain container's
/// strings and a quoted or XML value still answer here, and the
/// same line outside a fence keeps its stated price.
fn benign_value_credential(
    rest: &str,
    at: usize,
    plain_until: &mut usize,
    fenced: bool,
    index: &LineIndex<'_>,
    blocks: &BlockCache,
) -> bool {
    let mut s = trim_spacing_start(rest);
    if let Some(r) = s.strip_prefix('=') {
        s = trim_spacing_start(r);
    }
    s = strip_yaml_prefixes_shared(s, Some(index.shared()));
    if let Some((inner, _, _)) = quoted_run(s) {
        let inner = trim_spacing(inner);
        return shaped_credential(inner)
            || plain_container_line_credential(inner.as_bytes(), None)
            || ((inner.starts_with('<')
                || (!fenced && looks_like_json_line(inner.as_bytes(), None)))
                && field_value_credential(inner));
    }
    // This reader meets one line, so a line comment in front of
    // the value leaves no document behind it for the shape
    // reader to find. Asking anyway made a line of addresses a
    // square, because every `https:` value opens with the `//`
    // the loose reader then ate to the end of the line, once per
    // assignment. A block comment can still close in front of a
    // container on the same line, so it keeps its reading.
    // Every line marker the shape reader knows, so a `%` or a
    // tight `--note` the assignments inside a comment still
    // stand in doesn't send the shape reader to the end of the
    // line once per assignment.
    let line_comment = s.starts_with("//") || s.starts_with("--") || s.starts_with(['#', ';', '%']);
    let mut document = s;
    let mut document_at = at + (rest.len() - s.len());
    while document.starts_with("/*") || document.starts_with("<!--") || document.starts_with("(*") {
        index.note_search(index.comments.len());
        let upto = index
            .comments
            .partition_point(|(start, _)| *start <= document_at);
        let Some((_, end)) = upto
            .checked_sub(1)
            .and_then(|slot| index.comments.get(slot))
            .copied()
            .filter(|(_, end)| document_at < *end)
        else {
            break;
        };
        document = trim_spacing_start(&index.text[end..]);
        document_at = index.text.len() - document.len();
    }
    if !line_comment
        && (document.starts_with('<')
            || (!fenced && looks_like_json_line(document.as_bytes(), Some(blocks))))
    {
        return field_value_credential(document);
    }
    if !line_comment && plain_container_line_credential(document.as_bytes(), Some(blocks)) {
        return true;
    }
    // One plain word answers once, however many assignments stand
    // in it. The suffixes nest, and neither URL nor password
    // reading can turn clean into a credential by starting later
    // in the same word, so re-reading the remainder behind every
    // assignment in a line with no spacing in it — `${x:?` tens of
    // thousands of times, say — was a square with nothing to show
    // for it.
    let offset = at + (rest.len() - s.len());
    if offset < *plain_until {
        return false;
    }
    let word = s.split(spacing_char).next().unwrap_or("");
    *plain_until = offset + word.len();
    let first = word.trim_end_matches([',', ';', '}', ']', ')']);
    !first.is_empty() && (embedded_url_credential(first) || password_shaped(first))
}

/// A scheme carrying a credential anywhere on a line, with the
/// sentence about a scheme left alone. A shaped value or a Digest
/// pair refuses wherever it stands; a plain one needs the furniture
/// of a header or a config line in front of it, or to stand alone,
/// so `basic checks still run, and bearer token is a noun` runs.
fn scheme_line_credential(line: &str) -> bool {
    // The index holds the whole text, so a program named in
    // front of the scheme still makes `--url` its flag rather
    // than a comment the trailing reader invents from the suffix.
    scheme_line_with(line, Some(&LineIndex::new(line)), false)
}

/// [`scheme_line_credential`] for one parameter or header value,
/// which isn't a config line: a decoded newline inside it doesn't
/// end the value, however the text around one is line-based.
fn scheme_value_line_credential(value: &str) -> bool {
    scheme_line_with(value, Some(&LineIndex::new(value)), true)
}

/// Whether a scheme stands as an English word in a sentence
/// rather than as a header's scheme: any scheme the readers
/// know, spelled without a capital, with a plain unquoted word
/// behind it. Headers write `Basic` and `Negotiate` capitalised
/// and sentences don't, which is the distinction a word count
/// couldn't make — `basic checks` and `negotiate tomorrow`
/// refused while their longer neighbours ran, and a benign key
/// in front (`note: negotiate tomorrow morning`, `x: basic
/// checks`) changed nothing about the sentence. The set is
/// [`AUTH_SCHEMES`] whole rather than the nine names somebody
/// remembered, because that list is what refused `oauth flows`,
/// `jwt tokens`, `ntlm tomorrow` and `kerberos tomorrow` beside
/// the `basic checks` it had just freed, and the guide draws the
/// line at capitalisation rather than at a list. A tab still
/// isn't a sentence's spacing, which the callers ask separately.
/// The price sits where it should: a lowercase scheme carrying a
/// plain word in a field travels, while a shaped or base64 value
/// behind the same spelling refuses, a capitalised scheme
/// refuses however plain its value is, and a real header meets
/// the strict reader, which knows no prose at all.
fn scheme_prose(scheme: &str, spelled: &str, value: &str) -> bool {
    if !AUTH_SCHEMES.contains(&scheme)
        || spelled.chars().any(|c| c.is_uppercase())
        || value.starts_with(['"', '\'', '`'])
    {
        return false;
    }
    let first = value.split(spacing_char).next().unwrap_or("");
    ordinary_prose_word(first)
}

/// The word behind a lowercase scheme in a sentence: letters in
/// any script with the punctuation prose joins them by, a number,
/// a release, or a family with its number. `oauth 2.0 flows` is
/// a more canonical spelling than the `oauth flows` the
/// capitalisation line freed, and `kerberos 5 tickets`, `basic
/// 401 errors`, `jwt tokens/claims` and `basic café` stood
/// beside it, because the word test wanted ASCII letters and
/// the shaped test in front of it treated any digit as a
/// credential. The families came hyphenated only at first, so
/// `jwt hs256 tokens` refused where `hs-256` ran, although
/// `hs256` is how a JWT algorithm is normally written;
/// [`family_word`] answers for both spellings and for the atom
/// test beside this one, in any case, since headers capitalise
/// the scheme rather than the algorithm. Prose joins a release
/// to a word as readily as a word to a word, so `oauth
/// 2.0—flows` runs beside `basic checks—fast`, with every part
/// answering on its own. A shaped or base64 value still isn't
/// prose in any part: six digits, a long run, or capitals with a
/// separator keep refusing, and a capitalised scheme or a real
/// header never asks this question at all.
fn ordinary_prose_word(first: &str) -> bool {
    let w = first.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ','
                | ';'
                | ':'
                | '!'
                | '?'
                | ')'
                | ']'
                | '('
                | '['
                | '{'
                | '}'
                | '"'
                | '\u{201c}'
                | '\u{201d}'
        )
    });
    if w.is_empty() {
        return false;
    }
    // A family first, because its own hyphens aren't prose joins.
    if family_word(&w.to_ascii_lowercase()) {
        return true;
    }
    // The punctuation prose joins words by, each part answering
    // for itself so a shaped part can't ride on a release.
    w.split(['-', '/', '\u{2014}', '\u{2013}'])
        .all(ordinary_prose_part)
}

/// One part of a prose word: a number, a release, a family, or
/// lowercase letters in any script. The family answers again
/// here, because `2.0—hs256` and `utf8/utf16` put one behind a
/// join rather than at the start.
fn ordinary_prose_part(w: &str) -> bool {
    if w.is_empty() {
        return false;
    }
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    let lower = w.to_ascii_lowercase();
    if family_word(&lower) {
        return true;
    }
    // A number or a release: `5`, `401`, `2.0`, `v2`, `v2.0`.
    let t = lower
        .strip_prefix('v')
        .filter(|r| r.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or(&lower);
    if digits(t) && t.len() <= 4
        || t.contains('.') && t.split('.').all(|p| digits(p) && p.len() <= 4)
    {
        return true;
    }
    // Letters, with an apostrophe where a word carries one.
    !w.chars().any(|c| c.is_uppercase())
        && w.chars()
            .all(|c| c.is_alphabetic() || matches!(c, '\'' | '\u{2019}'))
        && w.chars().any(|c| c.is_alphabetic())
}

/// What a scheme in text answers for: the spacing behind it, a
/// decoded newline included, and the line its value stands on.
/// Asking the whole text without that boundary is what made
/// `oauth 2.0 flows` refuse for a commit hash on the next line
/// and `Bearer $TOKEN` refuse for a `sha:` under it, while the
/// scrubber beside the call had always stopped at the value's
/// line. A backslash continues the line the way a shell writes
/// one, and a comma continues a paired value, so a Digest folded
/// across lines still answers whole; an ordinary comma in prose
/// doesn't, because only pairs earn that continuation.
fn scheme_value_span<'a>(line: &'a str, at: usize, index: Option<&LineIndex<'_>>) -> &'a str {
    let after = &line[at..];
    let base = index.and_then(|index| index.offset(line).map(|base| (index, base)));
    let line_end = |from: usize| match base {
        Some((index, base)) => index.line_end(base + from) - base,
        None => line[from..]
            .find(['\n', '\r'])
            .map_or(line.len(), |end| from + end),
    };
    // A prose noun in the gap isn't the value, here as in the
    // reader itself: `Bearer token` with its value on the next
    // line still joins the two.
    let start = at + (after.len() - scheme_rest(after).len());
    let mut end = line_end(start);
    loop {
        if end >= line.len() {
            break;
        }
        let held = line[..end].trim_end_matches([' ', '\t']);
        let pairs =
            held.ends_with(',') && !scheme_pair_assignments(scheme_rest(&line[at..end])).is_empty();
        if !held.ends_with('\\') && !pairs {
            break;
        }
        // Past the break itself, CRLF included, to the next one.
        let next = end
            + line[end..]
                .chars()
                .take_while(|c| matches!(c, '\n' | '\r'))
                .map(char::len_utf8)
                .sum::<usize>()
                .min(if line[end..].starts_with("\r\n") {
                    2
                } else {
                    1
                });
        end = line_end(next);
    }
    &line[at..end]
}

/// The text with a query's `+` read as the space a query spells
/// with it, when one stands in a query at all. A `+` is how a
/// query ordinarily writes a space, which made
/// `user?x=Bearer+FAKE-…` a more canonical gap than the `%09`
/// spellings the readers already knew, while the named reader
/// beside it refused `token=expired+FAKE-…` all along.
///
/// The seat decides, and only a query is one. What stands after
/// the first `?` and before the `#` is the query, semicolons and
/// further `?` marks included, because a query's parameters
/// don't stop being a query for either; a path, a matrix
/// parameter (`;x=Bearer+…`), a fragment, a `?` inside a
/// fragment, a header with no query in it and a field's
/// `q=Bearer+…` keep their `+`, since nothing form-decodes
/// those. One target or header value reads through its spacing,
/// the way the rest of that reading does, while a line of text
/// ends a query at the spacing that ends its token, so a
/// sentence behind a link isn't the link's query. A scheme's
/// `://` opens a fresh target, which is what lets a list carry
/// a fragment and a query in one token. Escapes have already
/// come off where a caller decodes, so `%2B` in a query answers
/// as the `+` it decoded to; `?q=C%2B%2B` still runs, because
/// no scheme stands beside it. Replacing one byte with one byte
/// keeps every offset where it was.
fn query_plus_spaced(text: &str, one_value: bool) -> Option<String> {
    if !text.contains('?') || !text.contains('+') {
        return None;
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Seat {
        Path,
        Query,
        Fragment,
    }
    let mut seat = Seat::Path;
    let mut pluses = Vec::new();
    for (at, c) in text.char_indices() {
        if spacing_char(c) {
            if !one_value {
                seat = Seat::Path;
            }
            continue;
        }
        if c == ':' && text[at..].starts_with("://") {
            seat = Seat::Path;
            continue;
        }
        match c {
            '?' if seat == Seat::Path => seat = Seat::Query,
            '#' => seat = Seat::Fragment,
            '+' if seat == Seat::Query => pluses.push(at),
            _ => {}
        }
    }
    if pluses.is_empty() {
        return None;
    }
    let mut out = text.as_bytes().to_vec();
    for at in pluses {
        out[at] = b' ';
    }
    String::from_utf8(out).ok()
}

fn scheme_line_with(line: &str, index: Option<&LineIndex<'_>>, one_value: bool) -> bool {
    // A query's `+` is spacing, and the index has to be the
    // spaced text's own: its atoms are the words the `+` joined.
    if let Some(spaced) = query_plus_spaced(line, one_value) {
        let own = index.map(|_| LineIndex::new(&spaced));
        return scheme_line_with(&spaced, own.as_ref(), one_value);
    }
    let lower = line.to_ascii_lowercase();
    // A scheme's name inside a variable reference is the
    // reference, not a scheme. `$TOKEN` read as the scheme
    // `token` is what refused `Bearer $TOKEN
    // https://api.example.com/x?sha=abc123456`,
    // `token: $TOKEN https://example.com/docs` and the bare
    // `?per_page=100` beside them, while the quoted curl spelling
    // ran only because its closing quote wasn't spacing.
    let mut spans: Option<Vec<(usize, usize)>> = None;
    for scheme in AUTH_SCHEMES {
        let mut search = 0;
        while let Some(rel) = lower[search..].find(scheme) {
            let at = search + rel;
            search = at + scheme.len();
            let before_ok = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
            let after = if one_value {
                &line[search..]
            } else {
                scheme_value_span(line, search, index)
            };
            if !before_ok || !after.starts_with(spacing_char) {
                continue;
            }
            if in_variable(spans.get_or_insert_with(|| variable_spans(line)), at) {
                continue;
            }
            // A tag isn't a scheme, since the XML reader knows a
            // namespace from a value. `token` behind a colon or an
            // `=` is one, though: the guard meant for the
            // assignment key skipped `x: Token hunter` and
            // `note: Token tomorrow`, which the assignment reader
            // had judged only as a benign key's value, and a
            // capitalised scheme refuses however plain its value.
            if line[..at].ends_with('<') || line[..at].ends_with("</") {
                continue;
            }
            let value = scheme_rest(after);
            if !scheme_value_with(after, false, index) {
                continue;
            }
            let paired = !scheme_pair_assignments(value).is_empty();
            let first = value
                .trim_start_matches(['"', '\'', '`'])
                .split(spacing_char)
                .next()
                .unwrap_or("");
            let prose = !after.starts_with('\t')
                && scheme_prose(scheme, &line[at..at + scheme.len()], value);
            // Prose's first word isn't the credential, however
            // shaped a digit makes it look; what stands behind
            // that word in the scheme's segment still answers.
            let behind = if prose {
                value[value.find(spacing_char).unwrap_or(value.len())..]
                    .trim_start_matches(spacing_char)
            } else {
                value
            };
            if paired
                || (!prose
                    && credential_shaped_word(first.trim_matches(['"', '\'', '`', ',', ';'])))
                || strong_shaped_with(behind, Trailing::Scheme, index)
            {
                return true;
            }
            // Only the nearby prefix can say anything, and only
            // whether a second word stands there matters: scanning
            // the whole line for every scheme on it would be
            // quadratic on a long body.
            let from = at.saturating_sub(512);
            let from = (from..=at)
                .find(|i| line.is_char_boundary(*i))
                .unwrap_or(at);
            let prefix = trim_spacing(&line[from..at]);
            let empty = from == 0 && prefix.is_empty();
            let anchored = empty
                || prefix.ends_with([':', '=', ';', ',', '"', '\'', '`', '(', '[', '{', '|'])
                || (from == 0 && prefix.chars().all(|c| !c.is_alphabetic()));
            // A lone value, or a header's value with words after it.
            let words = value
                .split(spacing_char)
                .filter(|w| !w.is_empty())
                .take(2)
                .count();
            let prefix = if empty { "" } else { prefix };
            if prose {
                continue;
            }
            if anchored && (words <= 1 || !prefix.is_empty()) {
                return true;
            }
        }
    }
    false
}

/// Space-separated formats: a `.netrc` line, Dockerfile `ENV`, a
/// Markdown table row, and a credential name beside a shaped value
/// wherever they stand, which is the reading the scrubber always
/// gave free text while the call itself ran.
fn spaced_line_credential(
    line: &str,
    anchors: &[(String, bool)],
    line_index: Option<&LineIndex<'_>>,
) -> bool {
    if line.contains('|') {
        let cells: Vec<&str> = line.split('|').collect();
        for pair in cells.windows(2) {
            let key = trim_spacing(pair[0]).trim_matches(['*', '`', '"', '\'', ' ']);
            if !key.is_empty()
                && key.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']')
                })
                && (credential_key(key) || method_override_key(key))
                && credential_value_with(pair[1], true, true, anchors, Trailing::Config, line_index)
            {
                return true;
            }
        }
    }
    // Words with where they stand, so the value can be judged as the
    // rest of the line rather than as one token.
    let mut words: Vec<(usize, &str)> = Vec::new();
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let skipped = rest.len() - trim_spacing_start(rest).len();
        i += skipped;
        if i >= line.len() {
            break;
        }
        let end = line[i..].find(spacing_char).map_or(line.len(), |e| i + e);
        words.push((i, &line[i..end]));
        i = end;
    }
    // The format opens the line, since a sentence that merely
    // mentions a login isn't a `.netrc`.
    let netrc = words.first().is_some_and(|(_, w)| {
        matches!(
            w.to_ascii_lowercase().as_str(),
            "machine"
                | "default"
                | "login"
                | "account"
                | "macdef"
                | "set"
                | "env"
                | "arg"
                | "export"
                | "declare"
                | "local"
                | "readonly"
                | "typeset"
        )
    });
    // A command line isn't a sentence about a URL: `curl -u
    // user:…`, `git clone https://u:…@h/r` and their kin carry the
    // credential they spell, while `Link: see https://… for it`
    // keeps running because no command stands on its line.
    if words.iter().any(|(_, w)| {
        matches!(
            w.trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_ascii_lowercase()
                .as_str(),
            "curl" | "wget" | "git" | "aria2c" | "svn" | "hg" | "http" | "https"
        )
    }) {
        if embedded_url_credential(line) {
            return true;
        }
        for (index, (_, word)) in words.iter().enumerate() {
            let pair = if matches!(*word, "-u" | "--user" | "--proxy-user" | "-U") {
                words.get(index + 1).map(|(_, w)| *w)
            } else if let Some(rest) = word
                .strip_prefix("--user=")
                .or_else(|| word.strip_prefix("--proxy-user="))
            {
                Some(rest)
            } else {
                word.strip_prefix("-u").filter(|r| r.contains(':'))
            };
            if pair.is_some_and(|pair| {
                pair.split_once(':').is_some_and(|(_, pass)| {
                    !pass.trim_matches(['"', '\'', '`', ',', ';']).is_empty()
                        && !nonmaterial_value(pass.trim_matches(['"', '\'', '`', ',', ';']))
                })
            }) {
                return true;
            }
        }
    }
    for (index, (word_at, word)) in words.iter().enumerate() {
        // A tag belongs to the XML reader, which knows a namespace
        // from a value; `<token xmlns=…>` isn't a spaced assignment.
        if word.starts_with('<')
            || variable_reference_len(word.trim_matches(['"', '\'', '`', ',', ';', '}', ']', ')']))
                .is_some()
        {
            // A reference isn't a name either, quoted in a flow
            // mapping as readily as bare: the URL behind a curl
            // snippet's `$TOKEN` is the address, and the `CI:` a
            // flow mapping puts behind `"$TOKEN",` is the next
            // field, not a shaped value for the reference.
            continue;
        }
        let key = word.trim_matches(['*', '`', '"', '\'', ',', ';', '(', '[', '{', '<']);
        if key.is_empty()
            || key.contains(['=', ':', '/'])
            || !key.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']' | b'$')
            })
            || !(credential_key(key) || method_override_key(key))
        {
            continue;
        }
        let Some((next_at, next)) = words.get(index + 1) else {
            continue;
        };
        let previous = index
            .checked_sub(1)
            .map(|j| words[j].1.to_ascii_lowercase());
        let context = netrc
            || matches!(
                previous.as_deref(),
                Some("env" | "arg" | "set" | "export" | "machine" | "login" | "account")
            )
            || (index == 0
                && matches!(
                    words.first().map(|w| w.1.to_ascii_lowercase()).as_deref(),
                    Some("env" | "arg")
                ));
        let rest = &line[*next_at..];
        // English first, as in the scheme reader: the shaped test
        // treats any digit as a credential, so it claimed
        // `oauth 2.0 flows` and `basic 401 errors` before the
        // prose question below could answer.
        if scheme_prose(&key.to_ascii_lowercase(), key, rest)
            && !context
            && !line[*word_at + word.len()..*next_at].contains('\t')
        {
            continue;
        }
        if next.bytes().any(|b| b.is_ascii_alphanumeric())
            && credential_shaped_word(next.trim_matches(['"', '\'', '`', ',', ';']))
            && !nonmaterial_word(next)
            && variable_reference_len(next).is_none()
        {
            return true;
        }
        if context && credential_value_with(rest, true, true, anchors, Trailing::Config, line_index)
        {
            return true;
        }
        // A name opening the line with one plain value behind it,
        // unless the name is a scheme standing as English:
        // `basic checks` and `token tomorrow` are sentences the
        // scheme reader already left alone, and this reader
        // claiming them by word count is what kept them refused.
        // A tab is a format's furniture rather than a sentence's
        // spacing, so `token\thunter` keeps refusing.
        if scheme_prose(&key.to_ascii_lowercase(), key, rest)
            && !context
            && !line[*word_at + word.len()..*next_at].contains('\t')
        {
            continue;
        }
        if index == 0
            && words.len() == 2
            && credential_value_with(rest, true, true, anchors, Trailing::Config, line_index)
        {
            return true;
        }
    }
    false
}

/// Whether one line carries a credential, however it's spaced and
/// wherever the assignment stands on it.
///
/// This is the reading whitespace used to switch off, and then
/// position did. Canonical YAML, TOML and INI spacing refuse, and so
/// do two shell assignments, `sudo`/`env`/`declare -x -r` with their
/// flags, a YAML flow mapping and an anchor, `//`, `/* */`,
/// `<!-- -->`, `--` and `%` comments with the trailing kind beside
/// them, `<?php … ?>`, Markdown bold, a table row and a checkbox, a
/// `.netrc` line, Dockerfile `ENV` in both spellings, `token -> "…"`,
/// and every auth scheme with extra words after its value. A line
/// answers for itself rather than for the document around it, which
/// is what catches a Markdown code block's `TOKEN=…` too.
///
/// What keeps a sentence a sentence is judged per assignment, in
/// [`prefix_class`] and [`credential_value_with`]: plain words
/// in front of a plain value with plain words behind it are notes,
/// and an unquoted passphrase of plain words travels on that stated
/// bargain. A shaped or quoted credential doesn't travel for being
/// in a sentence, which is a wider refusal than the old line reader
/// made and the price of reading a second assignment at all.
fn line_credential_indexed(
    line: &str,
    anchors: &[(String, bool)],
    line_index: &LineIndex<'_>,
    fenced: bool,
) -> bool {
    let assignments = &line_index.assignments;
    let mut plain_until = 0;
    let blocks = BlockCache::default();
    for (index, assignment) in assignments.iter().enumerate() {
        let rest = &line[assignment.value_at..];
        // The separator says what may introduce the next field:
        // parameters behind an `=`, config fields behind a colon.
        let mode = if line.as_bytes()[assignment.sep_at] == b'=' {
            Trailing::Params
        } else {
            Trailing::Config
        };
        if workflow_permission_with(assignment.key, rest, mode, Some(line_index), false, false) {
            continue;
        }
        if credential_key(assignment.key) || method_override_key(assignment.key) {
            let (anchored, structured) =
                prefix_class(line, assignment.key_start, line_index, index);
            if credential_value_with(rest, anchored, structured, anchors, mode, Some(line_index)) {
                return true;
            }
        } else if benign_value_credential(
            rest,
            assignment.value_at,
            &mut plain_until,
            fenced,
            line_index,
            &blocks,
        ) {
            return true;
        }
    }
    scheme_line_with(line, Some(line_index), false)
        || spaced_line_credential(line, anchors, Some(line_index))
}

/// The YAML anchors a document defines, and whether each holds
/// anything material, on its own line or indented under it.
fn yaml_anchors(text: &str) -> Vec<(String, bool)> {
    yaml_anchors_work(text, &mut 0)
}

/// [`yaml_anchors`], charging the scan for every `&`, the names
/// it reads and the shared passes behind their values. Each line
/// shares its containers and anchor chains without borrowing a
/// line index, because an anchor's trailing questions have always
/// met an index of their own slice; the cache alone is what keeps
/// a chain of anchors, or a chain in front of one container, from
/// costing the line's square.
fn yaml_anchors_work(text: &str, work: &mut usize) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let shared_work = std::cell::Cell::new(0);
    for (index, line) in lines.iter().enumerate() {
        let line = *line;
        *work += line.len();
        let cache = ValueCache::default();
        let shared = SharedValues {
            text: line,
            cache: &cache,
            work: &shared_work,
        };
        // The indent is the line's, not each anchor's: reading it
        // per anchor charged a long margin once per anchor behind
        // it.
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let mut search = 0;
        while let Some(rel) = line[search..].find('&') {
            let at = search + rel;
            search = at + 1;
            if at > 0
                && !line[..at].ends_with(|c: char| {
                    spacing_char(c) || matches!(c, ':' | '=' | '[' | '{' | '-' | ',')
                })
            {
                continue;
            }
            let rest = &line[at + 1..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            if name.is_empty() {
                continue;
            }
            *work += name.len() + 1;
            let value = trim_spacing_start(&rest[name.len()..]);
            let material = !value.is_empty()
                && !nonmaterial_value(value.trim_end_matches([',', '}', ']']))
                && value_material_shared(value, Trailing::Config, None, Some(shared));
            let under = value.is_empty()
                && lines[index + 1..]
                    .iter()
                    .find(|next| !trim_spacing(next).is_empty())
                    .is_some_and(|next| {
                        next.len() - next.trim_start_matches([' ', '\t']).len() > indent
                    });
            out.push((name, material || block_scalar_indicator(value) || under));
        }
    }
    *work += shared_work.get();
    out
}

/// The fence standing open: its marker and length, the
/// blockquote depth it opened at, and the indent a list's
/// content begins at, when a list item opened it.
#[derive(Clone, Copy)]
struct Fence {
    marker: char,
    len: usize,
    quote: usize,
    indent: usize,
}

/// The fence a Markdown delimiter line leaves open, when the line
/// is one: at most three spaces in front of three or more
/// backticks or tildes, a closer in the same character at least
/// as long as its opener with nothing behind it, and no backtick
/// in a backtick fence's info string. A blockquote's `>` and a
/// list item's marker can introduce one the way Markdown writes
/// them, and the closer has to stand at the same quote depth and
/// within the list's own indent, so a quoted delimiter inside an
/// ordinary fence stays content. Four spaces are an indented
/// block rather than a fence, which is the same line the guard
/// draws, and a fence nobody closed runs to the end of the text
/// the way Markdown has it. A pasted margin of other spacing
/// counts where spaces would, since every other reader here
/// trims it; a tab doesn't, because that's the indented block.
fn markdown_fence(line: &str, open: Option<Fence>) -> Option<Option<Fence>> {
    let (content, quote, list) = markdown_content(line);
    // What stands in front of the marker itself. A list item's
    // content already starts at the marker, so a listed opener
    // carries no margin of its own.
    let mut spaces = 0;
    let mut bytes = 0;
    for c in content.chars() {
        if spacing_char(c) && c != '\t' && !matches!(c, '\n' | '\r') {
            spaces += 1;
            bytes += c.len_utf8();
        } else {
            break;
        }
    }
    if content[bytes..].starts_with('\t') {
        return None;
    }
    let rest = &content[bytes..];
    let marker = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let count = rest.chars().take_while(|c| *c == marker).count();
    if count < 3 {
        return None;
    }
    let info = &rest[count..];
    match open {
        Some(fence)
            if marker == fence.marker
                && count >= fence.len
                && quote == fence.quote
                && list.is_none()
                && spaces <= fence.indent + 3
                && trim_spacing(info).is_empty() =>
        {
            Some(None)
        }
        Some(_) => None,
        None if spaces > 3 => None,
        None if marker == '`' && info.contains('`') => None,
        None => Some(Some(Fence {
            marker,
            len: count,
            quote,
            indent: list.unwrap_or(0),
        })),
    }
}

/// Whether a whole text value carries a credential: every line for
/// itself, and the values that only exist across lines.
///
/// A block scalar (`token: |` and `>` with the value indented), an
/// anchor standing alone, a plain value on the next indented line or
/// in a list under the key, and a TOML multiline string all put the
/// material where a line reader can't see a key beside it, so the
/// key stays pending until the indentation says the value is over.
/// An empty `Authorization:` with `Accept:` under it at the same
/// indentation holds nothing, which is why the indentation decides
/// rather than the next line alone. Anything material indented
/// under a credential key counts, a nested mapping included, the
/// same answer the JSON reader gives `{"token":{"name":"FOO"}}`,
/// while a reference standing there whole is still a reference. A
/// plain value continuing on indented lines counts too, so the
/// one-line passphrase bargain doesn't extend to a multiline YAML
/// value. A status or a reference leaves the key pending for a
/// shaped word only: YAML reads `token: expired` with a shaped
/// value indented under it as one multiline value, and the
/// indented sentence the guide names isn't shaped like one.
fn text_credential(text: &str) -> bool {
    let text = text.replace('\r', "\n");
    let anchors = yaml_anchors(&text);
    // What a pending key is waiting for. A block scalar and an
    // empty key take any material beneath them, a plain value
    // takes any continuation, and a status, reference, boolean,
    // redaction or permission takes only a shaped word.
    #[derive(Clone, Copy, PartialEq)]
    enum Pending {
        Block,
        Empty,
        Plain,
        Shaped,
    }
    let mut pending: Option<(usize, Pending, Option<&'static str>)> = None;
    // A block comment a watched line left open, by where the whole
    // text says it ends. The per-line index can name a shaped atom
    // in a comment that closes on its own line, but a comment that
    // closes lines later puts its text where no line holds both
    // the key and the value, and a name inside it (`x: FAKE-… */`)
    // read as the named field that ended the key's wait. One line
    // can't say where such a comment ends once blocks nest — the
    // closer on the opening line may be an inner one, and whether
    // the outer block balances is a fact about the lines behind it
    // — so the spans come from the text whole, in the shared
    // reader's boundaries, and each line asks them by search.
    let block_spans: Vec<(usize, usize)> = comment_spans_work(&text, &mut 0)
        .into_iter()
        .filter(|(from, _)| {
            ["/*", "<!--", "(*"]
                .iter()
                .any(|marker| text[*from..].starts_with(marker))
        })
        .collect();
    let mut open_comment: Option<usize> = None;
    // The Markdown fence standing open, by its marker and length.
    // A delimiter inside a block comment isn't one, since the
    // comment's lines never reach the question.
    let mut fence: Option<Fence> = None;
    let mut offset = 0;
    for raw_line in text.lines() {
        let mut line = raw_line;
        let mut line_at = offset;
        offset += raw_line.len() + 1;
        if let Some(end) = open_comment {
            let line_index = LineIndex::new(line);
            let upto = end.min(line_at + line.len()) - line_at;
            // Comment text holds no fields, in any line of it.
            if strong_shaped_with(&line[..upto], Trailing::Whole, Some(&line_index)) {
                return true;
            }
            if end > line_at + line.len() {
                continue;
            }
            open_comment = None;
            // What follows the closer meets the ordinary readers,
            // with the pending key still waiting on it.
            line = &line[upto..];
            line_at += upto;
            if trim_spacing(line).is_empty() {
                continue;
            }
        }
        let fenced = match markdown_fence(line, fence) {
            Some(next) => {
                fence = next;
                false
            }
            None => fence.is_some(),
        };
        let line_index = LineIndex::new(line);
        let line_end = line_at + line.len();
        let opened_span = block_spans
            .get(block_spans.partition_point(|(_, to)| *to <= line_end))
            .filter(|(from, to)| *from >= line_at && *from < line_end && *to > line_end)
            .copied();
        let opened = opened_span.map(|(_, to)| to);
        if let Some((indent, kind, quote)) = pending {
            if let Some(quote) = quote {
                let Some(at) = line.find(quote) else {
                    if !trim_spacing(line).is_empty() {
                        return true;
                    }
                    continue;
                };
                if !trim_spacing(&line[..at]).is_empty() {
                    return true;
                }
                // The closing line answers for itself rather than
                // vanishing with the quote: shell concatenation
                // puts the value tight behind it (`TOKEN="` then
                // `"FAKE-…`), and a second assignment may stand
                // there beside it.
                if trailing_material_with(
                    &line[at + quote.len()..],
                    Trailing::Config,
                    Some(&line_index),
                ) {
                    return true;
                }
                pending = None;
                // Fall through, so the rest of the line meets the
                // ordinary readers and may leave a key of its own.
            } else {
                let mut trimmed = trim_spacing_start(line);
                if trimmed.is_empty() {
                    continue;
                }
                let line_indent = line.len() - line.trim_start_matches([' ', '\t']).len();
                let under =
                    line_indent > indent || (line_indent >= indent && trimmed.starts_with("- "));
                if kind != Pending::Block && comment_line(trimmed) {
                    // A comment under a status holds no fields in
                    // any marker, so `// note: FAKE-…` and
                    // `<!-- note: FAKE-… -->` answer like the `#`
                    // spelling rather than for the name in them.
                    // What stands behind a comment that closed on
                    // this line is another matter: judging the
                    // whole line as comment text refused
                    // `token: expired,` with `/* build */ sha:
                    // abc123456` under it, although the sha stands
                    // under its own name. Take each ended comment
                    // off, shaped words inside it judged first, and
                    // let the remainder meet the pending key's
                    // ordinary reading below, indentation included.
                    let mut rest_at = line.len() - trimmed.len();
                    let mut waiting = false;
                    while comment_line(trimmed) {
                        let Some((from, to)) = line_index
                            .comments
                            .iter()
                            .find(|(from, _)| *from == rest_at)
                            .copied()
                        else {
                            // A tight `;` introducing an assignment,
                            // or a flag: not a comment here at all.
                            break;
                        };
                        // A block's end is the whole text's answer,
                        // since this line's index stops a nested
                        // comment at the closer it fell back to.
                        let to = block_spans
                            .get(block_spans.partition_point(|(start, _)| *start < line_at + from))
                            .filter(|(start, _)| *start == line_at + from)
                            .map(|(_, end)| end.saturating_sub(line_at).min(line.len()))
                            .unwrap_or(to);
                        if line_index.strong_in(from, to) {
                            return true;
                        }
                        if to >= line.len() {
                            waiting = true;
                            break;
                        }
                        trimmed = trim_spacing_start(&line[to..]);
                        rest_at = line.len() - trimmed.len();
                        if trimmed.is_empty() {
                            waiting = true;
                            break;
                        }
                    }
                    if waiting {
                        if kind != Pending::Plain {
                            open_comment = opened;
                        }
                        continue;
                    }
                }
                // YAML's explicit value for a key spelled with `?`
                // on the line above, or any colon opening the line
                // a pending key was waiting on.
                if kind == Pending::Empty && trimmed.starts_with(':') {
                    if credential_value_with(
                        &trimmed[1..],
                        true,
                        true,
                        &anchors,
                        Trailing::Config,
                        Some(&line_index),
                    ) {
                        return true;
                    }
                    pending = None;
                } else if under {
                    match kind {
                        Pending::Shaped => {
                            if line_credential_indexed(line, &anchors, &line_index, fenced) {
                                return true;
                            }
                            // A shaped word under its own name is that
                            // field's data; standing bare under the
                            // credential key, it's the value's
                            // continuation.
                            if line_assignments(trimmed).is_empty()
                                && strong_shaped_with(trimmed, Trailing::Whole, Some(&line_index))
                            {
                                return true;
                            }
                            continue;
                        }
                        Pending::Plain => return true,
                        Pending::Block | Pending::Empty => {
                            let value = trimmed.strip_prefix("- ").unwrap_or(trimmed);
                            if nonmaterial_value(value) {
                                pending = Some((indent, Pending::Shaped, None));
                                continue;
                            }
                            return true;
                        }
                    }
                } else if kind != Pending::Plain
                    && line_assignments(trimmed).is_empty()
                    && strong_shaped_with(trimmed, Trailing::Whole, Some(&line_index))
                {
                    // A bare shaped line the pending key was still
                    // waiting on, indented or not: a JSON body
                    // string spells `id-token: write` and the value
                    // on the next line with no indentation at all,
                    // and a named field in between is what ends the
                    // wait rather than the margin.
                    return true;
                } else {
                    pending = None;
                }
            }
        }
        if pending.is_some() {
            continue;
        }
        // A strict container this line opens with answers for its
        // strings wherever the line stands — in a fence, under a
        // heading, behind a paragraph, quoted or listed — since
        // no assignment introduces it for the readers below to
        // find. The gate keeps an ordinary line off the shape
        // reader entirely.
        let (content, _, _) = markdown_content(line);
        let content = trim_spacing_start(content);
        if (content.starts_with(['[', '{', '#', ';', '%'])
            || ["//", "/*", "<!--", "(*", "--"]
                .iter()
                .any(|marker| content.starts_with(marker)))
            && opening_containers_credential(content.as_bytes())
        {
            return true;
        }
        if line_credential_indexed(line, &anchors, &line_index, fenced) {
            return true;
        }
        if !line.trim().chars().any(char::is_whitespace) && shaped_credential(line.trim()) {
            return true;
        }
        // Does this line leave a credential key waiting for its value?
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len()
            + if trim_spacing_start(line).starts_with("- ") {
                2
            } else {
                0
            };
        // YAML's explicit key, whose colon stands on a later line.
        let explicit = trim_spacing_start(line)
            .strip_prefix("- ")
            .unwrap_or(trim_spacing_start(line));
        if let Some(key) = explicit.strip_prefix("? ") {
            let key = trim_spacing(key).trim_matches(['"', '\'', '`']);
            if credential_key(key) || method_override_key(key) {
                pending = Some((indent, Pending::Empty, None));
                continue;
            }
        }
        for assignment in &line_index.assignments {
            if !(credential_key(assignment.key) || method_override_key(assignment.key)) {
                continue;
            }
            let mut rest = trim_spacing_start(&line[assignment.value_at..]);
            let mode = if line.as_bytes()[assignment.sep_at] == b'=' {
                Trailing::Params
            } else {
                Trailing::Config
            };
            if workflow_permission_with(assignment.key, rest, mode, Some(&line_index), false, false)
            {
                pending = Some((indent, Pending::Shaped, None));
                continue;
            }
            if let Some(r) = rest.strip_prefix('=') {
                rest = trim_spacing_start(r);
            }
            let stripped = strip_yaml_prefixes_shared(rest, Some(line_index.shared()));
            let block = block_scalar_indicator(rest) || block_scalar_indicator(stripped);
            // An unclosed multiline or ordinary quote.
            let quote = ["\"\"\"", "'''", "\"", "'"].into_iter().find(|q| {
                stripped.strip_prefix(q).is_some_and(|inner| {
                    // A TOML multiline string with its value inside it
                    // on one line was already judged as a quoted value.
                    !inner.contains(q)
                })
            });
            if let Some(quote) = quote {
                // The quote stays open whatever its first line
                // holds. A material opening already refused on its
                // own line, so what reaches here is empty or a
                // status, boolean, reference or placeholder — and
                // remembering only the empty ones is what let
                // `TOKEN="expired` with the value on the next line
                // run in every quoting. A quoted value that
                // continues with anything at all isn't the status
                // it opened as, while one that closes on spacing
                // still is.
                pending = Some((indent, Pending::Block, Some(quote)));
                continue;
            }
            let empty = stripped.is_empty()
                || stripped.starts_with('#')
                || stripped.starts_with("//")
                // An anchor or a tag standing alone.
                || (stripped.starts_with(['&', '!'])
                    && !contains_spacing_shared(
                        trim_spacing(stripped),
                        Some(line_index.shared()),
                    ));
            // A plain value can also continue on indented lines,
            // which is a YAML multiline value rather than the
            // unquoted passphrase one line holds.
            let plain = !empty
                && !block
                && variable_reference_len_with(stripped, Some(&line_index)).is_none()
                && scheme_opening(stripped).is_none()
                && status_word_len(stripped, |c| {
                    spacing_char(c) || matches!(c, ',' | ';' | '}')
                })
                .is_none()
                && quoted_run(stripped).is_none()
                && empty_value_len_shared(stripped, Some(line_index.shared())).is_none()
                && !stripped.starts_with(['&', ';', ',', '|', '?', '}', ']', ')', '*', '<']);
            pending = Some((
                indent,
                if block {
                    Pending::Block
                } else if empty {
                    Pending::Empty
                } else if plain {
                    Pending::Plain
                } else {
                    Pending::Shaped
                },
                None,
            ));
        }
        // A block comment this credential line left open stays
        // watched across its lines. A plain value in a sentence
        // doesn't watch one, since its line was prose.
        if matches!(pending, Some((_, kind, None)) if kind != Pending::Plain)
            || (opened.is_some()
                && std::iter::once(line)
                    .chain(
                        line_index
                            .assignments
                            .iter()
                            .map(|assignment| &line[assignment.value_at..]),
                    )
                    .any(|candidate| {
                        // A scheme whose value held nothing — a
                        // reference, a redaction, a descriptive
                        // challenge — leaves no credential key pending,
                        // yet its trailing comment answers on its own
                        // line, so a comment it leaves open is watched
                        // too. Scheme prose holds a plain word here,
                        // which is what keeps `basic checks` prose.
                        scheme_opening(candidate).is_some_and(|after| {
                            !scheme_value_with(after, false, Some(&line_index))
                        })
                    }))
        {
            open_comment = opened;
            // This line's own share of the comment answers too,
            // since its index stopped a nested block at an inner
            // closer and read what followed as a field.
            if opened_span.is_some_and(|(from, _)| line_index.strong_in(from - line_at, line.len()))
            {
                return true;
            }
        }
    }
    false
}

/// Whether a key names a GraphQL document: `query`, `a[query]` or
/// `query[text]`, but not `search_query`, which is text.
fn query_key(key: &str) -> bool {
    key.split(['[', ']', '.'])
        .any(|s| s.eq_ignore_ascii_case("query"))
}

/// Skip GraphQL's ignored text — spacing, a byte order mark and
/// comments, with commas too when the place allows them — and say
/// whether a comma stood there.
fn gql_skip(text: &str, i: &mut usize, commas: bool) -> bool {
    let mut comma = false;
    loop {
        let rest = &text[*i..];
        if let Some(c) = rest.chars().next() {
            if spacing_char(c) {
                *i += c.len_utf8();
                continue;
            }
            if commas && c == ',' {
                comma = true;
                *i += 1;
                continue;
            }
            if c == '#' {
                *i += rest.find('\n').unwrap_or(rest.len());
                continue;
            }
        }
        return comma;
    }
}

fn gql_name<'a>(text: &'a str, i: &mut usize) -> Option<&'a str> {
    let rest = &text[*i..];
    let first = rest.bytes().next()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    *i += len;
    Some(&rest[..len])
}

fn gql_string(text: &str, i: &mut usize) -> bool {
    let rest = &text[*i..];
    if let Some(inner) = rest.strip_prefix("\"\"\"") {
        return match inner.find("\"\"\"") {
            Some(end) => {
                *i += 3 + end + 3;
                true
            }
            None => false,
        };
    }
    let Some(inner) = rest.strip_prefix('"') else {
        return false;
    };
    let mut chars = inner.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '"' => {
                *i += 1 + at + 1;
                return true;
            }
            '\n' => return false,
            _ => {}
        }
    }
    false
}

fn gql_value(text: &str, i: &mut usize, depth: usize) -> bool {
    if depth > 128 {
        return false;
    }
    gql_skip(text, i, false);
    let rest = &text[*i..];
    match rest.bytes().next() {
        Some(b'$') => {
            *i += 1;
            gql_name(text, i).is_some()
        }
        Some(b'"') => gql_string(text, i),
        Some(b'[') => {
            *i += 1;
            loop {
                gql_skip(text, i, true);
                if text[*i..].starts_with(']') {
                    *i += 1;
                    return true;
                }
                if !gql_value(text, i, depth + 1) {
                    return false;
                }
            }
        }
        Some(b'{') => {
            *i += 1;
            loop {
                gql_skip(text, i, true);
                if text[*i..].starts_with('}') {
                    *i += 1;
                    return true;
                }
                if gql_name(text, i).is_none() {
                    return false;
                }
                gql_skip(text, i, false);
                if !text[*i..].starts_with(':') {
                    return false;
                }
                *i += 1;
                if !gql_value(text, i, depth + 1) {
                    return false;
                }
            }
        }
        Some(b'-' | b'0'..=b'9') => {
            let len = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-')))
                .unwrap_or(rest.len());
            let number = &rest[..len];
            let valid = number.bytes().any(|b| b.is_ascii_digit())
                && number
                    .trim_start_matches('-')
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_digit())
                && number
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-' | b'e' | b'E'));
            if valid {
                *i += len;
            }
            valid
        }
        _ => gql_name(text, i).is_some(),
    }
}

fn gql_arguments(text: &str, i: &mut usize, depth: usize) -> bool {
    if !text[*i..].starts_with('(') {
        return false;
    }
    *i += 1;
    let mut any = false;
    loop {
        gql_skip(text, i, true);
        if text[*i..].starts_with(')') {
            *i += 1;
            return any;
        }
        if gql_name(text, i).is_none() {
            return false;
        }
        gql_skip(text, i, false);
        if !text[*i..].starts_with(':') {
            return false;
        }
        *i += 1;
        if !gql_value(text, i, depth + 1) {
            return false;
        }
        any = true;
    }
}

fn gql_directives(text: &str, i: &mut usize, depth: usize) -> Option<bool> {
    let mut any = false;
    loop {
        gql_skip(text, i, false);
        if !text[*i..].starts_with('@') {
            return Some(any);
        }
        *i += 1;
        gql_name(text, i)?;
        gql_skip(text, i, false);
        if text[*i..].starts_with('(') && !gql_arguments(text, i, depth) {
            return None;
        }
        any = true;
    }
}

/// One selection set by GraphQL's own grammar, as whether real
/// selection furniture stood in it (arguments, directives, a
/// fragment or a nested set), how many selections and aliases it
/// holds, and whether commas separated them.
fn gql_selection_set(
    text: &str,
    i: &mut usize,
    depth: usize,
) -> Option<(bool, usize, usize, bool)> {
    if depth > 128 || !text[*i..].starts_with('{') {
        return None;
    }
    *i += 1;
    let (mut furniture, mut selections, mut aliases, mut comma) = (false, 0, 0, false);
    loop {
        comma |= gql_skip(text, i, true);
        if text[*i..].starts_with('}') {
            *i += 1;
            return (selections > 0).then_some((furniture, selections, aliases, comma));
        }
        selections += 1;
        if text[*i..].starts_with("...") {
            furniture = true;
            *i += 3;
            gql_skip(text, i, false);
            let name = gql_name(text, i);
            match name {
                Some("on") => {
                    gql_skip(text, i, false);
                    gql_name(text, i)?;
                    gql_directives(text, i, depth)?;
                    gql_skip(text, i, false);
                    gql_selection_set(text, i, depth + 1)?;
                }
                Some(_) => {
                    gql_directives(text, i, depth)?;
                }
                None => {
                    gql_directives(text, i, depth)?;
                    gql_skip(text, i, false);
                    gql_selection_set(text, i, depth + 1)?;
                }
            }
            continue;
        }
        gql_name(text, i)?;
        gql_skip(text, i, false);
        if text[*i..].starts_with(':') {
            // An alias's field is a name. A nested mapping, a
            // variable, an email address or a parenthesised word
            // behind the colon is what a YAML flow mapping writes,
            // and none of them can stand here.
            aliases += 1;
            *i += 1;
            gql_skip(text, i, false);
            gql_name(text, i)?;
            gql_skip(text, i, false);
        }
        if text[*i..].starts_with('(') {
            if !gql_arguments(text, i, depth) {
                return None;
            }
            furniture = true;
        }
        if gql_directives(text, i, depth)? {
            furniture = true;
        }
        gql_skip(text, i, false);
        if text[*i..].starts_with('{') {
            gql_selection_set(text, i, depth + 1)?;
            furniture = true;
        }
    }
}

/// Whether text opens like a GraphQL document, comments and a byte
/// order mark aside: an operation or fragment, or a selection set
/// that isn't JSON.
fn looks_like_graphql(text: &str) -> bool {
    let mut rest = text.trim().trim_start_matches('\u{feff}').trim_start();
    while rest.starts_with('#') {
        rest = rest.split_once('\n').map_or("", |(_, r)| r).trim_start();
    }
    if rest.starts_with('{') {
        // A bare brace answers by GraphQL's grammar rather than by
        // the characters in it. An inner brace, an `@`, a `$` or an
        // ellipsis used to claim canonical YAML flow for the code
        // reading, where the alias rule read the value as a field
        // name: an email address, a nested `labels:`, a variable
        // or a note ending in `...` all ran, and a shell brace
        // group with no colon did too. None of those parses as a
        // selection set, since an alias's field is a name, a set
        // holding `=` assignments isn't one, and the whole text
        // has to be the set. Key-colon pairs separated by commas
        // are a mapping even when they could parse as aliases,
        // however much furniture their values carry, and a flat
        // alias with no furniture stays the mapping it could be.
        // The price is an anonymous alias-only document written
        // that way under a key that doesn't say `query`, which the
        // code reading still gets wherever the key does say it.
        if looks_like_json(rest.as_bytes()) {
            return false;
        }
        let mut i = 0;
        let Some((furniture, selections, aliases, comma)) = gql_selection_set(rest, &mut i, 0)
        else {
            return false;
        };
        gql_skip(rest, &mut i, true);
        return i >= rest.len() && !(comma && aliases == selections) && (furniture || aliases == 0);
    }
    ["query", "mutation", "subscription", "fragment"]
        .iter()
        .any(|word| {
            rest.strip_prefix(word).is_some_and(|after| {
                // `query: {token: …}` is a config key, not an
                // operation; an operation's name, variables,
                // directives or selection set follow the word.
                after
                    .chars()
                    .next()
                    .is_some_and(|c| spacing_char(c) || matches!(c, '{' | '(' | '@' | '#'))
                    && rest.contains('{')
            })
        })
}

// One string literal at `at`, as its contents and the byte after
// it. Block strings stand raw; a regular string's escapes come
// off, so `"token: …\nname: x"` gets read as the lines it is.
fn graphql_string_at(text: &str, at: usize) -> Option<(String, usize)> {
    let tail = &text[at..];
    if let Some(inner) = tail.strip_prefix("\"\"\"") {
        return Some(match inner.find("\"\"\"") {
            Some(e) => (inner[..e].to_string(), at + 3 + e + 3),
            None => (inner.to_string(), text.len()),
        });
    }
    let inner = tail.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, at + 1 + i + 1)),
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 't')) => out.push('\t'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 'b')) => out.push('\u{8}'),
                Some((_, 'f')) => out.push('\u{c}'),
                // `\u0074oken` is the word it spells, in either
                // the fixed or the braced spelling.
                Some((_, 'u')) => {
                    let mut digits = String::new();
                    let mut lookahead = chars.clone();
                    if matches!(lookahead.next(), Some((_, '{'))) {
                        chars = lookahead;
                        for (_, d) in chars.by_ref() {
                            if d == '}' {
                                break;
                            }
                            digits.push(d);
                        }
                    } else {
                        for _ in 0..4 {
                            match chars.next() {
                                Some((_, d)) => digits.push(d),
                                None => break,
                            }
                        }
                    }
                    out.push(
                        u32::from_str_radix(&digits, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .unwrap_or('?'),
                    );
                }
                Some((_, other)) => out.push(other),
                None => break,
            },
            _ => out.push(c),
        }
    }
    Some((out, text.len()))
}

/// Where a variable default that feeds a credential argument
/// stands, when one does. Indirection through a short name is how
/// GraphQL is normally written, so `query Q($x: String = "…") {
/// y(token: $x) }` can't answer from `$x`'s own name, and refusing
/// every string default would break ordinary documents instead.
/// The scan tracks definitions and the variables a credential
/// argument's whole value uses — directly, in a list, or nested in
/// an input object, in a directive as readily as a field — within
/// each operation, with a fragment's uses matching the operation
/// that spreads it. A default under a benign argument, a variable
/// supplied rather than defaulted, and a nonmaterial default all
/// keep running.
fn graphql_feeding_default(text: &str) -> Option<usize> {
    // One GraphQL value at `at`, as the byte after it. Values are
    // self-delimiting, so a field after this one in an input
    // object can't lend it a variable.
    fn value_end(text: &str, at: usize) -> usize {
        let mut i = at;
        gql_skip(text, &mut i, false);
        let start = i;
        if gql_value(text, &mut i, 0) {
            i
        } else {
            start
        }
    }
    fn value_material(text: &str, at: usize, end: usize) -> bool {
        let value = text[at..end].trim();
        if value.starts_with('"') {
            return graphql_string_at(value, 0).is_some_and(|(s, _)| !nonmaterial_value(&s));
        }
        if value.starts_with(['[', '{']) {
            // Any material leaf, field names aside.
            let mut i = 0;
            while i < value.len() {
                let rest = &value[i..];
                match rest.bytes().next() {
                    Some(b'"') => {
                        let Some((s, next)) = graphql_string_at(value, i) else {
                            return false;
                        };
                        if !nonmaterial_value(&s) {
                            return true;
                        }
                        i = next;
                    }
                    Some(b'#') => {
                        i += rest.find('\n').unwrap_or(rest.len());
                    }
                    Some(b) if b.is_ascii_alphabetic() || b == b'_' => {
                        let Some(name) = gql_name(value, &mut i) else {
                            return false;
                        };
                        let mut after = i;
                        gql_skip(value, &mut after, false);
                        if !value[after..].starts_with(':')
                            && !matches!(name, "null" | "true" | "false")
                            && !nonmaterial_word(name)
                        {
                            return true;
                        }
                    }
                    Some(b'-' | b'0'..=b'9') => return true,
                    _ => i += rest.chars().next().map_or(1, char::len_utf8),
                }
            }
            return false;
        }
        !value.is_empty()
            && !value.starts_with('$')
            && !matches!(value, "null" | "true" | "false" | "[]" | "{}")
            && !nonmaterial_word(value)
    }
    // Every variable a value uses, strings and comments aside.
    fn variables_in(text: &str, mut at: usize, end: usize) -> Vec<String> {
        let mut out = Vec::new();
        while at < end {
            match text[at..].bytes().next() {
                Some(b'"') => {
                    let mut k = at;
                    if gql_string(text, &mut k) {
                        at = k;
                    } else {
                        at += 1;
                    }
                }
                Some(b'#') => {
                    at += text[at..end].find('\n').unwrap_or(end - at);
                }
                Some(b'$') => {
                    at += 1;
                    if let Some(variable) = gql_name(text, &mut at) {
                        out.push(variable.to_string());
                    }
                }
                _ => at += text[at..].chars().next().map_or(1, char::len_utf8),
            }
        }
        out
    }
    // One scope per definition in the document, the anonymous
    // operation first: whether it's a fragment, and the name a
    // spread reaches it by. A fragment's uses belong only to the
    // operations that spread it, however many other operations
    // reuse the variable's name, so the spreads stand beside the
    // definitions and uses rather than a fragment flag matching
    // every operation in the document.
    let mut scopes: Vec<(bool, Option<String>)> = vec![(false, None)];
    let mut spreads: Vec<(usize, String)> = Vec::new();
    // (scope, name, where its default stands, material, the
    // variables its default names)
    let mut definitions: Vec<(usize, String, usize, bool, Vec<String>)> = Vec::new();
    let mut uses: Vec<(usize, String)> = Vec::new();
    let (mut i, mut parens, mut braces) = (0, 0i32, 0i32);
    let mut scope = 0usize;
    while i < text.len() {
        let rest = &text[i..];
        match rest.bytes().next() {
            Some(b'#') => i += rest.find('\n').unwrap_or(rest.len()),
            Some(b'"') => {
                let mut j = i;
                if gql_string(text, &mut j) {
                    i = j;
                } else {
                    i += 1;
                }
            }
            Some(b'(') => {
                parens += 1;
                i += 1;
            }
            Some(b')') => {
                parens -= 1;
                i += 1;
            }
            Some(b'.') if rest.starts_with("...") && parens <= 0 => {
                i += 3;
                gql_skip(text, &mut i, false);
                // An inline fragment (`... on Query`, `... @dir`)
                // stands in its own operation; only a named spread
                // reaches another scope.
                if let Some(name) = gql_name(text, &mut i) {
                    if name != "on" {
                        spreads.push((scope, name.to_string()));
                    }
                }
            }
            Some(b'{') => {
                braces += 1;
                i += 1;
            }
            Some(b'}') => {
                braces -= 1;
                i += 1;
            }
            Some(b'$') => {
                let start = i;
                i += 1;
                let Some(name) = gql_name(text, &mut i).map(str::to_string) else {
                    continue;
                };
                let mut j = i;
                gql_skip(text, &mut j, false);
                if !text[j..].starts_with(':') {
                    continue;
                }
                // A definition: the type, then a default or the
                // directives that follow it.
                j += 1;
                loop {
                    gql_skip(text, &mut j, false);
                    if text[j..].starts_with(['[', ']', '!']) {
                        j += 1;
                    } else if gql_name(text, &mut j).is_none() {
                        break;
                    }
                }
                gql_skip(text, &mut j, false);
                if text[j..].starts_with('=') {
                    j += 1;
                    gql_skip(text, &mut j, false);
                    let end = value_end(text, j);
                    definitions.push((
                        scope,
                        name,
                        start,
                        value_material(text, j, end),
                        variables_in(text, j, end),
                    ));
                } else {
                    definitions.push((scope, name, start, false, Vec::new()));
                }
            }
            Some(b) if b.is_ascii_alphabetic() || b == b'_' => {
                let Some(name) = gql_name(text, &mut i).map(str::to_string) else {
                    i += 1;
                    continue;
                };
                if parens == 0
                    && braces == 0
                    && matches!(
                        name.as_str(),
                        "query" | "mutation" | "subscription" | "fragment"
                    )
                {
                    scope = scopes.len();
                    let fragment_name = if name == "fragment" {
                        gql_skip(text, &mut i, false);
                        gql_name(text, &mut i).map(str::to_string)
                    } else {
                        None
                    };
                    scopes.push((name == "fragment", fragment_name));
                    continue;
                }
                let mut j = i;
                gql_skip(text, &mut j, false);
                if parens <= 0
                    || !text[j..].starts_with(':')
                    || !(credential_key(&name) || method_override_key(&name))
                {
                    continue;
                }
                j += 1;
                let end = value_end(text, j);
                for variable in variables_in(text, j, end) {
                    uses.push((scope, variable));
                }
            }
            _ => i += rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    // The scopes one scope reaches: itself, and every fragment
    // it spreads, through fragments those fragments spread, with
    // a cycle visiting each scope once. A name defined twice
    // reaches both, since a document that does that has no single
    // fragment for the spread to mean.
    let reaches = |from: usize| {
        let mut seen = vec![false; scopes.len()];
        let mut stack = vec![from];
        while let Some(at) = stack.pop() {
            if std::mem::replace(&mut seen[at], true) {
                continue;
            }
            for (in_scope, name) in &spreads {
                if *in_scope == at {
                    for (candidate, (fragment, fragment_name)) in scopes.iter().enumerate() {
                        if *fragment && fragment_name.as_deref() == Some(name.as_str()) {
                            stack.push(candidate);
                        }
                    }
                }
            }
        }
        seen
    };
    definitions.iter().enumerate().find_map(|(at, definition)| {
        let (in_scope, _, cut, material, _) = definition;
        if !material {
            return None;
        }
        let seen = reaches(*in_scope);
        // The definition feeds a credential argument directly, or
        // through another default that names it. GraphQL doesn't
        // allow `$y: String = $x`, but the text still carries the
        // value, and cutting from the first definition is what
        // keeps the scrubber from leaving it standing.
        let mut feeding = vec![false; definitions.len()];
        let mut stack = vec![at];
        let mut used = false;
        while let Some(current) = stack.pop() {
            if std::mem::replace(&mut feeding[current], true) {
                continue;
            }
            let (_, name, ..) = &definitions[current];
            used |= uses
                .iter()
                .any(|(used_in, used_name)| used_name == name && seen[*used_in]);
            for (candidate, (candidate_scope, _, _, _, defaults)) in definitions.iter().enumerate()
            {
                if candidate_scope == in_scope && defaults.iter().any(|d| d == name) {
                    stack.push(candidate);
                }
            }
        }
        used.then_some(*cut)
    })
}

/// Whether a GraphQL document carries a credential in its arguments.
///
/// A collected document is code rather than prose, so the spaces
/// GraphQL is written with don't exempt it: an argument or object
/// field naming a credential refuses with any material value, a
/// variable's default value included, and a string literal answers
/// for what it wholly holds. Reading the syntax is what keeps the
/// ordinary document running beside it. An alias (`token: viewer`),
/// a variable used rather than supplied (`token: $token`), a comment
/// and a sentence inside a `body:` string all stay what they are,
/// which a flat named-parameter scan over the document couldn't say.
fn graphql_credential(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut parens = 0i32;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                i = text[i..].find('\n').map_or(text.len(), |e| i + e);
            }
            b'"' => {
                let (content, end) = graphql_string_at(text, i).unwrap_or_default();
                if field_value_credential(&content) {
                    return true;
                }
                i = end.max(i + 1);
            }
            b'(' => {
                parens += 1;
                i += 1;
            }
            b')' => {
                parens -= 1;
                i += 1;
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let name = &text[start..i];
                let variable = text[..start].trim_end().ends_with('$');
                let after = text[i..].trim_start();
                let Some(value) = after.strip_prefix(':').map(str::trim_start) else {
                    continue;
                };
                if !(credential_key(name) || method_override_key(name)) {
                    continue;
                }
                // A variable definition supplies a credential only
                // through its default; the type after the colon
                // isn't one.
                let value = if variable {
                    let head = value.split([',', ')', '{']).next().unwrap_or("");
                    match head.split_once('=') {
                        Some((_, default)) => default.trim(),
                        None => continue,
                    }
                } else {
                    value
                };
                let material = if value.starts_with('"') {
                    graphql_string_at(value, 0).is_some_and(|(s, _)| !nonmaterial_value(&s))
                } else if value.starts_with('$') {
                    false
                } else {
                    let word = value
                        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ')' | '}' | ']'))
                        .next()
                        .unwrap_or("");
                    !word.is_empty()
                        && !matches!(word, "null" | "false" | "true" | "[]" | "{}")
                        && !nonmaterial_word(word)
                        // Outside parentheses a name after a colon is
                        // an alias's field. A number, list or object
                        // can't be one, so `{token: 123456}` is an
                        // assignment however it arrived.
                        && (parens > 0
                            || word
                                .bytes()
                                .next()
                                .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'[' | b'{')))
                };
                if material {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    graphql_feeding_default(text).is_some()
}

/// A GraphQL document under a `query` key, judged as code whatever
/// shape it opens with, with JSON or XML standing there read as
/// itself and an encoded spelling read beside the plain one.
fn query_value_credential(value: &str) -> bool {
    let trimmed = value.trim();
    if looks_like_json(trimmed.as_bytes())
        || plain_container(trimmed.as_bytes()).is_some()
        || trimmed.starts_with('<')
    {
        return field_value_credential(value);
    }
    graphql_credential(value)
        || percent_decoded(value).is_none_or(|d| d != value && graphql_credential(&d))
}

/// Whether one api field or JSON string value carries a credential,
/// encoded spellings included. The shape of what stands there decides
/// the reading rather than whether it happens to hold whitespace:
/// JSON reads as JSON and JSON that won't parse is uninspectable, XML
/// reads as XML, a GraphQL document reads as code, and every other
/// line answers for the assignment it opens with. A sentence stays a
/// sentence, since `body=see https://u:pw@… for it` is text gh posts
/// and a Markdown body mentioning `token=example` in one is notes.
fn field_value_credential(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    let Some(decoded) = percent_decoded(value) else {
        return true;
    };
    let candidates = if decoded.trim() == value {
        vec![value]
    } else {
        vec![value, decoded.trim()]
    };
    for candidate in candidates {
        if plain_container_credential(candidate.as_bytes()) {
            return true;
        }
        if looks_like_json(candidate.as_bytes()) {
            // JSON that won't parse — depth, trailing bytes, a second
            // document, a mark — is uninspectable, not clean text.
            match Json::parse(candidate.as_bytes()) {
                Some(json) if json_credential(&json) => return true,
                Some(_) => continue,
                None => return true,
            }
        }
        if candidate.trim_start_matches('\u{feff}').starts_with('<')
            && (xml_credential(candidate) || override_parameter(candidate))
        {
            return true;
        }
        // A document gets the code reading and only that, since its
        // aliases and body strings aren't assignments.
        if looks_like_graphql(candidate) {
            if graphql_credential(candidate) {
                return true;
            }
            continue;
        }
        // Each line answers for itself, and a key whose value
        // stands on later lines stays pending across them.
        // A decoded newline between a scheme and its value puts
        // them on different lines, where no line reader holds
        // both: `Bearer%0A…` travelled in a field while `%20`
        // refused. The scheme question therefore also meets the
        // text whole, spacing being spacing however it's spelled.
        if text_credential(candidate) || scheme_line_credential(candidate) {
            return true;
        }
    }
    false
}

/// Whether text carries a URL with userinfo of its own, wherever the
/// URL stands. A named-parameter scan can't see
/// `callback=https://u:…@evil.example/x`, because `callback` names
/// no credential and the password isn't a parameter of anything; a
/// token standing where the user name belongs counts too, since it
/// can't be told from somebody else's user name. An authority is an
/// authority however it's introduced — a scheme with its slashes
/// half-spelled, or a bare run of separators — because requiring
/// `://` here while the target parser reads `//evil.example/x` as a
/// host was exactly the disagreement `callback=//…@evil.example/x`
/// rode through. `git` and `x-access-token` with nothing after them
/// stay, as they do on a target.
fn embedded_url_credential(text: &str) -> bool {
    let bytes = text.as_bytes();
    let authority_credential = |after: &str| {
        let end = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '/' | '\\' | '?' | '#' | '"' | '\'' | '`' | '<' | '>')
            })
            .unwrap_or(after.len());
        after[..end]
            .rsplit_once('@')
            .is_some_and(|(userinfo, host)| {
                !host.is_empty()
                    && (userinfo.contains(':') || !matches!(userinfo, "git" | "x-access-token"))
            })
    };
    let lower = text.to_ascii_lowercase();
    for i in 0..bytes.len() {
        // A run of at least two separators, at its first byte only.
        if matches!(bytes[i], b'/' | b'\\') && (i == 0 || !matches!(bytes[i - 1], b'/' | b'\\')) {
            let rest = text[i..].trim_start_matches(['/', '\\']);
            if text.len() - i - rest.len() >= 2 && authority_credential(rest) {
                return true;
            }
        }
        // A known scheme may stand half-spelled, slashes or none.
        if bytes[i] == b':'
            && KNOWN_SCHEMES.iter().any(|scheme| {
                i >= scheme.len()
                    && lower.is_char_boundary(i - scheme.len())
                    && &lower[i - scheme.len()..i] == *scheme
            })
            && authority_credential(text[i + 1..].trim_start_matches(['/', '\\']))
        {
            return true;
        }
    }
    false
}

/// Where the tag opening `text` ends, just after its `>`, with a `>`
/// inside a quoted attribute left where it belongs.
fn xml_tag_end(text: &str) -> Option<usize> {
    let mut quote = None;
    for (i, b) in text.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if matches!(b, b'"' | b'\'') => quote = Some(b),
            None if b == b'>' => return Some(i + 1),
            None => {}
        }
    }
    None
}

/// A tag's name, attributes, and whether it closes or closes itself.
type XmlTagParts<'a> = (&'a str, Vec<(&'a str, &'a str)>, bool, bool);

/// The parts of the text between a tag's brackets, when it's a tag
/// at all.
fn xml_tag_parts(tag: &str) -> Option<XmlTagParts<'_>> {
    let tag = tag.trim();
    let (closing, tag) = match tag.strip_prefix('/') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, tag),
    };
    if tag.is_empty() || tag.starts_with(['!', '?']) {
        return None;
    }
    let name_end = tag
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(tag.len());
    let (name, mut rest) = (&tag[..name_end], &tag[name_end..]);
    if name.is_empty() {
        return None;
    }
    let mut attrs = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() || rest == "/" {
            break;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '=' | '/'))
            .unwrap_or(rest.len());
        if end == 0 {
            rest = &rest[1..];
            continue;
        }
        let attr = &rest[..end];
        rest = rest[end..].trim_start();
        let Some(after) = rest.strip_prefix('=') else {
            attrs.push((attr, ""));
            continue;
        };
        let after = after.trim_start();
        let (value, tail) = match after.chars().next().filter(|c| matches!(c, '"' | '\'')) {
            Some(quote) => {
                let inner = &after[quote.len_utf8()..];
                match inner.find(quote) {
                    Some(e) => (&inner[..e], &inner[e + quote.len_utf8()..]),
                    None => (inner, ""),
                }
            }
            None => {
                let e = after
                    .find(|c: char| c.is_whitespace() || c == '/')
                    .unwrap_or(after.len());
                (&after[..e], &after[e..])
            }
        };
        attrs.push((attr, value));
        rest = tail;
    }
    Some((name, attrs, closing, tag.trim_end().ends_with('/')))
}

/// Every tag in `text`, as `(start, after the tag, between the
/// brackets)`. A comment or CDATA opening steps over its own marker
/// rather than swallowing what follows, since the bytes travel
/// either way. A processing instruction goes whole when it closes,
/// and steps over its own marker when it doesn't — the scrubber's
/// earlier passes can eat the `?>`, and skipping to the end there
/// hid every element behind a pretty-printed declaration.
fn xml_tags(text: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(open) = text[i..].find('<') {
        let start = i + open;
        let tail = &text[start..];
        if tail.starts_with("<!--") {
            i = start + 4;
            continue;
        }
        if tail.starts_with("<![CDATA[") {
            i = start + 9;
            continue;
        }
        if tail.starts_with("<?") {
            i = tail.find("?>").map_or(start + 2, |e| start + e + 2);
            continue;
        }
        let Some(end) = xml_tag_end(tail) else {
            break;
        };
        out.push((start, start + end, &tail[1..end - 1]));
        i = start + end;
    }
    out
}

fn xml_local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// An attribute that holds something other than a namespace or the
/// XML machinery itself.
fn xml_attr_material(name: &str, value: &str) -> bool {
    // Metadata isn't the value: `<token id="abc123"/>` and
    // `<secret name="FOO"/>` identify a credential held elsewhere,
    // while a `value=`, a `data=` or any unlisted attribute counts.
    !nonmaterial_value(value)
        && name != "xmlns"
        && !name.starts_with("xmlns:")
        && !name.starts_with("xml:")
        && !matches!(
            xml_local(name).to_ascii_lowercase().as_str(),
            "id" | "name"
                | "type"
                | "status"
                | "count"
                | "total"
                | "format"
                | "length"
                | "version"
                | "owner"
                | "enabled"
                | "required"
                | "expired"
                | "class"
                | "lang"
                | "ref"
        )
}

/// Whether a comment or a processing instruction holds a value
/// rather than a remark. The bytes travel either way, so a shaped
/// word, a lone word or a named assignment inside one counts, while
/// `<!-- nothing here -->` and `<!-- rotated in 2024 -->` don't. A
/// plain passphrase spelled as a sentence in a comment is the same
/// stated limit a config line leaves.
fn xml_remark_material(content: &str) -> bool {
    let content = trim_spacing(content);
    if content.is_empty() || nonmaterial_value(content) {
        return false;
    }
    if named_assignment(content, |k| credential_key(k) || method_override_key(k)) {
        return true;
    }
    let words: Vec<&str> = content
        .split(spacing_char)
        .filter(|w| !w.is_empty())
        .collect();
    words.len() <= 1
        || words.iter().any(|w| {
            let w = w.trim_matches(['"', '\'', '`', ',', ';', ')', ']', '}', '.']);
            w.bytes().any(|b| b.is_ascii_alphabetic())
                && (w.bytes().any(|b| b.is_ascii_digit()) && w.len() >= 6
                    || w.bytes().filter(|b| b.is_ascii_uppercase()).count() >= 2
                        && w.contains(['-', '_'])
                    || w.len() >= 24)
        })
}

/// Whether anything material stands inside an element, however
/// it's printed: text at any depth, a CDATA section's contents, or
/// a nested attribute's value, or a value a comment or a
/// processing instruction holds. Remarks and the tags themselves
/// aren't material, so an empty element or one holding only
/// `<!-- nothing here -->` carries nothing, while
/// `<token><!--…--></token>`, pretty-printed CDATA, a comment before the value
/// and a nested element all answer for what they hold — the three
/// spellings a reader that stopped at the first `<` let through.
fn xml_content_material(content: &str) -> bool {
    let mut text = String::new();
    let mut rest = content;
    let mut attr = false;
    while let Some(at) = rest.find('<') {
        text.push_str(&rest[..at]);
        let tail = &rest[at..];
        if let Some(inner) = tail.strip_prefix("<!--") {
            let (remark, after) = match inner.find("-->") {
                Some(e) => (&inner[..e], &inner[e + 3..]),
                None => (inner, ""),
            };
            if xml_remark_material(remark) {
                return true;
            }
            rest = after;
            continue;
        }
        if let Some(inner) = tail.strip_prefix("<?") {
            let (remark, after) = match inner.find("?>") {
                Some(e) => (&inner[..e], &inner[e + 2..]),
                None => (inner, ""),
            };
            // A declaration names a version, not a value, and the
            // target in front of an instruction isn't one either.
            let body = trim_spacing_start(remark)
                .split_once(spacing_char)
                .map_or("", |(_, r)| r);
            if !trim_spacing_start(remark).starts_with("xml") && xml_remark_material(body) {
                return true;
            }
            rest = after;
            continue;
        }
        if let Some(inner) = tail.strip_prefix("<![CDATA[") {
            match inner.find("]]>") {
                Some(e) => {
                    text.push_str(&inner[..e]);
                    rest = &inner[e + 3..];
                }
                None => {
                    text.push_str(inner);
                    rest = "";
                }
            }
            continue;
        }
        let Some(end) = xml_tag_end(tail) else {
            break;
        };
        if let Some((_, attrs, _, _)) = xml_tag_parts(&tail[1..end - 1]) {
            attr = attr || attrs.iter().any(|(n, v)| xml_attr_material(n, v));
        }
        rest = &tail[end..];
    }
    text.push_str(rest);
    attr || (!trim_spacing(&text).is_empty() && !nonmaterial_value(trim_spacing(&text)))
}

/// The XML elements `wanted` accepts, as `(element start, value
/// start)` for each one holding material. An element holding its
/// value in an attribute reports the byte after its `<`, because
/// that's where a scrubber has to cut.
fn xml_elements(text: &str, wanted: impl Fn(&str) -> bool) -> Vec<(usize, usize)> {
    let tags = xml_tags(text);
    let mut out = Vec::new();
    for (index, (start, end, tag)) in tags.iter().enumerate() {
        let Some((name, attrs, closing, self_closing)) = xml_tag_parts(tag) else {
            continue;
        };
        if closing || !wanted(xml_local(name)) {
            continue;
        }
        if attrs.iter().any(|(n, v)| xml_attr_material(n, v)) {
            out.push((*start, *start + 1));
            continue;
        }
        if self_closing {
            continue;
        }
        // Everything up to the matching close, nested elements of
        // the same name counted, or the rest of the text when nobody
        // closed it.
        let mut depth = 1;
        let mut content_end = text.len();
        for (later, _, later_tag) in &tags[index + 1..] {
            let Some((later_name, _, later_closing, later_self)) = xml_tag_parts(later_tag) else {
                continue;
            };
            if later_name != name {
                continue;
            }
            if later_closing {
                depth -= 1;
                if depth == 0 {
                    content_end = *later;
                    break;
                }
            } else if !later_self {
                depth += 1;
            }
        }
        if xml_content_material(&text[*end..content_end]) {
            out.push((*start, *end));
        }
    }
    out
}

/// Whether any tag carries an attribute `wanted` accepts, with
/// material in it: `<x token="…"/>` and `<x _method="DELETE">` in
/// any spacing or quoting, namespaces included.
fn xml_attribute(text: &str, wanted: impl Fn(&str) -> bool) -> bool {
    xml_tags(text).iter().any(|(_, _, tag)| {
        xml_tag_parts(tag).is_some_and(|(_, attrs, closing, _)| {
            !closing
                && attrs
                    .iter()
                    .any(|(n, v)| wanted(xml_local(n)) && !nonmaterial_value(v))
        })
    })
}

/// The credential-named XML elements in `text`, for the scrubber and
/// the credential check alike.
fn xml_credential_elements(text: &str) -> Vec<(usize, usize)> {
    xml_elements(text, credential_key)
}

fn xml_credential(text: &str) -> bool {
    !xml_credential_elements(text).is_empty() || xml_attribute(text, credential_key)
}

/// Whether parameter text carries a method override, in any
/// spelling the credential scan reads: `_method = "DELETE"` through
/// the shared key reader, and an XML `<_method>DELETE</_method>` or
/// attribute beside it, since an override doesn't become safe for
/// standing in brackets.
fn override_parameter(text: &str) -> bool {
    named_assignment(text, method_override_key)
        || !xml_elements(text, method_override_key).is_empty()
        || xml_attribute(text, method_override_key)
}

/// What credential a `gh api` field carries, when it carries one: a
/// credential-named key at any nesting (`token`, `a[access_token]`,
/// `config[secret]`, an escaped spelling) with something under it, a
/// GraphQL document under a `query` key carrying one in its
/// arguments, or a value carrying one under the field reading. A
/// typed `false`, `null`, `[]` or `{}` holds nothing, exactly as it
/// wouldn't in JSON, while a raw `-f token=false` sends the string
/// and refuses.
///
/// A field is the endpoint's query in another spelling — gh moves
/// fields into the URL for a read and beside `--input` — so judging
/// only the endpoint let `api -X GET user -f access_token=…` run the
/// call `api user?access_token=…` refuses. The key answers whatever
/// the method, because which fields GitHub reads as a credential on a
/// write isn't a habit to lean on either; the price is real, since a
/// call that means to send a token as data (checking or revoking one,
/// a webhook's secret) has to happen by hand, since a credential
/// standing where data stands refuses; prose isn't promised clean.
/// A typed `@file` or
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
    if typed && Json::parse(value.trim().as_bytes()).is_some_and(|json| !json.material()) {
        return None;
    }
    // A leading dash is pflag's, not the key's: `-f --repo=…` is a field
    // whose key merely looks like a flag, and the dashes carry no meaning.
    let key = key.trim_start_matches('-');
    let decoded = percent_decoded(key);
    if decoded
        .as_deref()
        .is_some_and(|k| workflow_permission_value(k, value))
    {
        return None;
    }
    if decoded.as_deref().is_none_or(credential_key) {
        return Some("a credential under a credential-named field");
    }
    if method_override_key(key) {
        return Some("a method override");
    }
    if typed && value.starts_with('@') {
        return None;
    }
    if decoded.as_deref().is_some_and(query_key) {
        return query_value_credential(value).then_some("a credential in a GraphQL document");
    }
    field_value_credential(value).then_some("a credential in a field value")
}

/// What credential a request body carries, when it carries one: a
/// `gh api --input` body and the content of a typed `@file` or `@-`
/// field alike, since gh sends both as data and the place a token
/// stood in shouldn't decide whether anyone read it.
///
/// JSON gets read as JSON with every duplicate key kept, so a
/// credential key with material under it refuses while prose in a
/// body string stays prose and `{"token":false}` carries nothing to
/// refuse, and bytes that start like JSON and don't parse — past
/// serde's depth, NDJSON, trailing text, a mark, invalid UTF-8 —
/// refuse as uninspectable rather than falling through to a raw scan
/// that read them clean. Anything else answers for what it could be:
/// a form-encoded `access_token=…` is the same request without the
/// braces, canonical TOML or YAML spacing included, a URL with
/// userinfo counts wherever it stands
/// (`callback=//…@evil.example/x` named no credential parameter at
/// all), an XML element or attribute counts however it's printed,
/// and a `_method` override refuses in every shape. Raw text stays
/// stricter than a JSON string on purpose, because a `--input` file
/// is the request itself rather than a place for prose: a paragraph
/// mentioning `token=example` refuses there, while the same sentence
/// inside `{"body":"…"}` runs.
pub(crate) fn api_input_credential(bytes: &[u8]) -> Option<&'static str> {
    if let Some(json) = Json::parse(bytes) {
        return json_credential(&json).then_some("a credential in the request body");
    }
    if looks_like_json(bytes) {
        return Some("content that starts like JSON and couldn't be inspected");
    }
    if plain_container_credential(bytes) {
        return Some("a credential in the request body");
    }
    let text = String::from_utf8_lossy(bytes);
    let Some(decoded) = percent_decoded(&text) else {
        return Some("percent-encoding nested too deeply to read in the request body");
    };
    let candidates: Vec<&str> = if decoded == text.as_ref() {
        vec![text.as_ref()]
    } else {
        vec![text.as_ref(), decoded.as_str()]
    };
    candidates.iter().find_map(|candidate| {
        if uninspectable_json(candidate.trim().as_bytes()) {
            Some("content that starts like JSON and couldn't be inspected")
        } else if plain_container_credential(candidate.trim().as_bytes()) {
            Some("a credential in the request body")
        } else if override_parameter(candidate) {
            Some("a method override in the request body")
        } else if named_credential(candidate)
                || password_shaped(candidate)
                || embedded_url_credential(candidate)
                || xml_credential(candidate)
                // The text meets the assignment reading beside the
                // strict scans, since a scheme under a benign name
                // (`Accept: Bearer\t…`) names no credential key for
                // the named scan to find, and a block scalar puts
                // its value where no single line holds the key.
                || text_credential(candidate)
                || scheme_line_credential(candidate)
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
/// however they're spaced, JSON that won't parse is uninspectable on
/// its bytes rather than clean after a lossy reading, each assignment
/// line answers for itself, and a Markdown body that mentions
/// `token=example` in a sentence stays the prose it is. A document
/// that opens like GraphQL gets the code reading even without its
/// key, which keeps an ordinary query file running while one
/// supplying a token argument refuses exactly as the inline spelling
/// does.
pub(crate) fn api_field_file_credential(bytes: &[u8]) -> Option<&'static str> {
    if uninspectable_json(bytes) {
        return Some("content that starts like JSON and couldn't be inspected");
    }
    let text = String::from_utf8_lossy(bytes);
    field_value_credential(&text).then_some("a credential in a field file")
}

/// [`api_field_file_credential`] when the caller knows the field's
/// key, so a `query` file meets the code reading whatever shape it
/// opens with rather than only when the document announces itself.
/// The wrapper should prefer this wherever it still holds the pair;
/// the key's own credential or override reading stays with
/// [`api_field_credential`], which judged the pair already.
pub(crate) fn api_field_file_credential_for(key: &str, bytes: &[u8]) -> Option<&'static str> {
    let key = key.trim_start_matches('-');
    if percent_decoded(key).as_deref().is_some_and(query_key) {
        if uninspectable_json(bytes) {
            return Some("content that starts like JSON and couldn't be inspected");
        }
        let text = String::from_utf8_lossy(bytes);
        return query_value_credential(&text).then_some("a credential in a GraphQL document");
    }
    api_field_file_credential(bytes)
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
/// A bare value counts however the host after the `@` is spelled,
/// because this reading only runs where the place already says a
/// target belongs: `--homepage …@intranet` doesn't become a branch
/// for having a single label and nothing under it. A place that says
/// nothing keeps the narrower [`password_or_parameter_credential`],
/// where a branch called `foo@bar` is still a branch. The value
/// itself never appears in the answer.
pub fn target_credential(value: &str, account: &str) -> Option<&'static str> {
    let value = value.trim();
    if credential_parameter_bounded(value, true) {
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
        // counts however the host is spelled and whatever stands
        // under it, nothing included: `SECRET@intranet` ran while a
        // dot, a port or a path was required beside it.
        if !host.is_empty() && !safe(userinfo, None, false) {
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
/// 1. Userinfo goes first, one word at a time in the shared
///    spacing and before anything splits a token on delimiters. Splitting first was the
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
///    `o/@user` readable. An authority whose `@` stands behind
///    spacing is one token still, because splitting there is
///    what left half a password standing. A target's query or
///    fragment then goes whole, spacing inside it included, so
///    `?x=Bearer FAKE-…` can't leave its value orphaned behind
///    the space the query was cut at; nothing after a query or
///    fragment in the same text is shown, the way nothing after
///    a named credential is, although the arguments beside it
///    keep their words because each one is scrubbed on its own
///    first.
/// 2. The text splits on spacing, commas, semicolons, quotes and
///    brackets, delimiters kept, and each segment loses any userinfo
///    and target tail the first pass left in a shape it didn't claim.
///    Email addresses lose their local part, and a `body=@file` field
///    loses its key, because neither can be told from userinfo
///    without knowing the position.
/// 3. An authentication scheme loses the value after it, since a
///    header value can stand in free text with no header name beside
///    it, and a paired scheme such as `Digest` loses the rest of
///    its line. Ordinary prose survives: "bearer token" and "basic
///    auth" keep their nouns, and a plain value needs header
///    furniture or an unambiguous scheme, so "basic checks" and
///    "negotiate tomorrow" aren't credentials.
/// 4. A named credential loses everything from its value to the end of
///    the text. The name answers by its components
///    ([`credential_key`]), percent escapes come off first so
///    `token%3D…` counts, and `:`, `=` or an arrow may stand behind
///    spaces and a closing quote, so JSON counts; the shared value
///    reader looks past empty concatenations, and a block scalar,
///    a table row, a `.netrc` line or Dockerfile `ENV` counts in
///    the shape the call's reader refused. Spacing of any kind counts
///    too when the word after the name is credential-shaped, which is why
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
    // An XML element cuts before the other passes run, because a
    // declaration's `?>` reads as a target's query to the token
    // pass, which would eat the tag and leave a comment's value
    // standing with nothing naming it.
    if let Some((_, value_start)) = xml_credential_elements(text)
        .into_iter()
        .min_by_key(|(start, _)| *start)
    {
        let at = value_start.saturating_sub(1);
        let head = scrub_named_credential(&scrub_bearer_values(&scrub_segments(&scrub_tokens(
            &text[..=at.min(text.len().saturating_sub(1))],
        ))));
        return format!("{head} <redacted>");
    }
    // A named credential cuts first as well as last, because the
    // token pass reads `user?token={{ … }}` as a target with a
    // query and would eat the name while leaving the spaced value
    // standing with nothing naming it. The other passes still
    // clean whatever head the cut leaves.
    let named = scrub_named_credential_with(text, false);
    scrub_named_credential(&scrub_bearer_values(&scrub_segments(&scrub_tokens(&named))))
}

/// Each word with its userinfo and target tail gone, the spacing
/// itself kept. This runs before any delimiter splitting, because
/// a password may hold every delimiter the segment pass knows.
///
/// The words come from the shared spacing predicate, and two
/// spans may still cross that spacing, because a span the call
/// reads whole can't be cut where a word ends. An authority
/// whose `@` hasn't arrived yet keeps the words behind it, and
/// a target's query or fragment takes the rest of the text with
/// it. Splitting on White_Space and stopping a query at its
/// first space was the leak in both places: a literal space in
/// `repo clone https://github.com/o/r?x=Bearer FAKE-…` put the
/// value into the refusal record itself, and a zero-width space
/// inside a password would have done the same the moment the
/// splitting learned to see one. Ordinary text keeps its
/// spacing exactly as spelled, invisible marks, controls, bidi
/// embeddings and Hangul blanks included, since a separator
/// this pass doesn't claim is copied rather than normalised.
fn scrub_tokens(text: &str) -> String {
    let words = spacing_words(text);
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut at = 0;
    while at < words.len() {
        let (start, _) = words[at];
        out.push_str(&text[cursor..start]);
        let mut end = start + words[at].1.len();
        // An unfinished authority keeps following words until
        // its `@` arrives. Invisible spacing joins however many
        // words it takes, since it stands inside a word in
        // ordinary text; White_Space joins the word that carries
        // the `@`, and a few plain words in front of it where a
        // password colon under an authority marker says what
        // they are. A dotted host, a port and a path are
        // finished, so a link beside an email address keeps both.
        // Bounded, so a long chain of invisible marks after a
        // colon costs its length a fixed number of times rather
        // than its square; no password carries sixteen words.
        let mut joined = 0;
        while at + 1 < words.len() && joined < 16 {
            let Some(authority_password) = unfinished_userinfo(&text[start..end]) else {
                break;
            };
            let (next_at, next) = words[at + 1];
            let separator = &text[end..next_at];
            let invisible = !separator.chars().any(char::is_whitespace);
            let carries_at = next.contains('@') || next.to_ascii_lowercase().contains("%40");
            if !carries_at
                && !invisible
                && !(authority_password && joined < 4 && !next.contains(['/', '?', '#']))
            {
                break;
            }
            at += 1;
            joined += 1;
            end = next_at + next.len();
            if carries_at {
                break;
            }
        }
        let (clean, tail) = scrub_token(&text[start..end]);
        out.push_str(&clean);
        if tail {
            // The query or fragment goes whole, and nothing in
            // this text after it can be told from its continuation.
            return out;
        }
        cursor = end;
        at += 1;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Whether a token opens userinfo whose `@` hasn't arrived, and
/// whether an authority marker with a password colon under it
/// is what says so. A path, a query, a port or a dotted host
/// finishes an authority, and a colon with digits or a slash
/// behind it is a time or a path rather than a password.
fn unfinished_userinfo(token: &str) -> Option<bool> {
    if let Some(marker) = token.rfind("//") {
        let authority = &token[marker + 2..];
        if authority.is_empty() || authority.contains(['/', '\\', '?', '#', '@']) {
            return None;
        }
        return match authority.split_once(':') {
            Some((_, password))
                if !password.is_empty() && !password.bytes().all(|b| b.is_ascii_digit()) =>
            {
                Some(true)
            }
            Some(_) => None,
            None => (!authority.contains('.')).then_some(false),
        };
    }
    // Bare, with no authority marker to say what it is, a plain
    // word behind a colon is prose (`note:hello
    // user@example.com` keeps both); a shaped one may be half a
    // password, and a plain spaced password with no marker
    // beside it is the price.
    let (head, rest) = token.rsplit_once(':')?;
    (!head.is_empty()
        && !rest.is_empty()
        && !token.contains('@')
        && !rest.contains(['/', '\\', '?', '#'])
        && !rest.bytes().all(|b| b.is_ascii_digit())
        && (rest.len() >= 12
            || rest.bytes().any(|b| b.is_ascii_digit())
            || rest.bytes().filter(|b| b.is_ascii_uppercase()).count() >= 2))
        .then_some(false)
}

/// One token scrubbed, and whether a target tail came off it,
/// which is what tells the caller the rest of the text is the
/// tail's continuation rather than words of its own.
fn scrub_token(token: &str) -> (String, bool) {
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
            None if !token.is_empty() => return ("<redacted>".to_string(), false),
            Some(decoded) if decoded != token => {
                let clean = scrub_token_plain(&decoded);
                if clean.0 != decoded {
                    return clean;
                }
            }
            _ => {}
        }
    }
    scrub_token_plain(token)
}

fn scrub_token_plain(token: &str) -> (String, bool) {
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
    let kept = truncate_target_tail(&out, false);
    (kept.to_string(), kept.len() < out.len())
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
        if spacing_char(c)
            || matches!(
                c,
                ',' | ';' | '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
        {
            let (clean, tail) = scrub_segment(&text[start..at]);
            out.push_str(&clean);
            if tail {
                // A tail this pass claimed goes whole, as in the
                // token pass: its continuation is the rest.
                return out;
            }
            out.push(c);
            start = at + c.len_utf8();
        }
    }
    out.push_str(&scrub_segment(&text[start..]).0);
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

fn scrub_segment(segment: &str) -> (String, bool) {
    if segment.is_empty() {
        return (String::new(), false);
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
    (
        format!("{}{}", &segment[..prefix], drop_userinfo(value)),
        value.len() < segment.len() - prefix,
    )
}

/// A segment without its query or fragment, when the rest of it looks
/// like a target. A scheme settles that outright; otherwise a slash, a
/// backslash, an `@`, a colon or a dotted name before the mark, or an
/// `=` after it, does. Prose punctuation isn't a target, so `changed?`,
/// `#123` and `C#` stand.
fn truncate_target_tail(value: &str, schemeful: bool) -> &str {
    // One pass, because what stands before a mark only grows as
    // the marks go by and the last `=` settles what stands after
    // every one of them. Asking both questions of the whole
    // segment at every mark made a search query of question
    // marks cost its square in the record alone.
    let last_equals = value.rfind('=');
    let bytes = value.as_bytes();
    let mut target_before = schemeful;
    for (at, c) in value.char_indices() {
        if matches!(c, '?' | '#') {
            if target_before || last_equals.is_some_and(|equals| equals > at) {
                return &value[..at];
            }
            continue;
        }
        target_before = target_before
            || matches!(c, '/' | '\\' | '@' | ':')
            || (c == '.'
                && at > 0
                && bytes[at - 1].is_ascii_alphanumeric()
                && bytes.get(at + 1).is_some_and(|b| b.is_ascii_alphanumeric()));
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

/// An authentication scheme with its value replaced, wherever the
/// pair stands in free text. Bearer and Basic were the whole list,
/// so a `Negotiate` or `Digest` spelling the call now refuses still
/// landed in the audit in full. An opaque scheme loses the word
/// after it, a prose noun in between (`Bearer token …`) included
/// in the looking rather than the losing, while the paired schemes
/// lose the rest of their line, since a Digest value is never one
/// run. Ordinary words keep their sentences: a plain value needs
/// header furniture or a capitalised unambiguous scheme, and
/// `basic checks` and `negotiate tomorrow` aren't credentials.
fn scrub_bearer_values(text: &str) -> String {
    // An encoded gap is still a gap. `Bearer%0A…` stayed in the
    // searched audit because this pass read the raw spelling
    // while the named pass beside it decoded; when scrubbing the
    // decoded text takes something out, the record keeps that
    // reading, and ordinary escapes keep their spelling.
    if text.contains('%') {
        if let Some(decoded) = percent_decoded(text) {
            if decoded != text {
                let clean = scrub_bearer_values_plain(&decoded);
                if clean != decoded {
                    return clean;
                }
            }
        }
    }
    scrub_bearer_values_plain(text)
}

fn scrub_bearer_values_plain(text: &str) -> String {
    let index = LineIndex::new(text);
    // The call's reader doesn't take a scheme's name out of a
    // variable reference, and the record shouldn't either:
    // `$BEARER https://…` keeps its address.
    let spans = variable_spans(text);
    // ASCII lower-casing keeps every byte offset where it was.
    let lower = text.to_ascii_lowercase();
    let mut out = String::new();
    let mut cursor = 0;
    let mut search = 0;
    // Only the schemes the text holds, each beside its next hit,
    // since searching the remainder for every one at every hit is
    // quadratic whether the scheme is absent or merely stands at
    // the end behind thousands of another scheme's repeats. The
    // search only moves forwards, so a hit refreshes exactly when
    // the cursor has passed it and no scheme's scans overlap.
    // Every scheme the call knows, rather than a second list:
    // `mutual FAKE-…` refused the call and stayed in the record
    // because this list hadn't remembered it. `token` stays with
    // the named pass, which knows `GH_TOKEN or GITHUB_TOKEN`
    // isn't a scheme with a value behind it.
    let mut schemes: Vec<(&str, Option<usize>)> = AUTH_SCHEMES
        .iter()
        .copied()
        .filter(|word| *word != "token")
        .filter_map(|word| lower.find(word).map(|at| (word, Some(at))))
        .collect();
    while search < text.len() {
        for (word, hit) in &mut schemes {
            if hit.is_some_and(|at| at < search) {
                *hit = lower[search..].find(*word).map(|p| search + p);
            }
        }
        let Some((at, word)) = schemes
            .iter()
            .filter_map(|(word, hit)| hit.map(|at| (at, *word)))
            .min_by_key(|(at, _)| *at)
        else {
            break;
        };
        let after_word = at + word.len();
        let rest = &text[after_word..];
        let spaces = rest.len() - trim_spacing_start(rest).len();
        let boundary = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
        if !boundary || spaces == 0 || in_variable(&spans, at) {
            search = after_word;
            continue;
        }
        // An opening quote isn't part of the value it quotes.
        let mut start = after_word + spaces;
        while text[start..].starts_with(['"', '\'', '`']) {
            start += 1;
        }
        // Prose nouns between the scheme and its value come off the
        // looking, but only when they're bare words: `Bearer token
        // FAKE-…` is a header with a noun in it, while `Bearer token,
        // basic auth` ends its clause at the comma.
        let mut skipped_noun = false;
        loop {
            let word_end = text[start..]
                .find(spacing_char)
                .map_or(text.len(), |e| start + e);
            let noun = &text[start..word_end];
            if word_end >= text.len()
                || !scheme_prose_word(noun)
                || !noun.bytes().all(|b| b.is_ascii_alphabetic())
            {
                break;
            }
            skipped_noun = true;
            start =
                word_end + (text[word_end..].len() - trim_spacing_start(&text[word_end..]).len());
            while text[start..].starts_with(['"', '\'', '`']) {
                start += 1;
            }
        }
        // The paired schemes: `Digest username="u", response="…"`
        // loses the rest of its line once a non-descriptive pair
        // holds something. A challenge describing itself doesn't.
        if text[start..]
            .split(|c: char| spacing_char(c) || c == ',')
            .next()
            .is_some_and(|first| first.contains('='))
        {
            // The call's span, so a folded Digest or a shell
            // continuation loses what the call refused rather
            // than its first line alone.
            let line_end = after_word + scheme_value_span(text, after_word, Some(&index)).len();
            let line = &text[start..line_end];
            let assignments = scheme_pair_assignments(line);
            if assignments.iter().any(|a| {
                if descriptive_pair(a.key) {
                    descriptive_pair_shaped(a.key, &line[a.value_at..])
                } else {
                    value_material_with(&line[a.value_at..], Trailing::Scheme, Some(&index))
                }
            }) {
                out.push_str(&text[cursor..start]);
                out.push_str("<redacted>");
                cursor = line_end;
                search = cursor;
                continue;
            }
            if !assignments.is_empty() && assignments.iter().all(|a| descriptive_pair(a.key)) {
                // A shaped word bare beside the pairs or in a
                // comment after them loses the rest of the line,
                // the same answer the call's reader gives, and a
                // comment that closes lines later goes whole.
                let redact_to = if scheme_value_with(line, false, Some(&index)) {
                    Some(line_end)
                } else {
                    index.strong_comment_end(start, text.len())
                };
                if let Some(redact_to) = redact_to {
                    out.push_str(&text[cursor..start]);
                    out.push_str("<redacted>");
                    cursor = redact_to;
                    search = cursor;
                    continue;
                }
                search = after_word;
                continue;
            }
        }
        let raw = &text[start..];
        let end = raw
            .char_indices()
            .find(|(_, c)| {
                spacing_char(*c)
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
        let anchored = text[..at]
            .trim_end_matches(spacing_char)
            .ends_with([':', '=', ';', ',', '"', '\'', '`', '(', '[', '{', '|']);
        let capitalised = text[at..].chars().next().is_some_and(|c| c.is_uppercase());
        // Behind a prose noun a plain word is a sentence again
        // (`bearer token is a noun`), so it needs the furniture.
        let english = !text[after_word..start].contains('\t')
            && scheme_prose(word, &text[at..at + word.len()], &text[start..]);
        let plain_counts = !english
            && ((word == "bearer" && !skipped_noun)
                || (anchored && (word != "basic" || capitalised))
                || (capitalised
                    && !matches!(
                        word,
                        "basic" | "signature" | "oauth" | "digest" | "jwt" | "hawk" | "negotiate"
                    )));
        if value.is_empty()
            || english
            || prose
            || nonmaterial_word(value)
            || variable_reference_len(value).is_some()
            || !value.bytes().any(|b| b.is_ascii_alphanumeric())
            || (!credential_shaped && !plain_counts)
        {
            // The marker, status or reference in front doesn't
            // shelter a shaped word behind it: the record loses
            // the rest of the line rather than keeping the value
            // the call refused.
            // The call's span, so a folded Digest or a shell
            // continuation loses what the call refused rather
            // than its first line alone.
            let line_end = after_word + scheme_value_span(text, after_word, Some(&index)).len();
            let redact_to =
                if strong_shaped_with(&text[start..line_end], Trailing::Scheme, Some(&index))
                    && scheme_value_with(&text[after_word..line_end], false, Some(&index))
                {
                    Some(line_end)
                } else if english {
                    None
                } else {
                    // The comment the scheme's line left open can
                    // carry its word lines later; scheme prose
                    // watches no comment, as on the call.
                    index.strong_comment_end(start, text.len())
                };
            if let Some(redact_to) = redact_to {
                out.push_str(&text[cursor..start]);
                out.push_str("<redacted>");
                cursor = redact_to;
                search = cursor;
                continue;
            }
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
    scrub_named_credential_with(text, true)
}

/// [`scrub_named_credential`], with the spaced-name scan left for
/// the last pass when `full` doesn't stand: a scheme's value loses
/// only itself, so `Bearer <redacted> and more` keeps its sentence.
fn scrub_named_credential_with(text: &str, full: bool) -> String {
    let cut = scrub_named_credential_once(text, full, true);
    if cut != text || !text.contains('%') {
        return cut;
    }
    // Decoding can eat the marker it was asked about:
    // `}%FAKE-…` decodes `%FA` to a replacement character, so
    // the decoded reading found no comment and the record kept
    // the original whole. The call meets both spellings, and
    // the record does too.
    scrub_named_credential_once(text, full, false)
}

fn scrub_named_credential_once(text: &str, full: bool, decode: bool) -> String {
    let Some(decoded) = (if decode {
        percent_decoded(text)
    } else {
        Some(text.to_string())
    }) else {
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
    let index = LineIndex::new(&decoded);
    // A value that only exists on later lines still belongs to its
    // key: a block scalar, an anchor standing alone or an unclosed
    // multiline quote with anything after it. The scrubber cuts
    // from the key either way, so it doesn't need the indentation
    // the call's reader judges.
    let pending_material = |rest: &str| {
        // No bound here either: the index makes a long indented
        // block cheap to ask about, and an 8,192-byte cap only
        // meant the audit kept a shaped word that stood farther
        // under its key than that.
        let rest = rest.trim_start_matches([' ', '\t']);
        let (line, after) = match index.offset(rest) {
            Some(at) => {
                let end = index.line_end(at) - at;
                (&rest[..end], rest.get(end + 1..).unwrap_or(""))
            }
            None => rest
                .find(['\n', '\r'])
                .map_or((rest, ""), |at| (&rest[..at], &rest[at + 1..])),
        };
        let line = trim_spacing(line);
        let stripped = strip_yaml_prefixes_shared(line, Some(index.shared()));
        // A shaped word indented under a status or a reference is
        // the multiline value the call refuses, so the record
        // cuts from the key; the indented sentence stays.
        let shaped_line = |next: &str| {
            let mut next = trim_spacing_start(next);
            // A comment that closed on this line answers for what
            // it holds, and the field behind it answers for
            // itself: `/* build */ sha: abc123456` under a status
            // keeps its sha in the record, the same answer the
            // call gives it.
            while comment_line(next) {
                let Some(at) = index.offset(next) else {
                    break;
                };
                let Some((from, to)) = index
                    .comments
                    .get(index.comments.partition_point(|(from, _)| *from < at))
                    .copied()
                    .filter(|(from, _)| *from == at)
                else {
                    break;
                };
                if index.strong_in(from, to) {
                    return true;
                }
                if to >= at + next.len() {
                    return false;
                }
                next = trim_spacing_start(&next[to - at..]);
            }
            !next.is_empty()
                && line_assignments(next).is_empty()
                && strong_shaped_with(next, Trailing::Whole, Some(&index))
        };
        let mut under = true;
        let mut watched: Option<&'static str> = None;
        let mut shaped_under = false;
        for next in after.lines() {
            // A block comment under the key holds no fields in
            // any line of it, the same watch the call's reader
            // keeps, so a name inside it doesn't end the wait.
            if let Some(closer) = watched {
                let found = next.find(closer);
                let end = found.unwrap_or(next.len());
                if found.is_some() {
                    watched = None;
                }
                if strong_shaped_with(&next[..end], Trailing::Whole, Some(&index)) {
                    shaped_under = true;
                    break;
                }
                continue;
            }
            if !under {
                // Nothing later can answer: the wait has ended and
                // no comment stands open, so walking the rest of
                // the text would charge a long document to every
                // key in front of it.
                break;
            }
            if !(trim_spacing(next).is_empty()
                || next.starts_with([' ', '\t'])
                || trim_spacing_start(next).starts_with("- "))
            {
                // The first line past the indentation still
                // answers when it stands bare or as a comment,
                // the way the call's pending key reads it; a
                // named field ends the wait.
                under = false;
            }
            let trimmed = trim_spacing_start(next);
            if comment_line(trimmed) {
                watched = [("/*", "*/"), ("<!--", "-->"), ("(*", "*)")]
                    .into_iter()
                    .find(|(marker, closer)| {
                        trimmed.starts_with(marker) && !trimmed[marker.len()..].contains(closer)
                    })
                    .map(|(_, closer)| closer);
            }
            if shaped_line(next) {
                shaped_under = true;
                break;
            }
        }
        // A comment the credential line itself left open can
        // carry its shaped word lines later, where the strict
        // value question cut the line short.
        let comment_shaped = index
            .offset(rest)
            .is_some_and(|at| index.strong_comment_on_line(at, at + rest.len()));
        comment_shaped
            || shaped_under
            || (block_scalar_indicator(line)
                || block_scalar_indicator(stripped)
                || (stripped.starts_with(['&', '!'])
                    && !contains_spacing_shared(stripped, Some(index.shared())))
                || ["\"\"\"", "'''", "\"", "'"].iter().any(|q| {
                    stripped
                        .strip_prefix(q)
                        .is_some_and(|inner| !inner.contains(q))
                })
                || line.is_empty())
                && after.bytes().any(|b| b.is_ascii_alphanumeric())
    };
    let spans = variable_spans(&decoded);
    for (i, &b) in bytes.iter().enumerate() {
        if !decoded.is_char_boundary(i) {
            continue;
        }
        let value_at = if matches!(b, b':' | b'=') {
            i + 1
        } else if (b == b'-' && bytes.get(i + 1) == Some(&b'>'))
            || (b == b'<' && bytes.get(i + 1) == Some(&b'-'))
        {
            i + 2
        } else {
            continue;
        };
        let mode = if b == b'=' {
            Trailing::Params
        } else {
            Trailing::Config
        };
        if value_at > decoded.len() || in_variable(&spans, i) {
            continue;
        }
        // The shared reader, so a backticked or spaced key redacts
        // exactly where it refuses, and the key comes first
        // because it's the cheap question. Asking the pending and
        // value readers about every separator instead made a long
        // endpoint a square: `graphql;12:30;` repeated paid a
        // scan of the suffix behind each colon, looking for a
        // newline that wasn't there, for names that weren't
        // credentials at all. A permission's own line doesn't
        // shelter a shaped word indented under it, which is the
        // pending half of the same answer.
        let Some((start, key)) = key_before_separator(&decoded, i) else {
            continue;
        };
        if !credential_key(key) {
            continue;
        }
        let pending = pending_material(&decoded[value_at..]);
        if (pending
            || assignment_value_with(&decoded[value_at..], mode, Some(&index), false, false))
            && (pending
                || !workflow_permission_with(
                    key,
                    &decoded[value_at..],
                    mode,
                    Some(&index),
                    false,
                    false,
                ))
        {
            note(start, i, if matches!(b, b':' | b'=') { b } else { b' ' });
        }
    }
    // Space-separated formats the call's reader knows: a Markdown
    // table row, a `.netrc` line and Dockerfile `ENV`, plain values
    // included. A record shouldn't keep what the call refused just
    // because no separator stood beside the name.
    {
        let mut offset = 0;
        for raw_line in decoded.split_inclusive('\n') {
            let line = raw_line.trim_end_matches(['\n', '\r']);
            if line.contains('|') {
                let mut cell_at = 0;
                let cells: Vec<(usize, &str)> = line
                    .split('|')
                    .map(|cell| {
                        let at = cell_at;
                        cell_at += cell.len() + 1;
                        (at, cell)
                    })
                    .collect();
                for pair in cells.windows(2) {
                    let key = trim_spacing(pair[0].1).trim_matches(['*', '`', '"', '\'', ' ']);
                    if !key.is_empty()
                        && key.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'_' | b'-' | b'.' | b'[' | b']')
                        })
                        && credential_key(key)
                        && credential_value_with(
                            pair[1].1,
                            true,
                            true,
                            &[],
                            Trailing::Config,
                            Some(&index),
                        )
                    {
                        note(offset + pair[0].0, offset + pair[1].0 - 1, b'|');
                    }
                }
            }
            let placed = spacing_words(line);
            let words: Vec<&str> = placed.iter().map(|(_, w)| *w).collect();
            // The format opens the line, since a sentence that
            // merely mentions a login isn't a `.netrc`.
            let context = words.first().is_some_and(|w| {
                matches!(
                    w.to_ascii_lowercase().as_str(),
                    "machine"
                        | "default"
                        | "macdef"
                        | "env"
                        | "arg"
                        | "set"
                        | "export"
                        | "declare"
                        | "local"
                        | "readonly"
                        | "typeset"
                )
            });
            // A command's `-u user:…`, and a name opening its line
            // with one value behind it (`token\thunter`).
            {
                for (index, word) in words.iter().enumerate() {
                    let at = placed[index].0;
                    if matches!(*word, "-u" | "--user" | "--proxy-user" | "-U")
                        && words.get(index + 1).is_some_and(|pair| {
                            pair.split_once(':').is_some_and(|(_, pass)| {
                                !nonmaterial_value(pass.trim_matches(['"', '\'', '`', ',', ';']))
                            })
                        })
                    {
                        note(offset + at, offset + at + word.len(), b' ');
                    }
                    if (word.starts_with("--user=")
                        || word.starts_with("--proxy-user=")
                        || (word.starts_with("-u") && word.contains(':')))
                        && word.contains(':')
                    {
                        note(offset + at, offset + at, b' ');
                    }
                    if index == 0
                        && words.len() == 2
                        && !word.contains([':', '='])
                        && credential_key(word.trim_matches(['*', '`', '"', '\'']))
                        && (line[at + word.len()..].starts_with('\t')
                            || !scheme_prose(&word.to_ascii_lowercase(), word, words[1]))
                        && !nonmaterial_word(words[1])
                        && !words[1].starts_with(['=', ':', '<'])
                        && variable_reference_len(words[1]).is_none()
                    {
                        note(offset + at, offset + at + word.len(), b' ');
                    }
                }
            }
            if context {
                for (index, word) in words.iter().enumerate() {
                    let at = placed[index].0;
                    let key = word.trim_matches(['*', '`', '"', '\'', ',', ';']);
                    if index == 0
                        || !key
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                        || !credential_key(key)
                    {
                        continue;
                    }
                    if words.get(index + 1).is_some_and(|next| {
                        !nonmaterial_word(next) && variable_reference_len(next).is_none()
                    }) {
                        note(offset + at, offset + at + word.len(), b' ');
                    }
                }
            }
            offset += raw_line.len();
        }
    }
    // A YAML alias puts the credential at its anchor, under whatever
    // name defined it, so cutting from the alias alone would keep
    // the value in the record. The anchor a credential key refers
    // to cuts too.
    {
        let mut aliases: Vec<String> = Vec::new();
        for line in decoded.lines() {
            for assignment in line_assignments(line) {
                if credential_key(assignment.key) {
                    if let Some(alias) =
                        trim_spacing_start(&line[assignment.value_at..]).strip_prefix('*')
                    {
                        let name: String = alias
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                            .collect();
                        if !name.is_empty() {
                            aliases.push(name);
                        }
                    }
                }
            }
        }
        for name in &aliases {
            let marker = format!("&{name}");
            let mut search = 0;
            while let Some(rel) = decoded[search..].find(&marker) {
                let at = search + rel;
                search = at + marker.len();
                if decoded[search..].chars().next().is_some_and(spacing_char) {
                    note(at, search, b' ');
                }
            }
        }
    }
    let shaped = |raw: &str| {
        if variable_reference_len(raw.trim_matches(['"', '\'', '`', ',', ';'])).is_some() {
            return false;
        }
        let value = raw.trim_matches(['"', '\'', '`', ',', ';', ')', ']', '}', '.', '!', '?', '(']);
        !value.is_empty()
            && value.bytes().any(|b| b.is_ascii_alphanumeric())
            && !value.starts_with(['-', '<', '=', ':'])
            && variable_reference_len(value).is_none()
            && !nonmaterial_word(value)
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
    while full && i < bytes.len() {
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
        // Any spacing introduces the value, not a space or tab
        // alone: allowing only those two is what kept
        // `token<U+200B>FAKE-…` and its bidi, Hangul-blank and
        // control spellings in a searched audit in full.
        let j = end + (decoded[end..].len() - trim_spacing_start(&decoded[end..]).len());
        if j > end && j < bytes.len() {
            let word = decoded[j..].split(spacing_char).next().unwrap_or("");
            // `token` is a scheme as well as a name, and the
            // bearer pass leaves it here, so a shaped or base64
            // word behind its prose word has to answer here too:
            // `token flows FAKE-…` refused the call and stayed
            // in the record beside every other scheme scrubbing
            // clean. The call's own span and index decide, so an
            // ordinary sentence about a token keeps its words.
            let scheme_shaped = decoded[start..end].eq_ignore_ascii_case("token") && {
                let span = scheme_value_span(&decoded, end, Some(&index));
                strong_shaped_with(span, Trailing::Scheme, Some(&index))
                    && scheme_value_with(span, false, Some(&index))
            };
            if shaped(word) || scheme_shaped {
                note(start, end, b' ');
            }
        }
    }
    for (start, value_start) in xml_credential_elements(&decoded) {
        note(start, value_start - 1, b'>');
    }
    // A variable default that feeds a credential argument cuts
    // from the definition, since no named assignment stands
    // beside the value the document carries.
    if decoded.contains('$') {
        if let Some(at) = graphql_feeding_default(&decoded) {
            note(at, at, b' ');
        }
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
/// bearer or basic credential in any whitespace, a named credential
/// or userinfo under `Accept` is still a second credential on the
/// wire, although an empty header carries nothing however it's named
/// and runs. `Accept`, `Content-Type`, `User-Agent`,
/// `X-GitHub-Api-Version` and their kin run as they did. Only a
/// canonical name or the word `credential` comes back, never the
/// caller's spelling or value.
pub fn credential_header(header: &str) -> Option<&'static str> {
    let header = header.trim();
    // The colon names the header when there is one, spaces in the
    // name included; otherwise an `=` or the first whitespace does.
    let cut = header
        .find(':')
        .or_else(|| header.find(['=', ' ', '\t']))
        .unwrap_or(header.len());
    let name = header[..cut].trim();
    let value = header[cut..]
        .trim_start_matches([':', '=', ' ', '\t'])
        .trim();
    if value.is_empty() {
        return None;
    }
    if let Some(known) = ["Authorization", "Proxy-Authorization", "Cookie", "Host"]
        .into_iter()
        .find(|blocked| name.eq_ignore_ascii_case(blocked))
    {
        return Some(known);
    }
    if !name.is_empty() && percent_decoded(name).is_none_or(|n| credential_key(&n)) {
        return Some("credential");
    }
    // The whole value meets the line's scheme question, commas
    // included: a Digest is one scheme whose pairs are
    // comma-separated, so cutting on commas first left only the
    // first pair beside the scheme name and field order decided.
    // The escapes come off for the scheme question too, since
    // `Bearer%20…`, `%09` and `%0A` travelled in a header where a
    // literal newline refused and the named scans beside them
    // already decoded.
    let decoded = percent_decoded(value);
    let scheme = scheme_credential(value)
        || scheme_value_line_credential(value)
        || decoded
            .as_deref()
            .is_some_and(|d| scheme_credential(d) || scheme_value_line_credential(d));
    (scheme
        || override_parameter(value)
        || password_or_parameter_credential(value).is_some()
        || embedded_url_credential(value)
        || percent_decoded(value).is_none_or(|d| embedded_url_credential(&d)))
    .then_some("credential")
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
            "git@intranet",
            "octocat@intranet",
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

    /// Quoting and spacing around a key are furniture, in every
    /// combination, and JSON nobody can parse refuses rather than
    /// reading as clean text. The combinations matter more than any
    /// one spelling: the last round passed its own lines while the
    /// neighbour beside each one ran.
    #[test]
    fn a_spaced_or_quoted_key_and_unreadable_json_refuse() {
        let fake = "FAKE-SYNTH-123456";
        for quote in ["", "\"", "'", "`"] {
            for gap in ["", " ", "\t", "  \t "] {
                for sep in ['=', ':'] {
                    for key in ["token", "a[token]", "rsa_key"] {
                        let body =
                            format!("name = x\n{quote}{key}{quote}{gap}{sep}{gap}\"{fake}\"\n");
                        assert!(api_input_credential(body.as_bytes()).is_some(), "{body:?}");
                        assert!(
                            api_field_file_credential(body.as_bytes()).is_some(),
                            "{body:?}"
                        );
                        assert!(
                            api_field_credential(&format!("x={body}"), false).is_some(),
                            "{body:?}"
                        );
                        assert!(
                            !strip_credentials(&body).contains(fake),
                            "{body:?} -> {:?}",
                            strip_credentials(&body)
                        );
                    }
                    let over = format!("x=1\n{quote}_method{quote}{gap}{sep}{gap}\"DELETE\"\n");
                    assert!(api_input_credential(over.as_bytes()).is_some(), "{over:?}");
                    assert!(
                        api_field_file_credential(over.as_bytes()).is_some(),
                        "{over:?}"
                    );
                }
            }
        }
        for value in [
            format!("user?token%20={fake}"),
            format!("user?%22token%22%20:%20%22{fake}%22"),
            format!("user?x=1,%60secret%60%09=%09{fake}"),
        ] {
            assert!(target_credential(&value, "octocat").is_some(), "{value}");
        }
        assert!(override_parameter("user?_method\t=\tDELETE"));
        // An empty value stays absent in the same furniture.
        for body in [
            "token = \"\"\n",
            "token: ''\n",
            "`token` = []\n",
            "token=&x=1",
            "token: false\nsecret: null\npassword: ~\n",
        ] {
            assert_eq!(api_field_file_credential(body.as_bytes()), None, "{body:?}");
        }

        let deep = format!(
            "{}{{\"token\":\"{fake}\"}}{}",
            "{\"a\":".repeat(200),
            "}".repeat(200)
        );
        let mut bodies: Vec<Vec<u8>> = vec![
            deep.into_bytes(),
            format!("{{\"x\":1e999,\"token\":\"{fake}\"}}").into_bytes(),
            format!("{{\"x\":1}}\n{{\"token\":\"{fake}\"}}\n").into_bytes(),
            format!("{{\"token\":\"{fake}\"}} trailing").into_bytes(),
            format!("{{\"token\":\"{fake}\",}}").into_bytes(),
            format!("[{{\"token\":\"{fake}\"}},]").into_bytes(),
            format!("{{'token':'{fake}'}}").into_bytes(),
            // Clean contents don't rescue a shape nobody can inspect.
            b"{\"body\":\"ok\"} trailing".to_vec(),
            b"[1,2,]".to_vec(),
            b"{".to_vec(),
        ];
        let mut bom = vec![0xef, 0xbb, 0xbf];
        bom.extend_from_slice(format!("{{\"token\":\"{fake}\"}}").as_bytes());
        bodies.push(bom);
        let mut invalid = format!("{{\"token\":\"{fake}\",\"x\":\"").into_bytes();
        invalid.extend_from_slice(&[0xff, b'"', b'}']);
        bodies.push(invalid);
        let mut utf16 = vec![0xff, 0xfe];
        for b in format!("{{\"token\":\"{fake}\"}}").bytes() {
            utf16.extend_from_slice(&[b, 0]);
        }
        bodies.push(utf16);
        for body in &bodies {
            assert!(looks_like_json(body), "{body:?}");
            assert!(uninspectable_json(body), "{body:?}");
            assert!(api_input_credential(body).is_some(), "{body:?}");
            assert!(api_field_file_credential(body).is_some(), "{body:?}");
        }
        // A string wholly JSON-like gets the same answer at depth,
        // whether the inner document parses or not.
        for body in [
            format!(r#"{{"body":"{{\"token\":\"{fake}\"}} trailing"}}"#),
            format!(r#"{{"a":[{{"body":"[{{\"secret\":\"{fake}\"}},]"}}]}}"#),
            format!(r#"{{"body":"{{\"token\":\"{fake}\"}}"}}"#),
        ] {
            assert!(api_input_credential(body.as_bytes()).is_some(), "{body}");
            assert!(
                api_field_credential(&format!("x={body}"), false).is_some(),
                "{body}"
            );
        }
        // Braces and brackets opening ordinary prose aren't JSON.
        for body in [
            b"{owner}/{repo} is a placeholder for the path".as_slice(),
            b"[text](https://example.invalid) and more words here",
            b"{ viewer { login } }",
            b"ordinary request text",
        ] {
            assert!(!looks_like_json(body), "{body:?}");
            assert_eq!(api_field_file_credential(body), None, "{body:?}");
        }
        assert!(looks_like_json(b"  {\"x\":1}"));
        assert!(!uninspectable_json(b"  {\"x\":1}"));
        // Numbers answer on the bytes, so the same body parses or
        // refuses whatever features another crate turned on. A
        // number outside the finite range refuses in either build,
        // a tiny exponent is zero, and a string's contents aren't
        // numbers.
        let big = "9".repeat(400);
        for body in [
            "{\"a\":1e999}".to_string(),
            "{\"a\":-1e999}".to_string(),
            "{\"a\":1e+999}".to_string(),
            "{\"a\":1.8e308}".to_string(),
            format!("{{\"a\":{big}.0}}"),
            format!("{{\"a\":{big}}}"),
            format!("{{\"a\":-{big}}}"),
            "[1,{\"a\":2E500}]".to_string(),
        ] {
            assert!(Json::parse(body.as_bytes()).is_none(), "{body}");
            assert!(uninspectable_json(body.as_bytes()), "{body}");
        }
        for body in [
            "{\"a\":1e-999}".to_string(),
            "{\"a\":0e999}".to_string(),
            "{\"a\":1.7976931348623157e308}".to_string(),
            "{\"a\":\"1e999\"}".to_string(),
            "{\"1e999\":1}".to_string(),
            r#"{"a":"\"1e999\" and 1.8e308"}"#.to_string(),
            r#"{"a":"\\","b":2}"#.to_string(),
        ] {
            assert!(Json::parse(body.as_bytes()).is_some(), "{body}");
            assert_eq!(api_input_credential(body.as_bytes()), None, "{body}");
        }
    }

    /// Canonical config, header, XML and GraphQL spellings refuse in
    /// a field wherever they stand, while a sentence, an alias and a
    /// body string stay what they are.
    #[test]
    fn config_xml_and_graphql_lines_arent_prose() {
        let fake = "FAKE-SYNTH-123456";
        let docs = [
            format!("name: x\ntoken: {fake}\n"),
            format!("name: x\n  nested:\n    - token: {fake}\n"),
            format!("[service]\ntoken = {fake}\n"),
            format!("token = \"{fake}\" # rotated\n"),
            format!("export GH_TOKEN={fake}\n"),
            format!("declare -x SESSION_ID='{fake}'\n"),
            format!("# Notes\n\nSome prose about the work.\n\n```sh\nTOKEN={fake}\n```\n"),
            format!("Authorization: Bearer {fake}\n"),
            format!("Authorization: Bearer\t{fake}\n"),
            format!("Accept: Bearer\t{fake}\n"),
            format!("x=1 & token = {fake}\n"),
            format!("data: token: {fake}\n"),
            "password: \"correct horse battery staple\"\n".to_string(),
            format!("callback=//{fake}@evil.example/x\n"),
            format!("callback: //{fake}@intranet/x\n"),
            format!("callback = \"https:{fake}@evil.example/x\"\n"),
            format!("callback = \"\\\\\\\\{fake}@evil.example/x\"\n"),
            format!("1. token: {fake}\n"),
            format!("> token: {fake}\n"),
        ];
        for doc in &docs {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(
                api_field_credential(&format!("x={doc}"), false).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
        }
        // A prose passphrase of plain words is the stated limit, and
        // the sentences around it are notes rather than configs.
        for doc in [
            "# Notes\n\nA token=example in prose, and a token has a shape.\n",
            "Token: the stored token has a shape no token has\n",
            "password: correct horse battery staple\n",
            "sort_key: name\nstatus_code: 200\nrandom_seed: 42\n",
            "search_phrase: hello world\nsecret_name: FOO\nsession_count: 3\n",
            "Link: see https://u:FAKE-SYNTH-123456@evil.example/ for the details\n",
            "basic checks still run, and bearer token is a noun\n",
            "key: build-1\npublic_key: ssh-ed25519 AAAA\n",
            "12:30 the meeting about tokens starts\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }

        let xmls = [
            format!("<x token=\"{fake}\"/>"),
            format!("<x ns:token = '{fake}' ></x>"),
            format!("<token>\n  <![CDATA[{fake}]]>\n</token>"),
            format!("<token><!-- rotated -->{fake}</token>"),
            format!("<x><token><inner>{fake}</inner></token></x>"),
            format!("<token><inner value=\"{fake}\"/></token>"),
            format!("<token value=\"{fake}\"/>"),
            format!("<?xml version=\"1.0\"?>\n<root>\n <rsa_key>\n  {fake}\n </rsa_key>\n</root>"),
            // The same declaration with its close gone, which is
            // what the scrubber's earlier passes leave behind.
            format!("<?xml version=\"1.0\"\n<root>\n <rsa_key>\n  {fake}\n </rsa_key>\n</root>"),
            format!("<token>{fake}"),
            format!("<x a=\"1>2\" token=\"{fake}\"/>"),
        ];
        for doc in &xmls {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            let clean = strip_credentials(doc);
            assert!(!clean.contains(fake), "{doc:?} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{doc:?}");
        }
        for doc in [
            "<_method>DELETE</_method>",
            "<x>\n  <_method>\n    DELETE\n  </_method>\n</x>",
            "<x _method=\"DELETE\"/>",
        ] {
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
        }
        for doc in [
            "<token></token>",
            "<token>  \n </token>",
            "<token><!-- nothing here --></token>",
            "<token><inner/></token>",
            "<token xmlns=\"urn:example\"></token>",
            "<name>x</name>",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
        }

        let queries = [
            format!("query {{ x(token: \"{fake}\") {{ id }} }}"),
            format!("mutation M {{ x(input: {{name: \"n\", rsaKey: \"{fake}\"}}) {{ id }} }}"),
            format!("# a comment\nquery Q($n: Int) {{ x(items: [{{pin: \"{fake}\"}}]) {{ id }} }}"),
            format!("query Q($token: String = \"{fake}\") {{ x(token: $token) {{ id }} }}"),
            format!("fragment F on X {{ y(secret: \"{fake}\") }}"),
            format!("subscription {{ x(authorization: \"Bearer {fake}\") {{ id }} }}"),
            format!("{{ x(token: \"{fake}\") {{ id }} }}"),
            format!("query {{ x(url: \"//{fake}@evil.example/x\") {{ id }} }}"),
            "query { x(_method: \"DELETE\") { id } }".to_string(),
            "query { x(token: 123456) { id } }".to_string(),
            format!("mutation {{ x(input: {{body: \"name: x\\ntoken: {fake}\"}}) {{ id }} }}"),
        ];
        for query in &queries {
            assert!(
                api_field_credential(&format!("query={query}"), false).is_some(),
                "{query}"
            );
            assert!(
                api_field_credential(&format!("a[query]={query}"), false).is_some(),
                "{query}"
            );
            assert!(
                api_field_file_credential(query.as_bytes()).is_some(),
                "{query}"
            );
            assert!(
                api_field_file_credential_for("query", query.as_bytes()).is_some(),
                "{query}"
            );
            let body = format!("{{\"query\":{}}}", serde_json::to_string(query).unwrap());
            assert!(api_input_credential(body.as_bytes()).is_some(), "{body}");
        }
        // A query file that doesn't announce itself still meets the
        // code reading when the caller knows its key.
        let bare = format!("x(token: \"{fake}\") {{ id }}");
        assert!(api_field_file_credential_for("query", bare.as_bytes()).is_some());
        for query in [
            "query { viewer { login } }",
            "query { token: viewer { login } }",
            "query Q($token: String) { x(token: $token) { id } }",
            "query { repository(owner: \"o\", name: \"r\") { id } }",
            "mutation { addComment(input: {body: \"a token=example in prose\"}) { id } }",
            "query { viewer { login } } # token: \"FAKE-SYNTH-123456\"",
            "{ alias: viewer { login } }",
            "query { x(token: null, secret: false) { id } }",
        ] {
            assert_eq!(
                api_field_credential(&format!("query={query}"), false),
                None,
                "{query}"
            );
            assert_eq!(api_field_file_credential(query.as_bytes()), None, "{query}");
            let body = format!("{{\"query\":{}}}", serde_json::to_string(query).unwrap());
            assert_eq!(api_input_credential(body.as_bytes()), None, "{body}");
        }
        assert!(api_input_credential(
            format!("{{\"query\":\"query Q($t: String) {{ x(token: $t) {{ id }} }}\",\"variables\":{{\"token\":\"{fake}\"}}}}").as_bytes()
        ).is_some());
    }

    /// A modifier nobody named fails closed, in any joining, and the
    /// benign meanings beside it keep running. Generating the
    /// compounds is the point: a test that mirrors a list can't tell
    /// a construction from the list it replaced.
    #[test]
    fn an_unnamed_modifier_fails_closed() {
        for modifier in [
            "kerberos",
            "quantum",
            "acme",
            "frobnicator",
            "x25519",
            "ed448",
        ] {
            for word in ["key", "code", "phrase", "seed"] {
                for key in [
                    format!("{modifier}_{word}"),
                    format!("{modifier}{word}"),
                    format!("{modifier}-{word}s"),
                    format!("my{modifier}{word}data"),
                    format!("a[{modifier}_{word}]"),
                ] {
                    assert!(credential_key(&key), "{key}");
                }
            }
        }
        for short in [
            "pin", "otp", "pat", "cred", "pass", "sig", "mfa", "totp", "csrf",
        ] {
            for key in [
                short.to_string(),
                format!("{short}value"),
                format!("user{short}"),
                format!("my{short}data2"),
                format!("{short}_code"),
                format!("{short}codes"),
            ] {
                assert!(credential_key(&key), "{key}");
            }
        }
        for key in [
            "passkey",
            "security_code",
            "accesscode",
            "login_code",
            "resetcode",
            "mfa_code",
            "2fa_code",
            "2FA",
            "one_time_code",
            "onetimecode",
            "seed_phrase",
            "recoveryphrase",
            "authn",
            "authz",
            "authenticator",
            "SAMLResponse",
            "saml_response",
            "keytab",
            "truststore",
            "private_pem",
            "conn_string",
            "connstr",
            "database_url",
            "dburl",
            "redis_uri",
            "tokenbase64",
            "secretblob",
            "tokenencoded",
            "sessionhex",
            "tokentype",
            "token_type",
            "rsa_key",
            "ecdsa_key",
            "ed25519_key",
            "aes_key",
            "symmetric_key",
            "license_key",
            "backup_key",
            "app_key",
            "root_key",
            "db_key",
            "GH_KEY",
            "key_data",
            "key_pem",
            "keychain",
            "codeword",
            "seed_words",
            "secret_name_value",
            "my_secret_name",
            "session_count_value",
            "webauthn",
            "yubikey",
            "invite_code",
            "promo_code",
            "key_der",
            "authheader",
        ] {
            assert!(credential_key(key), "{key}");
        }
        // The scrubber shares the predicate, so a value at rest gets
        // the same answer a call would.
        let fake = "FAKE-SYNTH-123456";
        for key in [
            "passkey",
            "rsa_key",
            "recoverycode",
            "frobnicator_code",
            "key_data",
        ] {
            let clean = strip_credentials(&format!("search issues {key}={fake} rest"));
            assert!(!clean.contains(fake), "{key} -> {clean:?}");
        }
        for key in [
            "sort_key",
            "public_key",
            "public_key_data",
            "cache_key",
            "primary_key",
            "foreign_key",
            "idempotency_key",
            "hotkey",
            "monkey",
            "donkey",
            "turnkey",
            "keyboard",
            "keypath",
            "keynote",
            "keyword",
            "key_value",
            "key_id",
            "key_type",
            "key",
            "status_code",
            "status_code_value",
            "error_code",
            "exit_code",
            "country_code",
            "zip_code",
            "color_code",
            "http_code",
            "response_code",
            "xcode",
            "barcode",
            "unicode",
            "decode",
            "encode",
            "sourcecode",
            "bytecode",
            "keycode",
            "code_review",
            "code_scanning",
            "code",
            "random_seed",
            "randomseed",
            "seed",
            "seed_value",
            "catchphrase",
            "search_phrase",
            "key_phrase",
            "phrase",
            "tokenizer",
            "secretary",
            "author",
            "authenticated",
            "authentic",
            "passenger",
            "passport",
            "pinned",
            "spindle",
            "spin",
            "sacred",
            "compass",
            "patch",
            "design",
            "credit",
            "client_id",
            "private",
            "secret_name",
            "session_count",
            "token_total",
            "secrets_count",
            "connection",
            "author_name",
            "X-GitHub-Api-Version",
        ] {
            assert!(!credential_key(key), "{key}");
        }
    }

    /// A GitHub word anywhere, an interpreter family whole, and TLS
    /// letters that govern something go; the paths that load nothing
    /// and the words that merely cross the letters stay.
    #[test]
    fn glued_aliases_and_code_loading_families_go() {
        for name in [
            "ACTIONSTOKEN",
            "MY_GHTOKEN",
            "XGITHUB_TOKEN",
            "XGITHUBX_TOKEN",
            "MYGITHUB_TOKEN",
            "githubtoken",
            "ghtoken",
            "GH_KEY",
            "GITHUB_KEY",
            "GITHUB_APP_KEY",
            "GH_AUTHN",
            "GITHUB_RSA_KEY",
            "TOKEN_GITHUB",
            "myghtoken",
            "ACTIONS_RECOVERY_CODE",
            "RIGHT_TOKEN",
            "GHCR_PASSKEY",
            "ghe_secret",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "PYTHONPATH",
            "PYTHONSTARTUP",
            "PYTHONHOME",
            "PYTHONIOENCODING",
            "PERL5LIB",
            "PERL5OPT",
            "PERLLIB",
            "RUBYLIB",
            "RUBYOPT",
            "NODE_PATH",
            "NODE_OPTIONS",
            "LUA_PATH",
            "LUA_CPATH",
            "LUA_INIT",
            "CLASSPATH",
            "DOTNET_STARTUP_HOOKS",
            "DOTNET_ROOT",
            "ZDOTDIR",
            "GOFLAGS",
            "GOENV",
            "GOTOOLCHAIN",
            "JAVA_HOME",
            "JDK_JAVA_OPTIONS",
            "PHPRC",
            "PHP_INI_SCAN_DIR",
            "GEM_PATH",
            "BUNDLE_GEMFILE",
            "CARGO_HOME",
            "RUSTC_WRAPPER",
            "JULIA_LOAD_PATH",
            "R_LIBS_USER",
            "TCLLIBPATH",
            "PSModulePath",
            "MY_PLUGIN_PATH",
            "ACME_MODULE_PATH",
            "TOOL_STARTUP_HOOKS",
            "LD_PRELOAD",
            "MY_PRELOAD",
            "BASH_ENV",
            "ENV",
            "PROMPT_COMMAND",
            "CMAKE_PREFIX_PATH",
            "PKG_CONFIG_PATH",
            "LIBRARY_PATH",
            "CPATH",
            "NPM_CONFIG_USERCONFIG",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "PGSSLMODE",
            "PGSSLROOTCERT",
            "OPENSSL_CONF",
            "MYSSLKEY",
            "USESSL",
            "DOTLSVERIFY",
            "NPM_CONFIG_STRICT_SSL",
            "SSLKEYLOGFILE",
            "TLS_VERSION",
            "MY_TLS_VERIFY",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "PATH",
            "MANPATH",
            "INFOPATH",
            "DATA_PATH",
            "CONFIG_PATH",
            "OUTPUT_PATH",
            "CROSSLINE_DIR",
            "CLASSLOAD_DIR",
            "BASSLINE",
            "NPM_TOKEN",
            "SSH_AUTH_SOCK",
            "DBUS_SESSION_BUS_ADDRESS",
            "GH_CONFIG_DIR",
            "GITHUB_ACTIONS",
            "ACTIONS_CACHE_URL",
            "GHOST",
            "HOME",
            "EDITOR",
            "HTTPS_PROXY",
            "FEATURE_FLAGS",
            "RUST_LOG",
        ] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }

    #[test]
    fn empty_metadata_and_bare_targets_answer_by_place() {
        let fake = "FAKE-SYNTH-123456";
        for pair in [
            "token=false",
            "token=null",
            "token=[]",
            "token={}",
            "token=true",
            "_method=false",
        ] {
            assert_eq!(api_field_credential(pair, true), None, "{pair}");
        }
        assert!(api_field_credential("token=false", false).is_some());
        assert!(api_field_credential("token=123456", true).is_some());
        assert_eq!(api_field_credential("secret_name=FOO", false), None);
        assert_eq!(api_field_credential("session_count=3", false), None);
        for header in [
            "Authorization:",
            "Authorization:  ",
            "Authorization",
            "X-Api-Key:",
            "Host:",
        ] {
            assert_eq!(credential_header(header), None, "{header:?}");
        }
        for header in [
            format!("Accept: Bearer\t{fake}"),
            format!("Accept: application/json; Bearer {fake}"),
            format!("X Custom Token: {fake}"),
            format!("X-Custom: //{fake}@evil.example/x"),
            format!("X-Rsa-Key: {fake}"),
        ] {
            assert!(credential_header(&header).is_some(), "{header:?}");
        }
        // The target place says a host belongs there; a name place
        // doesn't, so the same spelling answers differently.
        for value in [
            format!("{fake}@intranet"),
            "foo@bar".to_string(),
            format!("{fake}@intranet:8443"),
        ] {
            assert!(target_credential(&value, "octocat").is_some(), "{value}");
        }
        assert_eq!(password_or_parameter_credential("foo@bar"), None);
        assert_eq!(target_credential("git@intranet", "octocat"), None);
        assert_eq!(target_credential("octocat@intranet", "octocat"), None);
        assert_eq!(
            target_credential("repos/o/r/branches/feat@x", "octocat"),
            None
        );
    }

    /// JSON shape needs furniture, not one character behind a bracket.
    /// Ordinary Markdown keeps running, while a comment or an unquoted
    /// key can't shelter a document beside it. Most of these fail on the
    /// one-character reading by construction: it refused every footnote
    /// here and knew no comment, unquoted key or unmarked encoding.
    #[test]
    fn a_footnote_isnt_json_and_a_comment_isnt_a_shelter() {
        let fake = "FAKE-SYNTH-123456";
        for body in [
            "[1] First, we tried the cache and it missed.",
            "[1] First, we tried the cache.\n\n[2] Second, the index was stale.\n",
            "[true story] the build passed twice.",
            "[2024] was when this broke, more or less.",
            "[false starts] aside, the lane landed.",
            "[null and void] is how the old contract reads.",
            "[\"quoted\"] and then prose follows here.",
            "[-1] points for the cache, I'm afraid.",
            "{'tis the season}",
            "{} is what the API returned for that call.",
            "[] came back even though labels exist.",
            "[ ] unchecked item",
            "- [ ] unchecked item\n- [x] done item\n",
            "[1, 2] is the list we expected to see.",
            "[true, false] were the answers we got.",
            "[[1]] nested, as it turns out, and [NaN] is what it returned.",
            "{owner}/{repo} is a placeholder for the path",
            "[text](https://example.invalid) and more words here",
            "{ viewer { login } }",
            "{name: x, count: 2}",
            "# Title\n\n[1] A footnote under a heading, with prose after it.\n",
            "[1]: the cache note, filed where footnotes go",
        ] {
            assert!(!looks_like_json(body.as_bytes()), "{body:?}");
            assert_eq!(api_field_file_credential(body.as_bytes()), None, "{body:?}");
            // The same prose inside a JSON body string stays prose.
            let wrapped = format!("{{\"body\":{}}}", serde_json::to_string(body).unwrap());
            assert_eq!(api_input_credential(wrapped.as_bytes()), None, "{wrapped}");
        }
        let escaped = "\\u0041".repeat(20);
        for body in [
            format!("{{/*c*/\"body\":\"{escaped}\"}}"),
            format!("// a comment\n{{\"body\":\"{escaped}\"}}"),
            format!("/*c*/ {{\"body\":\"{escaped}\"}}"),
            format!("{{body:\"{escaped}\"}}"),
            "{'body':'x'}".to_string(),
            "{body:`x`}".to_string(),
            "{\"a\":1,}".to_string(),
            "[1,2,] ".to_string(),
            "[NaN]".to_string(),
            "[Infinity]".to_string(),
            "[-Infinity]".to_string(),
            "[undefined]".to_string(),
            "[0x10]".to_string(),
            "[+1]".to_string(),
            "[.5]".to_string(),
            "[1.]".to_string(),
            "{\"a\"=1}".to_string(),
            "{\"a\"=>1}".to_string(),
            "{1:\"x\"}".to_string(),
            "{\"a\" 1}".to_string(),
            "{\"a\":1 \"b\":2}".to_string(),
            "{\"a\":}".to_string(),
            "{\"a\":\"x".to_string(),
            "[1,2".to_string(),
            "{\"a\":".to_string(),
            "{\"a\":1} is what came back".to_string(),
            "{\"a\":1}\n{\"b\":2}\n".to_string(),
            "[1] [2]".to_string(),
            // A JSON5 or numeric flow mapping is the stated price: a
            // key with a JSON value behind it reads as a document
            // nobody can inspect, while a bare-word flow mapping
            // above meets the config reading instead.
            "{count: 2}".to_string(),
            format!("{{/*c*/\"token\":\"{fake}\"}}"),
            format!("{{token:\"{fake}\"}}"),
        ] {
            assert!(looks_like_json(body.as_bytes()), "{body:?}");
            assert!(uninspectable_json(body.as_bytes()), "{body:?}");
            assert!(
                api_field_file_credential(body.as_bytes()).is_some(),
                "{body:?}"
            );
            assert!(api_input_credential(body.as_bytes()).is_some(), "{body:?}");
        }
        // Every UTF-16 and UTF-32 spelling, marked or not, with the
        // prose spelling beside it staying prose.
        let encode = |text: &str, width: usize, little: bool, mark: bool| {
            let mut out = Vec::new();
            let unit = |out: &mut Vec<u8>, value: u32| {
                let bytes = if little {
                    value.to_le_bytes()
                } else {
                    value.to_be_bytes()
                };
                out.extend_from_slice(if little {
                    &bytes[..width]
                } else {
                    &bytes[4 - width..]
                });
            };
            if mark {
                unit(&mut out, 0xfeff);
            }
            for c in text.chars() {
                unit(&mut out, c as u32);
            }
            out
        };
        for width in [2, 4] {
            for little in [true, false] {
                for mark in [true, false] {
                    let doc = encode("  {\"body\":\"x\"}", width, little, mark);
                    assert!(uninspectable_json(&doc), "{width} {little} {mark}");
                    assert!(api_field_file_credential(&doc).is_some());
                    let prose = encode("[1] First, we tried the cache.", width, little, mark);
                    assert!(!looks_like_json(&prose), "{width} {little} {mark}");
                }
            }
        }
        // A JSON-shaped string answers at any depth in the credential
        // check, valid, commented or nested inside another string.
        let inner = |s: &str| serde_json::to_string(s).unwrap();
        for body in [
            format!(
                "{{\"data\":{}}}",
                inner(&format!("{{\"token\":\"{fake}\"}}"))
            ),
            format!(
                "{{\"data\":{}}}",
                inner(&format!("{{/*c*/\"body\":\"{escaped}\"}}"))
            ),
            format!(
                "{{\"data\":{}}}",
                inner(&format!(
                    "{{\"data\":{}}}",
                    inner(&format!("{{\"token\":\"{fake}\"}}"))
                ))
            ),
        ] {
            assert!(api_input_credential(body.as_bytes()).is_some(), "{body}");
            assert!(
                api_field_file_credential(body.as_bytes()).is_some(),
                "{body}"
            );
        }
        // A long integer runs only inside the finite range, exactly:
        // 1e308 stands, while 2e308 and four hundred nines refuse
        // beside 1e999, in either serde build.
        for body in [
            "{\"a\":123456789012345678901234567890}".to_string(),
            format!("{{\"a\":1{}}}", "0".repeat(308)),
        ] {
            assert!(Json::parse(body.as_bytes()).is_some(), "{body}");
            assert_eq!(api_input_credential(body.as_bytes()), None, "{body}");
        }
        for body in [
            format!("{{\"a\":2{}}}", "0".repeat(308)),
            format!("{{\"a\":{}}}", "9".repeat(400)),
            format!("{{\"a\":-{}.0}}", "9".repeat(400)),
        ] {
            assert!(uninspectable_json(body.as_bytes()), "{body}");
        }
    }

    /// Punctuation inside a bracket isn't document furniture. The
    /// reader before this one called it malformed and let furniture
    /// seen earlier outvote a bare word seen later, so a log date
    /// opening an issue body refused as broken JSON while the same
    /// mapping answered differently with its entries swapped. The
    /// prose list is drawn from real issue openers, and every shape
    /// in it also answers inside a JSON body string and in a wide
    /// spelling, since that's where the last round's list stopped.
    #[test]
    fn a_log_date_isnt_broken_json_and_order_doesnt_decide() {
        let prose = [
            "[2024-01-01] ERROR cache missed for key abc",
            "[2024-01-01 10:30:00] ERROR cache missed",
            "[2024-01-01T10:30:00Z] ERROR cache missed",
            "[2024-01-01T10:30:00+01:00] ERROR cache missed",
            "[2024-01-01] [ERROR] cache missed",
            "[INFO] [cache] warmed in 3s",
            "[10:30] the deploy started and then hung",
            "[10:30:45] ERROR timeout after 30s",
            "[10:30-11:00] the window",
            "[1.2.3] release notes: the cache is fixed",
            "[0.9.0] broke the footnote case",
            "[1.2.3-rc.1] release notes",
            "[1.2.3+build.5] release notes",
            "[192.168.1.1] refused the connection",
            "[::1] refused the connection",
            "[2001:db8::1] refused the connection",
            "[fe80::1%eth0] refused the connection",
            "[10.0.0.0/8] is private",
            "[aa:bb:cc:dd:ee:ff] was the address",
            "[100%] of requests missed the cache",
            "[99.9%] uptime, more or less",
            "[3/4] of the tests passed",
            "[2024/01/01] the incident started",
            "[2024-2025] was the window",
            "[1-2] pages in, it crashes",
            "[3-1] final score in the test",
            "[3:1] final score",
            "[1; 2] in the old notation",
            "[1;2]",
            "[1|2] either value works",
            "[1+2] is what the formula says",
            "[1=2] obviously false, but it printed that",
            "[2*3] the matrix shape",
            "[2^10] entries in the table",
            "[1<2] as printed by the tool",
            "[?] unclear what happened",
            "[!] the deploy failed",
            "[?!] really",
            "[#123] fixed the cache",
            "[#123, #124] both fixed",
            "[***] redacted",
            "[...] and so on",
            "[1, 2, ...] and so on",
            "[0, 1) is half open, so 1 is out",
            "[,] neither is this",
            "{,} is not valid, obviously",
            "{\"key\": ...} is the shape we send",
            "{\"key\": \"value\", ...} and more like that",
            "{...} the rest of it",
            "{'a': 1} is the dict it printed",
            "{'a': {'b': 2}} is the dict it printed",
            "{'a', 'b'} is the set",
            "{\"a\", \"b\"} is the set",
            "{a: 1} is the object in the console",
            "{a: {b: 2}} in the console",
            "{3:2} aspect ratio breaks the layout",
            "{ 16 : 9 } aspect ratio",
            "[16:9] aspect ratio",
            "{10:30} the meeting",
            "{note: 3} things to check",
            "{count: 2} was in the config I pasted",
            "{retries: 3, timeout: 30} in the config",
            "{data-x: 1} in the config",
            "{my.field: 1} in the config",
            "{a: 2024-01-01} in the config",
            "{\"a\": 2024-01-01} in the config",
            // Order doesn't decide a mapping: a bare word makes it
            // config wherever it stands, and the guard reads its
            // strings either way.
            "{\"a\": x, \"b\": 1} in the config",
            "{\"b\": 1, \"a\": x} in the config",
            "{name: x, count: 2}",
            "{count: 2, name: x}",
            "# Title\r\n[1]",
            "[] # no labels\r\n",
            "[1];note",
            ";note\n[1]",
            "[1] --note",
            "[1] [2] both papers agree",
            "[1] 2 things went wrong",
            "[\"quoted\", \"more\"] and then prose",
            "[NaN, Infinity] is what it returned",
            "[0xdeadbeef] the marker",
            "[1.5e3] requests per second",
            "[$100] the price",
            "[@octocat] please look",
            "[x = 1] after the step",
            "[^a-z0-9]+ is the pattern",
            "# Title\n\n[2024-01-01] ERROR cache\n",
            "<!-- hidden -->\n[2024-01-01] ERROR cache",
            "---\ntitle: Bug\n---\n[2024-01-01] ERROR cache\n",
            "[2024-01-01] [ERROR] [cache] missed again",
            "# Title\n\n{\"a\":1}\n",
            "# Title\n\n[1,2,3]\n",
            "<!-- instructions -->\n\n{\"a\":1}\n",
        ];
        for body in prose {
            assert!(!looks_like_json(body.as_bytes()), "{body:?}");
            assert_eq!(api_field_file_credential(body.as_bytes()), None, "{body:?}");
            assert_eq!(api_input_credential(body.as_bytes()), None, "{body:?}");
            let wrapped = format!("{{\"body\":{}}}", serde_json::to_string(body).unwrap());
            assert_eq!(api_input_credential(wrapped.as_bytes()), None, "{wrapped}");
            assert_eq!(
                api_field_file_credential(wrapped.as_bytes()),
                None,
                "{wrapped}"
            );
        }
        // Spacing in front of prose stays spacing, in the spellings
        // the readers used to disagree about.
        for prefix in ["\u{b}", "\u{c}", "\u{a0}", "\u{200b}", "\u{feff}"] {
            let body = format!("{prefix}[2024-01-01] ERROR cache");
            assert!(!looks_like_json(body.as_bytes()), "{body:?}");
            let doc = format!("{prefix}{{\"a\":1}}");
            assert!(looks_like_json(doc.as_bytes()), "{doc:?}");
        }
        // Real documents still refuse, clean contents included: a
        // whole container however its keys are joined, JSON5, a
        // second document of any shape, and the stated furniture
        // price with prose behind it.
        for body in [
            "{count: 2}",
            "{data-x: 1}",
            "{my.field: 1}",
            "{a/b: 1}",
            "{@type: 1}",
            "{a@b.com: 1}",
            "{2024-01-01: 1}",
            "{3:2}",
            "{'a': 1}",
            "{a=1}",
            "{a=>1}",
            "[1]\n[2]\n",
            "[1]\n2\n",
            "[1] true",
            "[1] \"x\"",
            "[1]\n# a comment\n[2]\n",
            "{\"a\":1}{\"b\":2}",
            "# a comment\n{\"a\":1}",
            "; a comment\n{\"a\":1}",
            "-- a comment\n{\"a\":1}",
            "<!-- a comment -->{\"a\":1}",
            "// a comment\n{\"a\":1}",
            "/* a comment */ {\"a\":1}",
            "{\"a\":1} is what came back",
            "[{\"a\":1}] is what came back",
            "{\"a\":{\"b\":2}} came back twice",
            "[1,2,] trailing comma in the docs",
            "{a: 1,} trailing comma",
            "[1 2] is what the parser accepted",
            "{\"a\":1 \"b\":2} is what it printed",
            "[/*c*/1] is what it printed",
            "{\"a\":} is what it printed",
            "{\"a\" 1} is what it printed",
            "[1,2",
            "{\"a\":\"x",
        ] {
            assert!(looks_like_json(body.as_bytes()), "{body:?}");
            assert!(uninspectable_json(body.as_bytes()), "{body:?}");
        }
        // A whole valid document is a document that parses, deep
        // nesting included, and one level past the parser's limit
        // is uninspectable rather than prose.
        for body in [
            "{\"a\":1}".to_string(),
            "{\"a\":1,\"a\":2}".to_string(),
            "[1,2,3]".to_string(),
            format!("{}{}", "[".repeat(127), "]".repeat(127)),
        ] {
            assert!(looks_like_json(body.as_bytes()), "{body:.60}");
            assert!(!uninspectable_json(body.as_bytes()), "{body:.60}");
        }
        let deep = format!("{}{}", "[".repeat(128), "]".repeat(128));
        assert!(uninspectable_json(deep.as_bytes()));
        // Wide prose stays prose and wide JSON stays a document,
        // with a non-breaking space in front of either.
        let encode = |text: &str, width: usize, little: bool| {
            let mut out = Vec::new();
            for c in text.chars() {
                let bytes = if little {
                    (c as u32).to_le_bytes()
                } else {
                    (c as u32).to_be_bytes()
                };
                out.extend_from_slice(if little {
                    &bytes[..width]
                } else {
                    &bytes[4 - width..]
                });
            }
            out
        };
        for width in [2, 4] {
            for little in [true, false] {
                for body in [
                    "[2024-01-01] ERROR cache",
                    "[1] First, cache.",
                    "{3:2} aspect",
                ] {
                    assert!(
                        !looks_like_json(&encode(body, width, little)),
                        "{width} {little} {body:?}"
                    );
                }
                for body in ["{\"a\":1}", "[1,2,3]", "\u{a0}{\"a\":1}", "# c\n{\"a\":1}"] {
                    assert!(
                        uninspectable_json(&encode(body, width, little)),
                        "{width} {little} {body:?}"
                    );
                }
            }
        }
    }

    /// A comment outside a plain container is a label on it, not a
    /// second document. The rest reading answered one boolean, so
    /// `[] # no labels came back` refused on every route while the
    /// same body with a sentence after the comment ran, and a loose
    /// container with a label kept refusing after that although the
    /// same container closing into a sentence ran. Every marker
    /// stands on both sides here beside the furniture and NDJSON
    /// spellings that keep their price, because freeing the label
    /// could easily have freed those with it.
    #[test]
    fn a_comment_beside_a_plain_container_isnt_a_document() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        for body in [
            "[] # no labels came back",
            "[1,2,3] # the shard ids",
            "{} # empty result from the API",
            "[ ] # TODO",
            "[2024] # release",
            "[] // no labels",
            "[1]; a note",
            "[1] -- a note here",
            "[1] /* a note */",
            "[1] <!-- a note -->",
            "[1] /* unterminated",
            "[1] <!-- unterminated",
            "# Title\n[1]",
            "<!-- t -->\n[ ]",
            "// a note\n[1,2]",
            "; a note\n{}",
            "-- a note\n[1]",
            "/* a note */ [1]",
            "/* a note */\n[\"bug\"]",
            "# a note\n[1] # another",
            "/*a*/ [1,2] // b",
            "<!--a--> {} <!--b-->",
            "[1] # a\n// b\n/*c*/\n",
            "# a\n// b\n[1]",
            "[\"bug\",\"ui\"] # the labels",
            "[true,false,null,1.5] // the answers",
            "[[1,2],[],{}] # nested",
            "[\"café\"] # a label",
            "[0,-1,1e3] # the numbers",
            "[\"a/b\",\"c:d\"] # the paths",
            "  [1]   # a note\n",
            "\t[1] # a note",
            "\u{a0}[1] # a note",
            "\u{feff}[1] # a note",
            "[1]\u{b}/* a note */",
            "[] # labels: none came back",
            "[1,2,3] # the shard ids: 1, 2, 3",
            "[] # expected {\"a\":1} here",
            "[1] /* [2] {\"a\":1} */",
            "[] # token: expired",
            "[\"{\\\"a\\\":1}\"] # a note",
            "[\"[1,2]\"] # a note",
            // A blank line and real prose already ran, and a comment
            // among them doesn't change that.
            "[] # no labels\n\n",
            "# Title\n\n[1]",
            "[1] <!--c-->\n\n",
            "[] # no labels\nLabels exist though.\n",
            "[1] /* a note */ and then prose follows",
            "# Title\n[1] First, we tried the cache.",
            "[1] [2] both papers agree",
            "[1] 2 things went wrong",
            // A loose container with a label, which this test used
            // to assert refused on purpose. The refusal was the
            // strict parse deciding the shape rather than only
            // whether there was a container to hand back, and
            // `# the dict it printed` shouldn't cost what `is the
            // dict it printed` doesn't. Every marker, both sides,
            // tight and unterminated included, because a fix that
            // freed only the `#` spelling would have left the
            // family standing.
            "{'a': 1} # the dict it printed",
            "['bug','ui'] # the labels",
            "{3:2} # aspect ratio",
            "{count: 2} # a note",
            "[NaN] # a note",
            "[+1] # a note",
            "[.5] # a note",
            "[1.] # a note",
            "[0x10] # a note",
            "[01] # id",
            "[Infinity] # note",
            "[-Infinity] # n",
            "[undefined] # a note",
            "[`tpl`] # n",
            "{a=1} # n",
            "{a=>1} # n",
            "{'a':1} // the dict",
            "{'a':1} /* printed */",
            "{'a':1} <!-- dict -->",
            "{'a':1}; the dict",
            "{'a':1} -- the dict",
            "{'a':1} % the dict",
            "{'a':1} (* the dict *)",
            "{'a':1}#tight",
            "{'a':1}//tight",
            "{'a':1}/*tight*/",
            "{'a':1}<!--tight-->",
            "{'a':1} /* unterminated",
            "{'a':1} <!-- unterminated",
            "# a note\n{'a': 1}",
            "// n\n[NaN]",
            "/*n*/ {3:2}",
            "<!--n-->\n{count: 2}",
            "# a\n{'a':1} # b",
            "/*a*/ [NaN] // b",
            "<!--a-->{3:2}<!--b-->",
            "{'a':1} # a\n// b\n/*c*/\n",
            "{'a':1}\r\n# note\r\n",
            "# t\r\n{'a':1}\r\n",
            "    {'a':1} # dict",
            "[NaN] [2] both papers agree",
        ] {
            assert!(!looks_like_json(body.as_bytes()), "{body:?}");
            assert_eq!(api_field_file_credential(body.as_bytes()), None, "{body:?}");
            assert_eq!(api_input_credential(body.as_bytes()), None, "{body:?}");
            assert_eq!(
                api_field_credential(&format!("data={body}"), false),
                None,
                "{body:?}"
            );
            assert_eq!(
                api_field_credential(&format!("data={body}"), true),
                None,
                "{body:?}"
            );
            let wrapped = wrapped(body);
            assert_eq!(api_input_credential(wrapped.as_bytes()), None, "{wrapped}");
            assert_eq!(
                api_field_file_credential(wrapped.as_bytes()),
                None,
                "{wrapped}"
            );
        }
        // The parsed container is there for the guard only where a
        // comment freed one.
        assert!(plain_container(b"[1] # a note").is_some());
        assert!(plain_container(b"# a note\n[1]").is_some());
        assert!(plain_container(b"[1]").is_none());
        assert!(plain_container(b"[1] prose follows").is_some());
        assert!(plain_container(b"{count: 2} # a note").is_none());
        // Furniture and a second document keep refusing whatever
        // comment stands around them, in either position and
        // between documents included, and a loose first container
        // doesn't excuse the second one behind its label.
        for body in [
            "{\"a\":1} # a note",
            "# a note\n{\"a\":1}",
            "{\"a\":1} /*c*/",
            "[{\"a\":1}] # a note",
            "{\"a\":1} // a note",
            "; a note\n{\"a\":1}",
            "<!--c-->{\"a\":1}",
            "[/*c*/1] # a note",
            "[1 // c\n]",
            "{\"a\":/*c*/1} # a note",
            "[1,2,] # a note",
            "# a note\n[1,2,]",
            "[1 2] # a note",
            "{\"a\":} # a note",
            "{\"a\" 1} # a note",
            "{a: 1,} # a note",
            "[1] [2] # a note",
            "[1] # c\n[2]",
            "[1] /*c*/ [2]",
            "# c\n[1]\n[2]",
            "[1]\n[2] // done",
            "[1] [2] /* unterminated",
            "{\"a\":1} # c\n{\"b\":2}",
            "[1] 2 # a note",
            "[1] # c\n2",
            "[1] true # a note",
            "[1] \"x\" # a note",
            "[1] /*c*/ 2",
            "[1]\n2\n",
            "{'a':1,} # n",
            "{'a' 1} # n",
            "[NaN,2,] # n",
            "[NaN 2] # n",
            "[/*c*/NaN] # n",
            "[NaN] [2]",
            "[NaN] # c\n[2]",
            "[NaN] /*c*/ [2]",
            "# c\n[NaN]\n[2]",
            "[NaN] 2 # n",
            "[NaN] # c\n2",
            "[NaN] true # n",
            "[NaN] 'x'",
            "{'a':1} {'b':2}",
            "[NaN",
            "{'a': 1",
        ] {
            assert!(looks_like_json(body.as_bytes()), "{body:?}");
            assert!(uninspectable_json(body.as_bytes()), "{body:?}");
            assert!(
                api_field_file_credential(body.as_bytes()).is_some(),
                "{body:?}"
            );
            assert!(api_input_credential(body.as_bytes()).is_some(), "{body:?}");
            assert!(
                api_input_credential(wrapped(body).as_bytes()).is_some(),
                "{body:?}"
            );
        }
        // A whole container is still a document, valid or loose.
        for body in ["[1,2,3]", "[]", "{}", "[1]\n", "  [1]  "] {
            assert!(looks_like_json(body.as_bytes()), "{body:?}");
            assert!(!uninspectable_json(body.as_bytes()), "{body:?}");
        }
        for body in ["{'a': 1}", "{count: 2}", "[NaN]", "[+1]", "{3:2}", "['a']"] {
            assert!(looks_like_json(body.as_bytes()), "{body:?}");
            assert!(uninspectable_json(body.as_bytes()), "{body:?}");
        }
        // `[1e999] # a note` stood in the refusing list above while
        // the strict parse decided the shape. It still refuses on
        // every route, but for the number rather than the label,
        // exactly as `[1e999] is what it returned` always did; the
        // guard's own test holds the routes.
        for body in [
            "[1e999] # a note",
            "# a note\n[1e999]",
            "[NaN, 1e999] # n",
            "{'a': 1e999} # n",
        ] {
            assert!(
                opening_container_number_out_of_range(body.as_bytes()),
                "{body:?}"
            );
        }
        // The comment frees the shape rather than what stands in or
        // beside the container on an api route.
        for body in [
            format!("[\"{{\\\"token\\\":\\\"{fake}\\\"}}\"] # a note"),
            format!("[\"token: {fake}\"] # a note"),
            format!("[] # token: {fake}"),
            format!("[\"https://user:{fake}@evil.example/x\"] # a note"),
            format!("# a note\n[\"token: {fake}\"]"),
            format!("data: [\"{{\\\"token\\\":\\\"{fake}\\\"}}\"] # a note"),
            format!("[\"{{\\\"token\\\":\\\"{fake}\\\"}}\"] and then prose"),
            format!("[\"{{\\\"token\\\":\\\"{fake}\\\"}}\"] # a note\nProse follows.\n"),
            // The loose spellings answer the same way, in the
            // container and in its label alike.
            format!("{{'a':1}} # token: {fake}"),
            format!("# token: {fake}\n{{'a':1}}"),
            format!("[NaN] /* token: {fake} */"),
            format!("{{'token': '{fake}'}} # note"),
        ] {
            assert!(
                api_field_file_credential(body.as_bytes()).is_some(),
                "{body:?}"
            );
            assert!(api_input_credential(body.as_bytes()).is_some(), "{body:?}");
        }
    }

    /// A quoted Actions flow step is the config the bare-brace
    /// grammar learned to see, not loose JSON. The shape reader
    /// claimed every flow container whose values were quoted or
    /// numeric, so the canonical checkout step refused while its
    /// unquoted neighbour ran. A reference standing whole as a value
    /// is the signal here, in either order and either quote, and the
    /// clean flow prices beside it say exactly how far it reaches.
    #[test]
    fn a_quoted_reference_flow_meets_the_config_reading() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        for doc in [
            "with: {token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0}".to_string(),
            "env: {NODE_AUTH_TOKEN: \"${{ secrets.NPM_TOKEN }}\", CI: \"true\"}".into(),
            "        with: {token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0}\n".into(),
            "        env: {NODE_AUTH_TOKEN: \"${{ secrets.NPM_TOKEN }}\", CI: \"true\"}\n".into(),
            "with: {fetch-depth: 0, token: \"${{ secrets.GITHUB_TOKEN }}\"}".into(),
            "env: {CI: \"true\", NODE_AUTH_TOKEN: \"${{ secrets.NPM_TOKEN }}\"}".into(),
            "with: {token: \"${{ secrets.GITHUB_TOKEN }}\"}".into(),
            "{token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0}".into(),
            "# workflow\n{token: \"${{ secrets.X }}\", fetch-depth: 0}\n".into(),
            "with: {token: \"${{secrets.GITHUB_TOKEN}}\", submodules: true}".into(),
            "with: {token: '${{ secrets.X }}', fetch-depth: 0}".into(),
            "with: {token: \"${{ inputs.token }}\", fetch-depth: 0}".into(),
            "with: {token: \"${{ github.token }}\", fetch-depth: 0}".into(),
            "with: {token: \"${{ steps.auth.outputs.token }}\", fetch-depth: 0}".into(),
            "with: {ref: \"${{ github.ref }}\", fetch-depth: 0}".into(),
            "env: {TOKEN: \"${TOKEN}\", CI: \"true\"}".into(),
            "env: {TOKEN: \"{{ env.TOKEN }}\", CI: \"true\"}".into(),
            "headers: {Authorization: \"Bearer ${{ secrets.X }}\", Accept: \"application/json\"}".into(),
            "with: {options: {token: \"${{ secrets.X }}\"}, fetch-depth: 0}".into(),
            "with: {token: \"${{ secrets.X }}\", labels: [\"a\", \"b\"], draft: true}".into(),
            "with: {token: \"${{ secrets.X }}\", path: \"src\", fetch-depth: 0}".into(),
            "with: {token: \"${{ secrets.X }}\", fetch-depth: 0} # checkout".into(),
            "steps: [{token: \"${{ secrets.X }}\", fetch-depth: 0}]".into(),
            "{'token': \"${{ secrets.X }}\", n: 0}".into(),
            // The neighbours that already ran, so the spellings
            // can't drift apart again.
            "with: {token: ${{ secrets.GITHUB_TOKEN }}, fetch-depth: 0}".into(),
            "with:\n  token: \"${{ secrets.GITHUB_TOKEN }}\"\n  fetch-depth: 0\n".into(),
            "with: {token: \"${{ secrets.GITHUB_TOKEN }}\", other: x}".into(),
            "- uses: actions/checkout@v4\n  with: {token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0}\n".into(),
            "name: ci\njobs:\n  build:\n    runs-on: ubuntu-latest\n    permissions: {contents: read, id-token: write}\n    steps:\n      - uses: actions/checkout@v4\n        with: {token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0}\n      - run: make test\n        env: {NODE_AUTH_TOKEN: \"${{ secrets.NPM_TOKEN }}\", CI: \"true\"}\n".into(),
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_field_credential(&format!("data={doc}"), false), None, "{doc:?}");
            assert_eq!(api_field_credential(&format!("data={doc}"), true), None, "{doc:?}");
            assert_eq!(api_input_credential(wrapped(&doc).as_bytes()), None, "{doc:?}");
            assert_eq!(api_field_file_credential(wrapped(&doc).as_bytes()), None, "{doc:?}");
        }
        // The config reading judges what the shape freed, so a
        // literal in the same quoted flow refuses in either order,
        // shaped or plain, and references the credential reader
        // doesn't recognise don't free anything.
        for doc in [
            format!("with: {{token: \"{fake}\", fetch-depth: 0}}"),
            format!("env: {{NODE_AUTH_TOKEN: \"{fake}\", CI: \"true\"}}"),
            format!("with: {{ref: \"${{{{ github.ref }}}}\", token: \"{fake}\", fetch-depth: 0}}"),
            "with: {ref: \"${{ github.ref }}\", token: \"hunter\", fetch-depth: 0}".into(),
            format!("with: {{token: \"${{{{ secrets.X }}}}\", secret: \"{fake}\"}}"),
            format!("with: {{token: \"{{{{ {fake} }}}}\", fetch-depth: 0}}"),
            format!("with: {{token: \"${{{{ secrets.{fake} }}}}\", fetch-depth: 0}}"),
            "with: {token: \"${TOKEN:-hunter}\", fetch-depth: 0}".into(),
            format!("with: {{token: \"${{{{ secrets.X }}}}{fake}\", fetch-depth: 0}}"),
            format!("headers: {{Authorization: \"Bearer {fake}\", Accept: \"text\"}}"),
            format!("- uses: actions/checkout@v4\n  with: {{token: \"{fake}\", fetch-depth: 0}}\n"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                api_field_credential(&format!("data={doc}"), false).is_some(),
                "{doc:?}"
            );
            assert!(
                api_input_credential(wrapped(&doc).as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        // The loose price that moves is the reference mapping alone.
        // Clean flow without one, a reference beside furniture and a
        // second document behind one all keep refusing.
        for doc in [
            "{count: 2}",
            "{name: \"build\", count: 2}",
            "with: {fetch-depth: 0, path: \"src\"}",
            "env: {CI: \"true\", NODE_ENV: \"production\"}",
            "{\"a\":1,}",
            "{'a': 1}",
            "{data-x: 1}",
            "with: {token: \"${{ secrets.X }}\", fetch-depth: 0,}",
            "with: {\"token\": \"${{ secrets.X }}\", fetch-depth: 0}",
            "with: {token: \"${{ secrets.X }}\", /*c*/ fetch-depth: 0}",
            "with: {token: \"${{ secrets.X }}\" fetch-depth: 0}",
            "{token: \"${{ secrets.X }}\", n: 0} [2]",
            "{token: \"${{ secrets.X }}\", n: 0}\n2\n",
            "[1] {token: \"${{ secrets.X }}\", n: 0}",
            "with: {token: \"${{ secrets.X }}\", fetch-depth: 0} [2]",
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
        }
        assert!(!looks_like_json(
            b"{token: \"${{ secrets.X }}\", fetch-depth: 0}"
        ));
        assert!(looks_like_json(b"{name: \"build\", count: 2}"));
        assert!(looks_like_json(
            b"{token: \"${{ secrets.X }}\", fetch-depth: 0,}"
        ));
    }

    /// The scans a hot machine found quadratic, held to their
    /// work rather than to a clock. A template search ends at the
    /// first byte a name can't hold, the variable sweep carries its
    /// close positions beside its openings, the loose reading only
    /// moves forwards over the remainder behind an assignment, and
    /// the number scan runs only on a document serde read whole.
    /// The long atom stands in the sweep list this time, spaced
    /// and unspaced, because its absence is what let the last
    /// round call the sweep linear: the counter already measured
    /// 2,004.70 examined per byte for that shape at 40 KB, and no
    /// shipped shape asked it to.
    #[test]
    fn a_body_of_braces_and_a_long_line_cost_their_length() {
        for text in [
            format!("a: {}", "{".repeat(80_000)),
            format!("a: {}", "${".repeat(40_000)),
            "{{ a ".repeat(16_000),
            "${x:?".repeat(16_000),
            format!("{}}}", "${x:?".repeat(16_000)),
            "%A".repeat(40_000),
            "{{ env.TOKEN }} ".repeat(5_000),
            "${TOKEN:?need it} ".repeat(5_000),
            // One long unbroken atom behind thousands of openings
            // that share one close, in every spelling that carried
            // the square: spaced, unspaced, digit-bearing, a URL
            // tail, a shouting name no early answer rescues, the
            // spaced tail that never was slow, and many long atoms
            // with an opening apiece.
            format!("{} {}}}", "${x:?".repeat(1_000), "a".repeat(5_000)),
            format!("{} {}}}", "${x:?".repeat(4_000), "a".repeat(20_000)),
            format!("{} {}}}", "${x:?".repeat(16_000), "a".repeat(80_000)),
            format!("{}{}}}", "${x:?".repeat(8_000), "a".repeat(40_000)),
            format!("{} {}}}", "${x:?".repeat(8_000), "A".repeat(40_000)),
            format!("{} {}}}", "${x:?".repeat(8_000), "a1".repeat(24_000)),
            format!(
                "{} https://e.com/{}}}",
                "${x:?".repeat(8_000),
                "a".repeat(40_000)
            ),
            format!("{}{}}}", "${x:?".repeat(8_000), " word".repeat(8_000)),
            format!("${{x:? {} }} ", "a".repeat(400)).repeat(500),
            format!("{}}}", "${x:?".repeat(190_000)),
        ] {
            let mut work = 0;
            let spans = variable_spans_work(&text, &mut work);
            // Sixteen, not the old six: the counter now charges
            // the boundary searches each query makes, a step per
            // halving, and the trim that finds a clipped range's
            // core beside them, so the closed `${x:?` body
            // measures 11.62 per byte at 80 KB and 13.20 at
            // 950 KB where it measured 5.20 with those searches
            // uncounted and unmade. The long atom measures 7.80,
            // 8.20 and 8.60
            // at 10, 40 and 160 KB, growing only with the search
            // depth, and a square would pass sixteen before the
            // smallest of those sizes.
            assert!(
                work <= text.len() * 16,
                "{} bytes cost {work} examined, {} spans",
                text.len(),
                spans.len()
            );
        }
        // The references themselves still read whole, long names
        // and error messages included.
        for text in [
            "{{ env.TOKEN }}".to_string(),
            "${{ secrets.GITHUB_TOKEN }}".to_string(),
            // Long by segments, since one segment past a name's
            // length is the shaped literal a template mustn't excuse.
            format!("{{{{ {} }}}}", vec!["segment"; 500].join(".")),
            format!("${{x:?{}}}", "need it ".repeat(500)),
            "${TOKEN:-}".to_string(),
            "$TOKEN and %TOKEN% and $(TOKEN)".to_string(),
        ] {
            assert!(!variable_spans(&text).is_empty(), "{text:.60}");
        }
        // The counter above includes the trailing index, build
        // and queries alike, and the whole message still answers:
        // a shaped word behind tens of thousands of openings that
        // share one close excuses none of them.
        assert!(
            variable_spans(&format!("{} FAKE-SYNTH-123456}}", "${x:?".repeat(4_000))).is_empty()
        );
        assert_eq!(
            variable_spans(&format!("{}}}", "${x:?".repeat(4_000))).len(),
            4_000
        );
        assert!(variable_spans("{{ a {{ b }}").len() <= 1);
        // Caching a clipped range mustn't move a single answer.
        // A shouting name is the clean long atom, so the openings
        // in front of one keep their references with or without a
        // space, while a shaped spelling at the atom's start,
        // middle or end excuses none of them — and neither does a
        // long lowercase, digit-bearing or URL-tail atom.
        let clean = "A".repeat(5_000);
        for text in [
            format!("{} {clean}}}", "${x:?".repeat(1_000)),
            format!("{}{clean}}}", "${x:?".repeat(1_000)),
            format!("{} https://e.com/{clean}}}", "${x:?".repeat(1_000)),
            // The close clips the atom before its shaped letter,
            // so the whole atom being shaped doesn't count.
            format!("{} {clean}}}a", "${x:?".repeat(1_000)),
        ] {
            assert_eq!(variable_spans(&text).len(), 1_000, "{text:.60}");
        }
        for tail in [
            format!("FAKE-SYNTH-123456{clean}"),
            format!(
                "{}FAKE-SYNTH-123456{}",
                "A".repeat(2_500),
                "A".repeat(2_500)
            ),
            format!("{clean}FAKE-SYNTH-123456"),
            "a".repeat(5_000),
            "a1".repeat(3_000),
            format!("https://e.com/{}", "a".repeat(5_000)),
        ] {
            for text in [
                format!("{} {tail}}}", "${x:?".repeat(1_000)),
                format!("{}{tail}}}", "${x:?".repeat(1_000)),
            ] {
                assert!(variable_spans(&text).is_empty(), "{text:.60}");
            }
        }
        // Many long atoms, each with its own opening: the clean
        // ones keep their references and the shaped one loses
        // only itself.
        let clean_one = format!("${{x:? {}}} ", "A".repeat(400));
        let shaped_one = format!("${{x:? {}}}", "a".repeat(400));
        let many = clean_one.repeat(200) + &shaped_one;
        assert_eq!(variable_spans(&many).len(), 200);
        // The clip itself, asked directly at both ends, since a
        // query that starts or ends inside an atom can't lean on
        // the whole atom either way. A version stands clean whole
        // and shaped where a clip leaves only its tail; a shouting
        // name with one lowercase letter answers the other way
        // round at whichever end the letter stands.
        let version = format!("1{}-abcd1234", ".1".repeat(50));
        let text = format!("x {version} y");
        let index = LineIndex::new(&text);
        let at = 2;
        assert!(!index.strong_in(at, at + version.len()));
        assert!(index.strong_in(at + version.len() - 8, at + version.len()));
        for (atom, from, to) in [
            (format!("{}a", "A".repeat(100)), 0, 100),
            (format!("a{}", "A".repeat(100)), 1, 101),
        ] {
            let text = format!("x {atom} y");
            let index = LineIndex::new(&text);
            assert!(index.strong_in(2, 2 + atom.len()), "{atom:.20}");
            assert!(!index.strong_in(2 + from, 2 + to), "{atom:.20}");
            // Asked twice, so the held answer is the one judged.
            assert!(!index.strong_in(2 + from, 2 + to), "{atom:.20}");
        }
        assert!(variable_spans(&format!("{{{{ {} }}}}", "a".repeat(4_000))).is_empty());
        // Every assignment on a long line asks about the remainder
        // behind it, and the remainders together cost a few times
        // the line rather than its square. The plain version of
        // the same line stands beside the braced one, since that's
        // the comparison that isolated the shape question.
        for line in [
            (0..4_000)
                .map(|i| format!("a{i}: {{x: y}}"))
                .collect::<Vec<_>>()
                .join(" "),
            (0..4_000)
                .map(|i| format!("a{i}: [1, 2]"))
                .collect::<Vec<_>>()
                .join(" "),
            (0..4_000)
                .map(|i| format!("a{i}:y"))
                .collect::<Vec<_>>()
                .join(","),
            (0..4_000)
                .map(|i| format!("a{i}: [\"x\"]"))
                .collect::<Vec<_>>()
                .join(" "),
        ] {
            let mut work = 0;
            for assignment in line_assignments(&line) {
                let rest = trim_spacing_start(&line[assignment.value_at..]);
                looks_like_json_work(rest.as_bytes(), &mut work);
                let mut numbers = 0;
                Json::parse_work(rest.as_bytes(), &mut numbers);
                work += numbers;
            }
            assert!(
                work <= line.len() * 4,
                "{} bytes cost {work} examined",
                line.len()
            );
            // The line itself still answers clean, the way its
            // short spelling does.
            assert_eq!(api_input_credential(line.as_bytes()), None);
        }
        // An unclosed comment or string behind an assignment is
        // the other shape: the reading travels to the end of the
        // line once, claims the container, and the line refuses
        // there rather than asking the assignments behind it.
        for line in [
            (0..4_000)
                .map(|i| format!("a{i}: [/*"))
                .collect::<Vec<_>>()
                .join(" "),
            format!("a: [\"{}", "x ".repeat(50_000)),
        ] {
            let first = &line[line_assignments(&line)[0].value_at..];
            let mut work = 0;
            assert!(looks_like_json_work(
                trim_spacing_start(first).as_bytes(),
                &mut work
            ));
            assert!(work <= line.len(), "{} bytes cost {work}", line.len());
            assert!(api_input_credential(line.as_bytes()).is_some());
        }
        // A document serde won't read never reaches the number
        // scan, however long the tail behind the first bad byte.
        let mut work = 0;
        let bad = format!("{{x {}", "1 ".repeat(100_000));
        assert!(Json::parse_work(bad.as_bytes(), &mut work).is_none());
        assert_eq!(work, 0);
        let good = format!("[{}1]", "1,".repeat(50_000));
        assert!(Json::parse_work(good.as_bytes(), &mut work).is_some());
        assert_eq!(work, good.len());
    }

    /// One line's index, build and queries together, held to the
    /// line's length rather than to a clock.
    ///
    /// Two smaller squares sat beside the long atom and neither
    /// was in any counter a test read. `prefix_class` walked every
    /// earlier assignment for each credential key when no tight
    /// `=` had appeared — or when the first one stood late, behind
    /// thousands of colon fields — so repeated `token: expired `
    /// took 0.24s at 240 KB and 2.11s at 900 KB. A segment query
    /// scanned every later cut that wasn't a field for its mode,
    /// so clean Digest pairs reached 2.95s at 704 KB and token
    /// fields in front of a comment full of `, a: x` cuts 2.63s
    /// at 672 KB. The index decides both answers once at build
    /// time now, and the build charges its real passes, the
    /// variable sweep inside the assignments reader included,
    /// where a flat twice-the-length charge could hide that
    /// sweep's own square.
    ///
    /// The bound is generous on purpose. A credential-dense line
    /// measures 44.73 units per byte for token fields and 47.19
    /// for tight ones, almost all of it the bounded 512-byte
    /// prefix each field honestly charges, while the shapes that
    /// already held measure between 6.50 and 14.60 — a square at
    /// these sizes would measure in the hundreds, so
    /// 64 separates the two without pinning constants another
    /// reader may move. The counter sees the index build, its
    /// queries and that prefix; it doesn't see the scheme,
    /// spaced-name and value readers the line reading also runs,
    /// so the release timings in the documents carry what those
    /// cost, and the shapes below stand in this test partly so
    /// the suite's own runtime holds the readers the counter
    /// can't.
    #[test]
    fn a_lines_index_costs_its_length() {
        fn line_work(line: &str) -> (bool, usize) {
            let index = LineIndex::new(line);
            let answer = line_credential_indexed(line, &[], &index, false);
            (answer, index.work.get())
        }
        let shapes: Vec<(&str, String, bool)> = vec![
            // The two squares, with the late tight `=` and the
            // tight spelling beside the colon one.
            ("token fields", "token: expired ".repeat(8_000), false),
            ("tight tokens", "token=expired ".repeat(4_000), false),
            (
                "late tight",
                format!(
                    "{}{}",
                    "a: x ".repeat(4_000),
                    "token=expired ".repeat(4_000)
                ),
                false,
            ),
            (
                "digest pairs",
                format!("Accept: Digest {}", vec!["a=expired"; 16_000].join(", ")),
                false,
            ),
            (
                "comment cuts",
                format!(
                    "{}# {}",
                    "token: expired ".repeat(4_000),
                    vec!["a: x"; 4_000].join(", ")
                ),
                false,
            ),
            (
                "block comment cuts",
                format!(
                    "{}/* {} */",
                    "token: expired ".repeat(4_000),
                    vec!["a: x"; 4_000].join(", ")
                ),
                false,
            ),
            // The shapes that held, so a fix for the squares
            // can't quietly make an ordinary line the slow one.
            ("braces", format!("a: {}", "{".repeat(100_000)), false),
            ("prose", "the cache missed today. ".repeat(4_166), false),
            (
                "flow",
                (0..4_000)
                    .map(|i| format!("a{i}: {{x: y}}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                false,
            ),
            ("assignments", "a: x ".repeat(8_000), false),
            ("shaped atoms", "abc123456 ".repeat(4_000), false),
            ("quotes", "\"a\" ".repeat(8_000), false),
            ("brackets", "a: {x: y} ".repeat(4_000), false),
            (
                "block comments",
                format!("token: expired {}", "/* c, a: x */ ".repeat(8_000)),
                false,
            ),
            (
                "many comment spans",
                format!("{}token: expired", "/*c*/ ".repeat(16_000)),
                false,
            ),
            ("bearer", "Bearer $T, ".repeat(4_000), false),
            // The tight spellings the comment reader learned, and
            // a line with no spacing in it at all. That last one
            // was a real square the counter couldn't see, because
            // a value reader outside the index searched the whole
            // suffix behind every credential field for spacing;
            // the shape stands here so the suite's own runtime
            // holds it, and the counter holds the index beside it.
            (
                "blocks between fields",
                "{token: expired, /* build */ sha: abc123456} ".repeat(4_000),
                false,
            ),
            (
                "tight semi params",
                "token=expired;/*note*/sha=abc123456;".repeat(8_000),
                false,
            ),
            (
                "comment chain before a key",
                format!("token: expired, {} sha: abc123456", "/*c*/ ".repeat(16_000)),
                false,
            ),
            (
                "unclosed blocks",
                format!("{}x", "a: /* ".repeat(16_000)),
                false,
            ),
            (
                "addresses in brackets",
                format!("{}1]", "[https://e.com/x, ".repeat(8_000)),
                false,
            ),
            (
                "many addresses",
                "see https://e.com/a/*b*/c#frag?x=1&y=2 ".repeat(4_000),
                false,
            ),
            (
                "urls",
                "see https://e.com/a/b?x=1&y=2 ".repeat(4_000),
                false,
            ),
            (
                "deep nesting",
                format!("a: {}{}", "{x: ".repeat(10_000), "}".repeat(10_000)),
                true,
            ),
            // A shaped word 750 KB into a comment still refuses,
            // so no bound cuts a long line short to buy the speed.
            (
                "shaped far comment",
                format!("token: expired # {}abc123456", "word ".repeat(150_000)),
                true,
            ),
            // The long atom through a whole index build, whose
            // assignments pass runs the variable sweep itself.
            (
                "long atom line",
                format!("{} {}}}", "${x:?".repeat(8_000), "a".repeat(40_000)),
                false,
            ),
            (
                "fields and a long atom",
                format!("{}{}", "token: expired ".repeat(4_000), "A".repeat(80_000)),
                false,
            ),
        ];
        for (name, line, credential) in &shapes {
            let (answer, work) = line_work(line);
            assert_eq!(answer, *credential, "{name}");
            assert!(
                work <= line.len() * 64,
                "{name}: {} bytes cost {work} examined",
                line.len()
            );
        }
        // Token-comment lines answer a line at a time in
        // production, so their work sums the same way.
        let text = "token: expired # note\n".repeat(4_000);
        let work: usize = text.lines().map(|line| line_work(line).1).sum();
        assert!(work <= text.len() * 64, "{} bytes cost {work}", text.len());
        // The build can't hide the sweep it runs: an index over
        // the long-atom line charges at least what the sweep
        // alone charges, where the flat charge it replaced said
        // twice the length for the assignments and the comments
        // together.
        let line = format!("{} {}}}", "${x:?".repeat(8_000), "a".repeat(40_000));
        let mut sweep = 0;
        variable_spans_work(&line, &mut sweep);
        assert!(LineIndex::new(&line).work.get() >= sweep);
        // The segment answers themselves didn't move when the
        // cuts were pre-decided: a real field after a flow
        // comment keeps its bargain, a comma in a comment
        // invents no field, and a Digest comma names none either.
        for (line, credential) in [
            ("token: expired /* note */, sha: abc123456", false),
            ("token: expired # rotated, old: FAKE-SYNTH-123456", true),
            ("Accept: Digest a=expired, b=FAKE-SYNTH-123456", true),
            ("Accept: Digest a=expired, a=expired", false),
            ("token=expired,x:FAKE-SYNTH-123456", true),
            ("{token: expired, sha: abc123456}", false),
        ] {
            assert_eq!(line_work(line).0, credential, "{line}");
        }
    }

    /// An empty value can't hide the real one, and the canonical form
    /// of a config reads as config wherever its key stands. The empty
    /// concatenations are generated, since the old reader returned at
    /// the first quote and every one of these ran on it; plain values
    /// carry the structured cases, so a shaped word can't do the work
    /// the furniture is supposed to do.
    #[test]
    fn an_empty_value_and_a_second_assignment_dont_hide_anything() {
        let fake = "FAKE-SYNTH-123456";
        for empty in [
            "\"\"",
            "''",
            "``",
            "\" \"",
            "[]",
            "{}",
            "{ }",
            "[null, \"\"]",
            "{\"x\": false}",
            "[[], {}]",
            "\"\"[]",
            "[]\"\"",
        ] {
            for gap in ["", " "] {
                for doc in [
                    format!("token={empty}{gap}{fake}"),
                    format!("TOKEN={empty}{gap}{fake}\n"),
                    format!("token: {empty}{gap}{fake}\n"),
                    format!("x=1\n_method={empty}{gap}DELETE\n"),
                ] {
                    assert!(
                        api_field_file_credential(doc.as_bytes()).is_some(),
                        "{doc:?}"
                    );
                    assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
                    assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
                }
                let target = format!("user?token={empty}{gap}{fake}");
                if !target.contains(' ') || gap.is_empty() {
                    assert!(target_credential(&target, "octocat").is_some(), "{target}");
                }
            }
        }
        for (doc, secret) in [
            (
                format!("DEBUG=1 TOKEN={fake} curl https://example.com\n"),
                fake,
            ),
            ("x=1 token=hunter cmd\n".into(), "hunter"),
            ("sudo TOKEN=hunter cmd\n".into(), "hunter"),
            ("declare -x -r TOKEN=hunter\n".into(), "hunter"),
            ("env -i FOO=1 TOKEN=hunter cmd\n".into(), "hunter"),
            ("(TOKEN=hunter) \n".into(), "hunter"),
            ("echo hi | TOKEN=hunter cmd\n".into(), "hunter"),
            ("Environment=TOKEN=hunter\n".into(), "hunter"),
            ("{name: x, token: hunter, other: y}\n".into(), "hunter"),
            ("{name: x, token: hunter}\n".into(), "hunter"),
            ("token: |\n  hunter\n".into(), "hunter"),
            ("token: >-\n  hunter smith\n".into(), "hunter"),
            ("a:\n  token: |2\n    hunter\n".into(), "hunter"),
            ("- token: |\n    hunter\n".into(), "hunter"),
            ("token: &a hunter\n".into(), "hunter"),
            ("token: !!str hunter\n".into(), "hunter"),
            (format!("x: &a {fake}\ntoken: *a\n"), fake),
            ("token: *undefined\n".into(), "undefined"),
            ("token:\n  hunter\n".into(), "hunter"),
            ("token:\n  - hunter\n".into(), "hunter"),
            ("token:\n- hunter\n".into(), "hunter"),
            ("token:\n  name: hunter\n".into(), "hunter"),
            ("token: correct horse\n  battery staple\n".into(), "battery"),
            ("token = \"\"\"\nhunter\n\"\"\"\n".into(), "hunter"),
            ("token = '''\nhunter\n'''\n".into(), "hunter"),
            ("// token: hunter\n".into(), "hunter"),
            ("/* token: hunter */\n".into(), "hunter"),
            ("<!-- token: hunter -->\n".into(), "hunter"),
            ("-- token: hunter\n".into(), "hunter"),
            ("% token: hunter\n".into(), "hunter"),
            ("; token=hunter\n".into(), "hunter"),
            ("name: x # token=hunter\n".into(), "hunter"),
            ("name: x // token=hunter really\n".into(), "hunter"),
            ("<?php token=\"hunter\" ?>\n".into(), "hunter"),
            ("**token:** hunter\n".into(), "hunter"),
            ("| token | hunter |\n".into(), "hunter"),
            ("| name | x | token | hunter |\n".into(), "hunter"),
            ("- [ ] token: hunter\n".into(), "hunter"),
            (
                "machine example.com login u password hunter\n".into(),
                "hunter",
            ),
            ("default login u password hunter\n".into(), "hunter"),
            ("ENV TOKEN hunter\n".into(), "hunter"),
            ("ENV TOKEN=hunter\n".into(), "hunter"),
            ("ARG TOKEN hunter\n".into(), "hunter"),
            ("token -> \"hunter\"\n".into(), "hunter"),
            ("token -> hunter\n".into(), "hunter"),
            ("token := hunter\n".into(), "hunter"),
            ("'token' => 'hunter'\n".into(), "hunter"),
            ("config=dict(token=\"hunter\")\n".into(), "hunter"),
            ("token: $(gh auth token)\n".into(), "gh"),
            ("token: ${TOKEN:-hunter}\n".into(), "hunter"),
            (format!("token: ${{TOKEN}}{fake}\n"), fake),
            (format!("a token={fake} in prose\n"), fake),
            ("set -x TOKEN hunter\n".into(), "hunter"),
            ("os.environ[\"TOKEN\"] = \"hunter\"\n".into(), "hunter"),
            ("curl -u user:hunter https://example.com\n".into(), "hunter"),
            (
                format!("curl --user user:{fake} https://example.com\n"),
                fake,
            ),
            ("git clone https://u:hunter@h.example/r\n".into(), "hunter"),
            ("token: {value: hunter}\n".into(), "hunter"),
            ("x: &a\n  hunter\ntoken: *a\n".into(), "hunter"),
            ("token\thunter\n".into(), "hunter"),
            ("token = <<-EOT\n  hunter\nEOT\n".into(), "hunter"),
            ("docker run -e TOKEN=hunter image\n".into(), "hunter"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            let clean = strip_credentials(&doc);
            assert!(!clean.contains(secret), "{doc:?} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{doc:?}");
            // The same text inside a JSON body string answers alike.
            let wrapped = format!("{{\"body\":{}}}", serde_json::to_string(&doc).unwrap());
            assert!(
                api_input_credential(wrapped.as_bytes()).is_some(),
                "{wrapped}"
            );
        }
        // References, statuses, YAML booleans and ordinary data run,
        // in a field and inside a JSON body. None of these is a
        // supplied credential, and a date or a status number beside
        // a report doesn't make it one.
        for doc in [
            "- uses: actions/checkout@v4\n  with:\n    token: ${{ secrets.GITHUB_TOKEN }}\n",
            "token: ${{ secrets.GITHUB_TOKEN }}\n",
            "TOKEN: ${TOKEN}\n",
            "token: $TOKEN\n",
            "token: $(TOKEN)\n",
            "token: %TOKEN%\n",
            "token: {{ env.TOKEN }}\n",
            "token: <your-token-here>\n",
            "token: ${TOKEN:-}\n",
            "Token: expired\n",
            "Token: expired 2026-01-01\n",
            "Authorization: failed\n",
            "Authorization: failed with 401\n",
            "Password: required\n",
            "token: False\nsecret: no\npassword: off\ncookie: NO\nsession: Off\n",
            "token: ~\nsecret: null\npassword: true\n",
            "Authorization:\nAccept: application/json\n",
            "token: |\nname: x\n",
            "a:\n  token: |\n  name: x\n",
            "x: &a false\ntoken: *a\n",
            "calling_code: 44\njob_code: 12\ntax_code: 9\ndocument_key: abc\n",
            "feature_key: flag-one\nsecret_names: [FOO, BAR]\nauth_status: ok\n",
            "password_required: true\ncredential_id: abc123\ncountry_code: GB\n",
            "key: build-1\npublic_key: ssh-ed25519 AAAA\n",
            "public_key: ssh-rsa AAAA\nid_rsa.pub: ssh-rsa AAAA\n",
            "a token=example in prose, and a token has a shape.\n",
            "password: correct horse battery staple\n",
            "Token: expired\n  because the login was rotated last week\n",
            "basic checks still run, and bearer token is a noun\n",
            "the configured login is the only one this call may run as\n",
            "Accept: Digest realm=\"example\", algorithm=SHA-256\n",
            "git clone https://github.com/o/r.git\n",
            "curl -s https://example.com/api?x=1\n",
            "description: |\n  A long description\n  with token mentions\n",
            "token: ***\n",
            "note: see https://u:hunter@h.example/ for it\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            let wrapped = format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
            assert_eq!(api_input_credential(wrapped.as_bytes()), None, "{wrapped}");
        }
        // Typed and JSON emptiness follows the same vocabulary, while
        // a raw string field under a credential name still refuses.
        assert_eq!(api_input_credential(b"{\"token\":\"expired\"}"), None);
        assert_eq!(
            api_input_credential(b"{\"token\":\"${{ secrets.X }}\"}"),
            None
        );
        assert_eq!(api_field_credential("token=\"expired\"", true), None);
        assert!(api_field_credential("token=false", false).is_some());
        // Spacing marks before a separator answer like a space.
        for gap in ["%0A", "%00", "%C2%A0", "%E2%80%8B", "%0B", "%0C"] {
            let target = format!("user?token{gap}={fake}");
            assert!(target_credential(&target, "octocat").is_some(), "{target}");
        }
        let zwsp = format!("search token\u{200b}={fake} rest");
        assert!(!strip_credentials(&zwsp).contains(fake), "{zwsp:?}");
    }

    /// Every auth scheme answers in a header, a field and the audit,
    /// and an XML remark can hold a value. Bearer, Basic and Token
    /// were the whole scheme list on the old reader, and the XML
    /// reader stripped comments before asking what stood inside.
    #[test]
    fn every_scheme_and_an_xml_comment_answer_for_what_they_hold() {
        let fake = "FAKE-SYNTH-123456";
        for scheme in [
            "Bearer",
            "Basic",
            "Token",
            "Negotiate",
            "NTLM",
            "HOBA",
            "Kerberos",
            "SPNEGO",
            "ApiKey",
            "DPoP",
            "Hawk",
            "OAuth",
            "Signature",
            "JWT",
        ] {
            for doc in [
                format!("Accept: {scheme} {fake}\n"),
                format!("Accept: {scheme} {fake} extra words\n"),
                format!("{scheme} {fake}\n"),
            ] {
                assert!(
                    api_field_file_credential(doc.as_bytes()).is_some(),
                    "{doc:?}"
                );
                assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
            }
            let header = format!("Accept: {scheme} {fake}");
            assert!(credential_header(&header).is_some(), "{header:?}");
            let search = format!("search issues Accept: {scheme} {fake} rest");
            assert!(!strip_credentials(&search).contains(fake), "{search:?}");
        }
        for doc in [
            format!("Accept: Digest username=\"u\", response=\"{fake}\"\n"),
            format!("Accept: Digest username=u, nonce={fake}, uri=/x\n"),
            format!("Accept: Hawk id=\"x\", mac=\"{fake}\"\n"),
            format!("Accept: Bearer token {fake}\n"),
            format!("Accept: Bearer {fake} extra\n"),
            "Accept: Negotiate hunter\n".into(),
            "Accept: Basic hunter\n".into(),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(credential_header(doc.trim()).is_some(), "{doc:?}");
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
            let clean = strip_credentials(&doc);
            assert_eq!(strip_credentials(&clean), clean, "{doc:?}");
        }
        for doc in [
            "Accept: Bearer $TOKEN\n",
            "Accept: Bearer ${TOKEN}\n",
            "Accept: Digest realm=\"example\", qop=\"auth\", algorithm=SHA-256\n",
            "bearer token is a noun, and basic checks still run\n",
            "negotiate the contract tomorrow, then digest the report\n",
            "signature verification passed for the release\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(strip_credentials(doc), doc, "{doc:?}");
        }
        for doc in [
            format!("<token><!--{fake}--></token>"),
            format!("<token><!-- {fake} --></token>"),
            "<token><!-- hunter --></token>".into(),
            format!("<x><token><?php {fake}?></token></x>"),
            format!("<?xml version=\"1.0\"?><token><!--token: {fake}--></token>"),
            format!("<token><![CDATA[{fake}]]></token>"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                !strip_credentials(&doc).contains(fake),
                "{doc:?} -> {:?}",
                strip_credentials(&doc)
            );
        }
        for doc in [
            "<token><!-- nothing here --></token>",
            "<token><!-- rotated in 2024 --></token>",
            "<token id=\"abc123\"/>",
            "<secret name=\"FOO\"/>",
            "<token>false</token>",
            "<token>${TOKEN}</token>",
            "<x token=\"expired\"/>",
            "<x token=\"$TOKEN\"/>",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
        }
        // GraphQL keeps its syntax reading, with the new key grammar
        // and config lines inside its strings. A comment still travels:
        // that's the deliberate, documented limit the existing test
        // enshrines, and the guides have to name it as one.
        for query in [
            format!("query {{ x(key_string: \"{fake}\") {{ id }} }}"),
            format!("query {{ x(sid: \"{fake}\") {{ id }} }}"),
            format!("mutation {{ x(input: {{body: \"DEBUG=1 TOKEN={fake} curl x\"}}) {{ id }} }}"),
            format!("mutation {{ x(input: {{body: \"\"\"token: |\n  {fake}\n\"\"\"}}) {{ id }} }}"),
            format!("mutation {{ x(input: {{body: \"\\u0074oken: {fake}\"}}) {{ id }} }}"),
        ] {
            assert!(
                api_field_credential(&format!("query={query}"), false).is_some(),
                "{query}"
            );
            assert!(
                api_field_file_credential(query.as_bytes()).is_some(),
                "{query}"
            );
        }
        for query in [
            "query { token: viewer { login } }",
            "query Q($token: String) { x(token: $token) { id } }",
            "query { x(token: \"expired\", secret: null) { id } }",
            "mutation { addComment(input: {body: \"[1] First, we tried the cache.\"}) { id } }",
            "query { viewer { login } } # token: \"FAKE-SYNTH-123456\"",
        ] {
            assert_eq!(
                api_field_credential(&format!("query={query}"), false),
                None,
                "{query}"
            );
            assert_eq!(api_field_file_credential(query.as_bytes()), None, "{query}");
        }
    }

    /// Material fails closed the way modifiers already did, and a
    /// benign word can't be borrowed by a suffix or a negation. The
    /// tails are generated with invented words beside the known ones,
    /// because a test that mirrors a material list can't tell a
    /// construction from the list; every generated compound here ran
    /// on the list-based reader unless its tail happened to be named.
    #[test]
    fn unnamed_material_fails_closed_and_benign_cant_be_borrowed() {
        let fake = "FAKE-SYNTH-123456";
        for word in ["key", "code", "phrase", "seed"] {
            for tail in [
                "string",
                "raw",
                "hex",
                "plaintext",
                "payload",
                "info",
                "hash",
                "frobnicator",
                "xyz",
                "stuff",
                "thing",
                "guts",
                "innards",
                "v2data",
            ] {
                for key in [
                    format!("{word}_{tail}"),
                    format!("{word}{tail}"),
                    format!("{word}-{tail}"),
                    format!("a[{word}_{tail}]"),
                    format!("{word}s_{tail}"),
                ] {
                    assert!(credential_key(&key), "{key}");
                }
            }
        }
        for key in [
            "key_data",
            "key_string",
            "key_raw",
            "key_hex",
            "key_plaintext",
            "key_payload",
            "key_info",
            "key_code",
            "phrase_value",
            "phrase_data",
            "phrase_text",
            "phrase_string",
            "seed_data",
            "seed_string",
            "code_hash",
            "code_raw",
            "nonpublic_key",
            "notpublic_key",
            "privatepublic_key",
            "insecurepublic_key",
            "vaultsort_key",
            "non_public_key",
            "not_public_key",
            "private_public_key",
            "vault_sort_key",
            "a[non_public_key]",
            "sid",
            "sid_value",
            "phpsessid",
            "sessid",
            "mysid",
            "id_rsa",
            "id_ed25519",
            "idrsa",
            "netrc",
            "magic_link",
            "reset_link",
            "magiclink",
            "password_reset_link",
            "presigned_url",
            "signed_download_url",
            "broker_url",
            "smtp_url",
            "webhook_url",
            "invite_url",
            "signing_material",
            "signingmaterial",
            "encryption_material",
            "identity_file",
            "vault_value",
            "cert_der",
            "rsakeyfoo",
            "recoverycodexyz",
            "pincodefoo",
            "userpinfoo",
            "key_value_store_data",
            "seed_value_data",
            "kubeconfig",
            "htpasswd",
            "salt_value",
            "shared_access_signature",
            "auth_status_value",
            "credential_id_value",
            "secret_names_value",
            "promo_code",
            "token_type",
            "deploy_key",
            "gpg_key",
            "ed25519_key",
            "ssh_rsa_data",
        ] {
            assert!(credential_key(key), "{key}");
            let clean = strip_credentials(&format!("search issues {key}={fake} rest"));
            assert!(!clean.contains(fake), "{key} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{key}");
        }
        for key in [
            "key",
            "key_value",
            "key_value_store",
            "keyboard",
            "keycode",
            "key_points",
            "key_features",
            "key_takeaways",
            "code",
            "code_review",
            "codegen",
            "codespaces",
            "code_language",
            "phrase",
            "phrase_book",
            "seed",
            "seed_value",
            "public_key",
            "public_key_data",
            "user_public_key",
            "ssh_public_key",
            "mypublic_key",
            "sort_key",
            "status_code",
            "httpstatus_code",
            "calling_code",
            "phone_code",
            "job_code",
            "tax_code",
            "billing_code",
            "department_code",
            "document_key",
            "cluster_key",
            "feature_key",
            "flag_key",
            "translation_key",
            "secret_names",
            "token_names",
            "auth_status",
            "auth_enabled",
            "password_required",
            "credential_id",
            "apikey_name",
            "tokens_count",
            "sideline",
            "sidebar",
            "consider",
            "resident",
            "inside",
            "design",
            "signal",
            "signed",
            "spindle",
            "patch",
            "path",
            "credit",
            "sacred",
            "compass",
            "salty",
            "saltwater",
            "universal",
            "ssh-ed25519",
            "ssh-rsa",
            "id_rsa.pub",
            "homepage_url",
            "download_url",
            "callback_url",
            "redirect_url",
            "permalink",
            "symlink",
            "hash_key",
            "config_key",
            "file_key",
        ] {
            assert!(!credential_key(key), "{key}");
        }
        // The env sweep takes Go and its kin whole, with ordinary
        // neighbours staying. Go was five enumerated names on the old
        // reader, so the family cases fail there by construction.
        for name in [
            "AWKPATH",
            "AWKLIBPATH",
            "GOPROXY",
            "GOROOT",
            "GOPATH",
            "GOMODCACHE",
            "GOCACHE",
            "GOENV",
            "GOTOOLCHAIN",
            "GONOSUMDB",
            "GO_PRIVATE",
            "CGO_ENABLED",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "NIX_PATH",
            "NIXPKGS_CONFIG",
            "STACK_ROOT",
            "CABAL_DIR",
            "CRYSTAL_PATH",
            "GCONV_PATH",
            "GTK_PATH",
            "SHELL",
            "BASH_FUNC_x",
            "CA_FILE",
            "CACERT",
            "TRUSTSTORE",
            "CERT_FILE",
            "MY_CA_FILE",
            "FOO_TRUST_STORE",
            "FOO_KEYSTORE",
            "GITHUB_SID",
            "GH_SID",
            "FOO_PATH",
            "C_PATH",
            "FPATH",
            "ACME_FROB_PATH",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "PATH",
            "MANPATH",
            "DATA_PATH",
            "MY_OUTPUT_PATH",
            "TEST_DATA_PATH",
            "CONFIG_PATH",
            "GOLD",
            "GORILLA",
            "GOOD",
            "HOME",
            "EDITOR",
            "CROSSLINE_DIR",
            "NPM_TOKEN",
            "SSH_AUTH_SOCK",
            "GH_CONFIG_DIR",
            "CA_STATE",
            "FAKE_GH_SIGSTATUS",
            "GH_PATH",
            "GH_SIGMASK",
            "REPORT_PATH",
            "RUST_LOG",
        ] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }

    /// A workflow permission, a curl reference and ordinary names
    /// run, while the same names carrying a value still refuse. The
    /// neighbours matter more than the named cases here: every
    /// permission word and quoting, every reference spelling code
    /// writes, and rates and English words beside the stems.
    #[test]
    fn ordinary_workflows_and_references_run() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        let workflow = "name: deploy\npermissions:\n  contents: read\n  id-token: write\n  packages: write\n  security-events: write\njobs:\n  d:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n        with:\n          token: ${{ secrets.GITHUB_TOKEN }}\n";
        for doc in [
            workflow.to_string(),
            "id-token: write\n".into(),
            "id-token: read\n".into(),
            "id-token: none\n".into(),
            "id-token: \"write\"\n".into(),
            "id-token: 'none'\n".into(),
            "permissions: {contents: read, id-token: write}\n".into(),
            "permissions:\n  id-token: write # for OIDC\n  contents: read\n".into(),
            "id-token: write, contents: read\n".into(),
            "attestations: write\nid-token: write\n".into(),
            "curl -H \"Authorization: Bearer $TOKEN\" https://api.example.com\n".into(),
            "curl -H 'Authorization: Bearer $TOKEN' https://api.example.com\n".into(),
            "curl -H \"Authorization: Bearer ${TOKEN}\" https://api.example.com\n".into(),
            "curl --header \"Authorization: Bearer ${{ secrets.GITHUB_TOKEN }}\" https://api.example.com\n".into(),
            "Authorization: Bearer $TOKEN\n".into(),
            "Authorization: Bearer ${TOKEN:-}\n".into(),
            "Authorization: Basic $CREDENTIALS\n".into(),
            "Authorization: Token {{ env.TOKEN }}\n".into(),
            "headers = {\"Authorization\": f\"Bearer {token}\"}\n".into(),
            "Authorization: `Bearer ${token}`\n".into(),
            "Authorization: \"Bearer $TOKEN\"\n".into(),
            "Authorization: Bearer [REDACTED]\n".into(),
            "Authorization: failed with 401\n".into(),
            "Token: expired 2026-01-01 # rotated last week\n".into(),
            "token: \"\" # see https://docs.example.com/auth/rotation\n".into(),
            "token: $TOKEN # GITHUB_TOKEN in CI, v1.2.3\n".into(),
            "token: expired // the runbook covers it\n".into(),
            "token: expired <!-- rotated in 2024 -->\n".into(),
            "token: expired\n  and the sentence continues here\n".into(),
            "token: expired # fixed in https://github.com/o/r/issues/123#issuecomment-456\n".into(),
            "{token: expired, sha: abc123456, name: x}\n".into(),
            "Designer: @octocat\n".into(),
            "designer: alice\nsignage: updated\ndesignated: alice\n".into(),
            "sessions_per_day: 12\ntokens_per_minute: 30\nsession_rate: 2\n".into(),
            "keyframe: 24\nkeyframes: 12\nkeyframe_rate: 24\n".into(),
            "oauth_provider: github\ncookie_recipe: chocolate-chip\nsubsidy: 5000\n".into(),
            "patchwork: enabled\npinball: high-score\nresidue: cleaned\npatient: waiting\n".into(),
            "token:\n  $TOKEN\n".into(),
            "token:\n  ${{ secrets.GITHUB_TOKEN }}\n".into(),
            "token: |\n  ${{ secrets.GITHUB_TOKEN }}\n".into(),
            "token: <your-token>\ntoken: <GITHUB_TOKEN>\npassword: <hunter>\n".into(),
            "token: ${TOKEN:?token is required}\n".into(),
            "token: {{ env.TOKEN }}\ntoken: ${{ steps.build-1.outputs.token }}\n".into(),
            "curl -s -H \"Accept: application/vnd.github+json\" -H \"Authorization: Bearer $GH_TOKEN\" https://api.github.com/user\n".into(),
            "identity_provider_name: okta\naccess_log_path: /var/log/x\nprivate_repo_count: 3\n".into(),
            "api_docs_url: https://example.com/docs\nclient_version_number: 3\n".into(),
            "public_key_material: ssh-ed25519 AAAA\n".into(),
            "url: https://api.github.com:443/repos/o/r\n".into(),
            "identity_hold: 1\nidentity_canary_parent: bash\n".into(),
            "token:\n  - $TOKEN\n".into(),
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(
                api_input_credential(wrapped(&doc).as_bytes()),
                None,
                "{doc:?}"
            );
        }
        assert_eq!(api_input_credential(workflow.as_bytes()), None);
        assert_eq!(
            api_input_credential(
                b"{\"permissions\":{\"id-token\":\"write\",\"contents\":\"read\"}}"
            ),
            None
        );
        assert_eq!(api_field_credential("id-token=write", false), None);
        assert_eq!(api_field_credential("a[id-token]=none", false), None);
        assert_eq!(strip_credentials("id-token: write"), "id-token: write");
        // The permission's value decides, on every route.
        for doc in [
            format!("id-token: {fake}\n"),
            format!("id-token: write # {fake}\n"),
            format!("id-token: write,{fake}\n"),
            format!("id_token: write\nid_token: {fake}\n"),
            format!("Authorization: Bearer $TOKEN # {fake}\n"),
            format!("curl -H \"Authorization: Bearer {fake}\" https://api.example.com\n"),
            format!("Authorization: Bearer ${{TOKEN}}{fake}\n"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(
                api_input_credential(wrapped(&doc).as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        assert!(api_field_credential(&format!("id-token={fake}"), false).is_some());
        assert!(api_field_credential("id_token=write", false).is_some());
        assert!(api_input_credential(format!("{{\"id-token\":\"{fake}\"}}").as_bytes()).is_some());
    }

    /// Mapping furniture is structure rather than characters, and a
    /// variable default answers for the credential argument it
    /// feeds. Ordinary documents — aliases, directives, fragments,
    /// input objects, benign defaults in either order — keep
    /// running beside the refusals.
    #[test]
    fn graphql_grammar_and_variable_defaults_answer() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        for doc in [
            format!("{{name: x, email: a@b.com, token: {fake}}}"),
            format!("{{name: x, token: {fake}, labels: {{a: b}}}}"),
            "{name: x, token: hunter, labels: {a: b}}".to_string(),
            format!("{{name: $x, token: {fake}}}"),
            format!("{{name: x, token: {fake}, note: hi...}}"),
            format!("{{token: {fake}, x: (y)}}"),
            format!("{{name: x, token: {fake}, tags: [a, b]}}"),
            format!("{{token: {fake}, nested: {{deep: {{labels: {{a: b}}}}}}}}"),
            format!("{{a: x @y, token: {fake}}}"),
            format!("{{ TOKEN={fake}; }}"),
            format!("{{TOKEN={fake}; curl x;}}"),
            "{name: x, token: hunter}".into(),
            "{token: hunter}".into(),
            format!("query: {{token: {fake}}}"),
            // Quoted keys are never GraphQL, wherever an ellipsis
            // stands: it isn't a spread in a mapping.
            format!("{{\"a\": ..., \"token\":\"{fake}\"}}"),
            format!("{{\"token\":\"{fake}\", \"a\": ...}}"),
            format!("{{\"a\": ... , \"b\": 1, \"token\": \"{fake}\"}}"),
            format!("{{'a': ..., 'token': '{fake}'}}"),
            format!("{{\"a\": {{...}}, \"token\":\"{fake}\"}}"),
            format!("{{a: ..., token: {fake}}}"),
            format!("{{... , token: {fake}}}"),
            format!("{{\"viewer\": {{\"login\": \"x\"}}, \"token\":\"{fake}\"}}"),
            format!("mutation: {{token: {fake}}}"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                api_input_credential(wrapped(&doc).as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(
                api_field_credential(&format!("data={doc}"), false).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        // The grammar itself rejects quoted keys and a mapping's
        // ellipsis, whatever the JSON shape makes of them.
        for doc in [
            "{\"a\": ..., \"token\":\"x\"}",
            "{'a': 1}",
            "{a: ..., token: x}",
            "{... , token: x}",
            "{\"viewer\": {\"login\": \"x\"}}",
        ] {
            let mut i = 0;
            assert!(gql_selection_set(doc, &mut i, 0).is_none(), "{doc:?}");
            assert!(!looks_like_graphql(doc), "{doc:?}");
        }
        for doc in [
            "{ viewer { login } }",
            "{ viewer login }",
            "{ token: viewer { login } }",
            "{ user(login: \"octocat\") { id } }",
            "{ search(query: \"repo:o/r\", type: ISSUE, first: 10) { nodes { id } } }",
            "{ viewer @include(if: true) { login } }",
            "{ ...F }",
            "{ ... on User { login } }",
            "{ x(input: {name: \"a@b.com\", labels: [{a: 1}], flag: true}) { id } }",
            "# a comment\n{ viewer { login } }",
            "{name: x, labels: {a: b}, email: a@b.com}",
            "{contents: read, id-token: write, packages: write}",
            "{ a: viewer { id } b: viewer { id } }",
            "query Q($first: Int = 25, $q: String = \"is:issue\", $o: Order = {field: CREATED_AT, direction: DESC}) { search(query: $q, first: $first) { nodes { id } } }",
            "query Q($q: String!) { search(query: $q) { nodes { id } } }",
            "query { token: viewer { login } }",
            "query Q($x: String = \"hello\") { y(body: $x) { id } }",
            "query Q($x: String = \"expired\") { y(token: $x) { id } }",
            "query Q($x: String) { y(token: $x) { id } }",
            "query Q($x: Int = 10, $s: String = \"notes\") { y(first: $x, body: $s) { id } }",
            "query A($x: String = \"hello\") { y(body: $x) { id } } query B($x: String) { y(token: $x) { id } }",
            "query Q($x: [String!] = []) { y(token: $x) { id } }",
            "fragment F on T { viewer { login } }",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(
                api_input_credential(wrapped(doc).as_bytes()),
                None,
                "{doc:?}"
            );
        }
        for query in [
            format!("query Q($x: String = \"{fake}\") {{ y(token: $x) {{ id }} }}"),
            "query Q($x: String = \"hunter\") { y(token: $x) { id } }".to_string(),
            format!("query Q($a: String = \"{fake}\", $b: Int = 1) {{ y(token: $a) {{ id }} }}"),
            format!("query Q($b: Int = 1, $a: String = \"{fake}\") {{ y(token: $a) {{ id }} }}"),
            format!("mutation M($x: String = \"{fake}\") {{ y(input: {{token: $x}}) {{ id }} }}"),
            format!("query Q($x: String = \"{fake}\") {{ y(token: [$x]) {{ id }} }}"),
            format!("query Q($x: String = \"{fake}\") {{ y(token: {{value: $x}}) {{ id }} }}"),
            format!("query Q($x: String = \"{fake}\") {{ y @dir(token: $x) {{ id }} }}"),
            format!("query Q($x: [String] = [\"{fake}\"]) {{ y(token: $x) {{ id }} }}"),
            format!("query Q($x: Input = {{value: \"{fake}\"}}) {{ y(token: $x) {{ id }} }}"),
            "query Q($x: Int = 123456) { y(signing_hex: $x) { id } }".to_string(),
            format!("query Q($x: String = \"{fake}\") {{ ...F }} fragment F on T {{ y(token: $x) {{ id }} }}"),
            format!("query Q($x: String! = \"\"\"{fake}\"\"\") {{ y(secret: $x) {{ id }} }}"),
        ] {
            assert!(
                api_field_credential(&format!("query={query}"), false).is_some(),
                "{query}"
            );
            assert!(api_field_file_credential(query.as_bytes()).is_some(), "{query}");
            let input = format!("{{\"query\":{}}}", serde_json::to_string(&query).unwrap());
            assert!(api_input_credential(input.as_bytes()).is_some(), "{query}");
            let clean = strip_credentials(&format!("search issues {query}"));
            assert!(!clean.contains(fake), "{query} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{query}");
        }
    }

    /// A shaped word beside a credential key counts wherever it
    /// stands: a trailing comment in any marker, what follows a
    /// separator that introduces no assignment, an indented
    /// continuation, and a scheme whose pairs or marker come in
    /// any order. The audit answers with the call, because a
    /// refusal that leaves the value at rest isn't one.
    #[test]
    fn a_shaped_word_beside_a_credential_counts_wherever_it_stands() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        let mut docs = Vec::new();
        for opening in [
            "\"\"",
            "''",
            "[]",
            "{}",
            "expired",
            "false",
            "null",
            "~",
            "$TOKEN",
            "${TOKEN}",
            "${{ secrets.GITHUB_TOKEN }}",
            "<hunter>",
            "\"expired\"",
            "***",
        ] {
            for marker in ["#", "//", "/*", "<!--", "--", "%", ";"] {
                docs.push(format!("token: {opening} {marker} {fake}\n"));
            }
            docs.push(format!("token: {opening}\n  {fake}\n"));
            docs.push(format!("token: {opening}\n  and then\n  {fake}\n"));
        }
        docs.extend([
            format!("token: \"\" /* {fake} */\n"),
            format!("token: \"\" <!-- {fake} -->\n"),
            format!("Authorization: failed # {fake}\n"),
            format!("token: # {fake}\n"),
            format!("token: | # {fake}\nname: x\n"),
            format!("x: &a expired\ntoken: *a # {fake}\n"),
            format!("x: &a expired\ntoken: *a\n  {fake}\n"),
            format!("token: expired\n  # {fake}\n"),
            format!("? token\n: {fake}\n"),
            format!("Accept: Bearer [REDACTED] extra {fake}\n"),
            format!("Accept: Bearer expired extra {fake}\n"),
            format!("Bearer [REDACTED] extra {fake}\n"),
            format!("Accept: Bearer $TOKEN # {fake}\n"),
            format!("Accept: Digest realm=\"r\", {fake}\n"),
            format!("Accept: Digest realm=\"r\" # {fake}\n"),
            format!("token=<{fake}>\n"),
            format!("token: <{fake}>\n"),
            format!("token: ${{TOKEN:?{fake}}}\n"),
            format!("token: ${{TOKEN?{fake}}}\n"),
            format!("token: {{{{ {fake} }}}}\n"),
            format!("token: ${{{{ {fake} }}}}\n"),
            format!("token: ${{{{ secrets.{fake} }}}}\n"),
            "token: {{ FAKE123456 }}\n".to_string(),
            format!("TOKEN=\"\n\"{fake}\n"),
            format!("TOKEN='\n'{fake}\n"),
            format!("TOKEN=\"\"\"\n\"\"\"{fake}\n"),
            format!("TOKEN=\"\n\n\"{fake}\n"),
            format!("TOKEN=\"\n\" TOKEN2={fake}\n"),
            "TOKEN=\"\n\"hunter\n".to_string(),
            format!("TOKEN=\"\n\" # {fake}\n"),
            format!("token: expired ({fake})\n"),
            format!("token: \"\"//{fake}\n"),
            format!("Accept: Digest charset=UTF-8, realm=\"r\", response=\"{fake}\"\n"),
            format!("SigningHex: {fake}\n"),
        ]);
        for doc in &docs {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(
                api_input_credential(wrapped(doc).as_bytes()).is_some(),
                "{doc:?}"
            );
            let clean = strip_credentials(&format!("search issues {doc}"));
            assert!(!clean.contains(fake), "{doc:?} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{doc:?}");
        }
        // Raw bodies and endpoints ask the strict question, with
        // commas and their kin introducing no assignment.
        for doc in [
            format!("token: \"\" # {fake}\n"),
            format!("token: expired\n  {fake}\n"),
            format!("token=<{fake}>\n"),
        ] {
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
        }
        for target in [
            format!("user?token=expired,{fake}"),
            format!("user?token=\"\",{fake}"),
            format!("user?token=$TOKEN,{fake}"),
            format!("user?token=expired;{fake}"),
            format!("user?token=expired|{fake}"),
            format!("user?token=\"\"&&{fake}"),
            "user?token=expired,hunter".to_string(),
            format!("user?token=<{fake}>"),
            format!("user?token=${{TOKEN:?{fake}}}"),
            format!("user?token={{{{ {fake} }}}}"),
        ] {
            assert!(target_credential(&target, "octocat").is_some(), "{target}");
            assert!(!strip_credentials(&target).contains(fake), "{target}");
        }
        for target in [
            "user?token=expired&sort=name",
            "user?token=&x=1",
            "user?token=expired,sort=name",
        ] {
            assert_eq!(target_credential(target, "octocat"), None, "{target}");
        }
        // Digest pairs in any order, through a header as readily as
        // a field, with a challenge keeping its description.
        for header in [
            format!("Accept: Digest realm=\"r\", qop=auth, response=\"{fake}\""),
            format!("Accept: Digest algorithm=MD5, response=\"{fake}\""),
            format!("Accept: Digest realm=\"r\"; response=\"{fake}\""),
            format!("Accept: Digest username=\"u\", realm=\"r\", response=\"{fake}\""),
            format!("Accept: Hawk ts=\"1\", id=\"x\", mac=\"{fake}\""),
            format!("Accept: Signature algorithm=\"hs2019\",signature=\"{fake}\""),
            format!("Accept: x Bearer {fake}"),
            format!("Accept: auth Bearer {fake}"),
            format!("Accept: (Bearer {fake})"),
            format!("Accept: Bearer [REDACTED] extra {fake}"),
            format!("X-Custom: token=\"\" # {fake}"),
            format!("X-Custom: token=<{fake}>"),
            "X-Custom: _method=DELETE".into(),
            "X-Custom: _method=\"\"DELETE".into(),
        ] {
            assert!(credential_header(&header).is_some(), "{header:?}");
            assert!(
                api_field_file_credential(format!("{header}\n").as_bytes()).is_some(),
                "{header:?}"
            );
            assert!(!strip_credentials(&header).contains(fake), "{header:?}");
        }
        for header in [
            "Accept: Digest realm=\"example\", qop=auth, algorithm=SHA-256",
            "Accept: Bearer $TOKEN",
            "Accept: application/json",
        ] {
            assert_eq!(credential_header(header), None, "{header:?}");
        }
        // JSON spellings of the placeholder and reference cases.
        for body in [
            format!("{{\"token\":\"<{fake}>\"}}"),
            format!("{{\"token\":\"${{TOKEN:?{fake}}}\"}}"),
            format!("{{\"token\":\"{{{{ {fake} }}}}\" }}"),
        ] {
            assert!(api_input_credential(body.as_bytes()).is_some(), "{body}");
        }
        assert_eq!(api_input_credential(b"{\"token\":\"<your-token>\"}"), None);
        assert_eq!(
            api_input_credential(b"{\"Authorization\":\"Bearer $TOKEN\"}"),
            None
        );
        // A closing quote with ordinary work behind it runs.
        assert_eq!(
            api_field_file_credential(b"token = \"\"\"\n\"\"\"\nname = \"x\"\n"),
            None
        );
        assert_eq!(
            api_field_file_credential(b"TOKEN=\"\n\" # rotated last week\n"),
            None
        );
    }

    /// The owners fail closed the way the compounds already did, so
    /// an invented tail needs no entry of its own, and the benign
    /// side reads whole rather than sheltering material behind a
    /// familiar first word.
    #[test]
    fn key_owners_take_invented_tails() {
        let fake = "FAKE-SYNTH-123456";
        let mut refuse: Vec<String> = Vec::new();
        for owner in [
            "signing",
            "vault",
            "identity",
            "crypto",
            "cert",
            "certificate",
            "cipher",
            "encrypted",
            "encryption",
            "decryption",
            "recovery",
            "private",
            "sensitive",
            "confidential",
            "sealed",
            "access",
            "refresh",
            "master",
            "root",
            "ssh",
            "login",
            "wallet",
            "entropy",
            "symmetric",
            "capability",
            "api",
            "client",
        ] {
            for tail in ["hex", "zqx", "data", "value", "words", "frobnicator"] {
                refuse.push(format!("{owner}_{tail}"));
                refuse.push(format!("{owner}{tail}"));
                refuse.push(format!("{owner}_name_{tail}"));
            }
        }
        refuse.extend(
            [
                "signing_hex",
                "vault_hex",
                "capability_url",
                "capability_link",
                "share_link",
                "sharing_link",
                "guest_link",
                "temporary_url",
                "expiring_link",
                "recovery_words",
                "magiclinkfoo",
                "brokerurlfoo",
                "resetlinkfoo",
                "capabilityurlzqx",
                "share_link_value",
                "encrypted_public_key",
                "sensitive_public_key",
                "confidential_sort_key",
                "sealed_public_key",
                "vault_public_key",
                "crypto_sort_key",
                "sort_key_data",
                "hash_key_material",
                "file_key_data",
                "config_key_data",
                "cache_key_data",
                "qr_code_data",
                "status_code_hash",
                "sortkeydata",
                "hashkeymaterial",
                "aes_hex",
                "aes_data",
                "chacha_data",
                "secp256k1_data",
                "curve25519_data",
                "nistp256_data",
                "ec_data",
                "dh_hex",
                "sharedaccess_zqx",
                "x_signing_hex",
                "github_signing_hex",
                "signing123",
                "shareurlfoo",
                "sensitive_cache_key",
            ]
            .iter()
            .map(|s| s.to_string()),
        );
        for key in &refuse {
            assert!(credential_key(key), "{key}");
            let clean = strip_credentials(&format!("search issues {key}={fake} rest"));
            assert!(!clean.contains(fake), "{key} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{key}");
        }
        for key in [
            "signing_hex",
            "capability_url",
            "recovery_words",
            "magiclinkfoo",
        ] {
            assert!(
                api_field_file_credential(format!("{key}: {fake}\n").as_bytes()).is_some(),
                "{key}"
            );
            assert!(
                api_field_credential(&format!("{key}={fake}"), false).is_some(),
                "{key}"
            );
        }
        assert!(credential_header(&format!("X-Signing-Hex: {fake}")).is_some());
        assert!(credential_header(&format!("X-Capability-Url: {fake}")).is_some());
        assert!(api_field_file_credential(
            format!("query {{ x(signing_hex: \"{fake}\") {{ y }} }}\n").as_bytes()
        )
        .is_some());
        for key in [
            "code_signing",
            "signing_bonus",
            "identity_provider",
            "identity_provider_url",
            "vault_name",
            "vault_url",
            "vault_server_name",
            "certificate_status",
            "certificate_authority",
            "cert_chain",
            "certified",
            "uncertain",
            "concert_hall",
            "cryptocurrency",
            "encryption_enabled",
            "encryption_at_rest",
            "recovery_email",
            "recovery_mode",
            "private_repo",
            "private_repository",
            "private_visibility",
            "sensitive_flag",
            "sealed_envelope",
            "access_control_list",
            "accessibility",
            "accessory",
            "refresh_rate",
            "refresh_interval_seconds",
            "master_branch",
            "root_cause_analysis",
            "root_path",
            "ssh_url",
            "ssh_host_name",
            "ssh_public_key",
            "client_public_key",
            "login_page",
            "login_attempts",
            "wallet_address",
            "entropy_source",
            "symmetric_difference",
            "capability_matrix",
            "api_base_url",
            "api_version",
            "client_id",
            "client_app_name",
            "public_key_data",
            "status_code_value",
            "sort_key_name",
            "hash_key_type",
            "config_key_name",
            "homepage_url",
            "download_url",
            "callback_url",
            "permalink",
            "rapid",
            "uprooted",
            "designer",
            "signage",
            "keyframe",
            "keyframe_rate",
            "sessions_per_day",
            "oauth_provider",
        ] {
            assert!(!credential_key(key), "{key}");
        }
        // The environment sweep's shapes, in either number and
        // glued as readily as separated.
        for name in [
            "FOO_PATHS",
            "MODULE_PATHS",
            "PLUGIN_PATHS",
            "FOO_HOOK",
            "FOO_LIB",
            "FOO_MODULES",
            "PLUGIN_DIRS",
            "TOOLCHAIN_HOME",
            "MY_CA_PEM",
            "CA_PEM",
            "CERT_PEM",
            "CABUNDLE",
            "CACERTS",
            "CERTBUNDLE",
            "TRUSTANCHOR",
            "MYCAPEM",
            "CA_ANCHOR",
            "TRUST_ANCHOR",
            "GOAUTH",
            "GOTELEMETRY",
            "GOAMD64",
            "GOTRACEBACK",
            "GOMEMLIMIT",
            "GITHUB_SIGNING_HEX",
            "GH_CAPABILITY_URL",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "DATA_PATHS",
            "MY_OUTPUT_PATHS",
            "TEST_DATA_PATH",
            "GOLD",
            "GORILLA",
            "GOAL",
            "CA_STATE",
            "EDUCATION",
            "CERTAIN",
            "GH_PATH",
            "HOME",
            "PROJECT_HOME",
        ] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }

    /// Comment punctuation hasn't introduced a field, in any
    /// marker, and no bound cuts a long comment short. The
    /// neighbours are the point: a real field behind the same
    /// comma outside a comment keeps its bargain, a block comment
    /// that closes gives the field behind it back, and a query or
    /// a scheme only counts the fields those places actually hold.
    #[test]
    fn a_comma_in_a_comment_invents_no_field() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        let mut refuse = Vec::new();
        for (marker, closer) in [
            ("#", ""),
            ("//", ""),
            ("--", ""),
            ("%", ""),
            (";", ""),
            ("/*", " */"),
            ("<!--", " -->"),
            ("(*", " *)"),
        ] {
            for base in [
                "token: expired",
                "token: \"\"",
                "token: $TOKEN",
                "token: false",
                "id-token: write",
                "Accept: Bearer $TOKEN",
                "Accept: Bearer [REDACTED]",
            ] {
                refuse.push(format!("{base} {marker} rotated, old: {fake}{closer}\n"));
                refuse.push(format!("{base} {marker} rotated; old={fake}{closer}\n"));
                refuse.push(format!("{base} {marker} note: {fake}{closer}\n"));
            }
            refuse.push(format!("token: expired\n  {marker} note: {fake}{closer}\n"));
            refuse.push(format!(
                "token: expired\n  {marker} old, x: {fake}{closer}\n"
            ));
            refuse.push(format!(
                "id-token: write\n  {marker} old; x={fake}{closer}\n"
            ));
        }
        refuse.extend([
            format!("token: expired # rotated, old: {fake}\n"),
            format!("token: \"\" # TODO, value: {fake}\n"),
            format!("Authorization: failed # retry, token: {fake}\n"),
            format!("Bearer [REDACTED], x: {fake}\n"),
            format!("Accept: Bearer [REDACTED], other: {fake}\n"),
            format!("Accept: Bearer $TOKEN, sha: {fake}\n"),
            format!("token: ${{TOKEN:?required, x: {fake}}}\n"),
            format!("token: ${{TOKEN:?required; x: {fake}}}\n"),
            format!("token: ${{TOKEN:?required # x: {fake}}}\n"),
            format!("token: ${{TOKEN:?{fake}}}\n"),
            format!("TOKEN=\"\n\" # old, x: {fake}\n"),
            // No bound on the line, in either shaped reading or the
            // audit: spaces, words, and a plain sentence all run
            // well past the old 2,048 bytes, and an indented block
            // past the scrubber's old 8,192.
            format!("token: \"\" # {}{fake}\n", "word ".repeat(600)),
            format!("token: \"\" # {}{fake}\n", " ".repeat(2_500)),
            format!("token: expired # {}, old: {fake}\n", "word ".repeat(600)),
            format!("token: hunter {}{fake}\n", "word ".repeat(600)),
            format!(
                "token: expired\n{}  {fake}\n",
                "  still a sentence here\n".repeat(500)
            ),
            format!(
                "token: expired\n{}  // note: {fake}\n",
                "  still a sentence here\n".repeat(500)
            ),
        ]);
        for doc in &refuse {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:.120?}"
            );
            assert!(
                api_input_credential(wrapped(doc).as_bytes()).is_some(),
                "{doc:.120?}"
            );
            let clean = strip_credentials(&format!("search issues {doc}"));
            assert!(!clean.contains(fake), "{doc:.120?} -> {clean:.160?}");
            assert_eq!(strip_credentials(&clean), clean, "{doc:.120?}");
        }
        // The endpoint and the header, where a colon names no field.
        for value in [
            format!("user?token=expired,x:{fake}"),
            format!("user?token=expired,%20x:%20{fake}"),
            format!("user?token=expired;other:{fake}"),
            format!("user?token=\"\"%20%23%20old,%20x:%20{fake}"),
        ] {
            assert!(target_credential(&value, "octocat").is_some(), "{value}");
            assert!(!strip_credentials(&value).contains(fake), "{value}");
        }
        assert!(credential_header(&format!("Accept: Bearer [REDACTED], x: {fake}")).is_some());
        assert!(credential_header(&format!("Accept: Bearer $TOKEN # old, x: {fake}")).is_some());
        // The strict bound counts from the first byte that isn't
        // spacing, so spaces before a value don't spend it and a
        // shaped word far behind an empty opening is the named
        // strict limit, in an endpoint only.
        assert!(target_credential(
            &format!("user?token={}{fake}", " ".repeat(1_100)),
            "octocat"
        )
        .is_some());
        assert_eq!(
            target_credential(
                &format!("user?token=\"\"{}{fake}", " ".repeat(1_100)),
                "octocat"
            ),
            None
        );
        assert!(target_credential(&format!("user?token=\"\" {fake}"), "octocat").is_some());
        // The stated bargain, outside a comment in every shape that
        // really introduces the next field.
        for doc in [
            "{token: expired, sha: abc123456, name: x}\n".to_string(),
            "token: expired, sha: abc123456\n".into(),
            format!("token: expired, other: {fake}\n"),
            "token: expired /* note */, sha: abc123456\n".into(),
            "token: expired <!-- note -->, sha: abc123456\n".into(),
            "token=expired&sha=abc123456\n".into(),
            "token=expired;sha=abc123456\n".into(),
            "token=expired,sha=abc123456\n".into(),
            "permissions: {contents: read, id-token: write, packages: write}\n".into(),
            "id-token: write, contents: read\n".into(),
            "token: expired # rotated by the team, last week\n".into(),
            "token: expired\n  note: abc123456\n".into(),
            "token: ${TOKEN:?token is required, please set it}\n".into(),
            "curl -H \"Authorization: Bearer $TOKEN\" https://api.github.com/repos/o/r?per_page=100&page=2\n".into(),
            "Accept: Bearer $TOKEN; charset=utf-8\n".into(),
            "token: \"\" # see https://docs.example.com/auth/rotation\n".into(),
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }
        assert_eq!(
            api_input_credential(b"{\"token\":\"expired\",\"sha\":\"abc123456\"}"),
            None
        );
        assert_eq!(
            target_credential("user?token=expired&sha=abc123456", "octocat"),
            None
        );
        assert_eq!(
            target_credential("user?token=expired,sha=abc123456", "octocat"),
            None
        );
        assert_eq!(
            strip_credentials("search token: expired, sha: abc123456"),
            "search token: expired, sha: abc123456"
        );
    }

    /// The join the shape and credential slices couldn't see
    /// apart: a quoted reference flow now meets the config reading,
    /// and a real field after the token ends its segment without
    /// ending the line's comment question.
    #[test]
    fn a_flow_mapping_answers_for_its_trailing_comment() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        for doc in [
            "env: {TOKEN: \"$TOKEN\", CI: \"true\"}\n",
            "env: {TOKEN: \"$TOKEN\", CI: \"true\"} # the CI job, rotated last week\n",
            "with: {token: \"${{ secrets.GITHUB_TOKEN }}\", fetch-depth: 0} # checkout v4.2.1\n",
            "env: {TOKEN: \"$TOKEN\", CI: \"true\"} # see https://docs.example.com/auth/rotation\n",
            "token: expired, sha: abc123456 # rotated last week\n",
            "env: {TOKEN: \"$TOKEN\", CI: \"true\"} /* rotated\nlast week by the team */\n",
            "token: expired /* rotated\nlast week */, sha: abc123456\n",
            "basic checks /* still\nprose here */\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(
                api_input_credential(wrapped(doc).as_bytes()),
                None,
                "{doc:?}"
            );
        }
        for doc in [
            format!("env: {{TOKEN: \"$TOKEN\", CI: \"true\"}} # old, x: {fake}\n"),
            format!("env: {{TOKEN: \"$TOKEN\", CI: \"true\"}} # {fake}\n"),
            format!(
                "with: {{token: \"${{{{ secrets.GITHUB_TOKEN }}}}\", fetch-depth: 0}} # old, x: {fake}\n"
            ),
            format!("permissions: {{id-token: write, contents: read}} # old, x: {fake}\n"),
            format!("token: expired, sha: abc123456 # {fake}\n"),
            format!("Accept: Bearer $TOKEN; charset=utf-8 # old, x: {fake}\n"),
            format!("env: {{TOKEN: \"$TOKEN\", CI: \"true\"}} /* old, x: {fake} */\n"),
            format!("env: {{TOKEN: \"$TOKEN\", CI: \"true\"}} <!-- old, x: {fake} -->\n"),
            format!(
                "env: {{TOKEN: \"$TOKEN\", CI: \"true\"}} # {}{fake}\n",
                "word ".repeat(500)
            ),
            // A block comment that closes lines later holds no
            // fields in any line of it, whoever left it open.
            format!("env: {{TOKEN: \"$TOKEN\", CI: \"true\"}} /* old\nx: {fake} */\n"),
            format!("token: expired <!-- old\nx: {fake} -->\n"),
            format!("token: expired\n/* old\nx: {fake} */\n"),
            format!("Accept: Bearer $TOKEN /* old\nx: {fake} */\n"),
            format!("env: {{TOKEN: \"$TOKEN\", CI: \"true\"}} /* old\nx: {fake}\n"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:.120?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:.120?}");
            assert!(
                api_input_credential(wrapped(&doc).as_bytes()).is_some(),
                "{doc:.120?}"
            );
            let clean = strip_credentials(&format!("search issues {doc}"));
            assert!(!clean.contains(fake), "{doc:.120?} -> {clean:.160?}");
        }
        // A shaped word under its own later name outside a comment
        // keeps the stated bargain, and a named field on a later
        // line ends the pending key's wait before its comment.
        assert_eq!(
            api_field_file_credential(b"env: {TOKEN: \"$TOKEN\", SHA: \"abc123456\"}\n"),
            None
        );
        assert_eq!(
            api_field_file_credential(
                format!("token: expired\nname: build /* old\nx: {fake} */\n").as_bytes()
            ),
            None
        );
    }

    /// The joins between lines, components and numbers: a JSON
    /// permission reads its whole string, an unclosed quote stays
    /// open whatever it opened with, a company prefix glued to an
    /// owner doesn't lose the tail in the next component, and the
    /// environment sweep knows its plurals.
    #[test]
    fn readers_dont_stop_at_the_first_line_or_component() {
        let fake = "FAKE-SYNTH-123456";
        // A complete JSON string, in every spelling a newline or a
        // comment can hide in it, beside the ordinary permissions.
        for value in [
            format!("write\n{fake}"),
            format!("write\n  {fake}"),
            format!("write\r{fake}"),
            format!("write\r\n  # {fake}"),
            format!("write\n# {fake}"),
            format!("write # old, x: {fake}"),
            format!("write, x: {fake}"),
            format!("write\nx: {fake}"),
            "write-extra".into(),
            "hunter".into(),
            fake.to_string(),
        ] {
            for doc in [
                serde_json::json!({"permissions": {"id-token": value}}).to_string(),
                serde_json::json!({"id-token": value}).to_string(),
            ] {
                assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
                assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
            }
        }
        // The same values as a document in a body string, where a
        // named field would be a real one and a bare or commented
        // shaped line isn't.
        for value in [
            format!("write\n{fake}"),
            format!("write\n  {fake}"),
            format!("write\r{fake}"),
            format!("write\n# {fake}"),
            format!("write\n  // note: {fake}"),
            format!("write # old, x: {fake}"),
        ] {
            let doc = serde_json::json!({"body": format!("id-token: {value}\n")}).to_string();
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                api_field_file_credential(format!("id-token: {value}\n").as_bytes()).is_some(),
                "{value:?}"
            );
            assert!(
                !strip_credentials(&format!("id-token: {value}\n")).contains(fake),
                "{value:?}"
            );
        }
        assert!(api_field_credential(&format!("id-token=write\n{fake}"), false).is_some());
        assert!(api_field_credential(&format!("id-token=write, x: {fake}"), false).is_some());
        for scope in ["read", "write", "none"] {
            for doc in [
                serde_json::json!({"permissions": {"id-token": scope, "contents": "read"}})
                    .to_string(),
                serde_json::json!({"body": format!("id-token: {scope} # for OIDC\n")}).to_string(),
            ] {
                assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
            }
            assert_eq!(
                api_field_credential(&format!("id-token={scope}"), false),
                None
            );
        }
        // An unclosed quote, whatever nonmaterial word it opened
        // with and in every quoting, beside ordinary multiline
        // strings and a status that closes on spacing.
        let mut refuse = Vec::new();
        for (open, close) in [
            ("\"", "\""),
            ("'", "'"),
            ("\"\"\"", "\"\"\""),
            ("'''", "'''"),
        ] {
            for opening in [
                "expired",
                "$TOKEN",
                "false",
                "<your-token>",
                "null",
                "Bearer $TOKEN",
                "",
            ] {
                refuse.push(format!("TOKEN={open}{opening}\n{fake}{close}\n"));
                refuse.push(format!("token: {open}{opening}\n  {fake}{close}\n"));
            }
        }
        refuse.extend([
            "TOKEN=\"expired\ncorrect horse battery\"\n".to_string(),
            format!("TOKEN=\"expired\n\n  {fake}\"\n"),
            format!("  token: \"expired\n    {fake}\"\n"),
            format!("TOKEN=\"expired\n\"{fake}\n"),
            format!("TOKEN=\"expired\n\" # old, x: {fake}\n"),
        ]);
        for doc in &refuse {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(doc).contains(fake), "{doc:?}");
        }
        for doc in [
            "description: \"hello\nworld\"\n",
            "notes = \"\"\"\nthe cache missed\nand then recovered\n\"\"\"\n",
            "TOKEN=\"expired\n\"\n",
            "TOKEN=\"expired\n\n\"\nother: x\n",
            "TOKEN=\"\n\" # not set yet\nother: x\n",
            "token: \"expired\n  \"\ncontents: read\n",
            "body: 'a sentence\nacross lines'\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }
        // Every owner behind a glued prefix, joined, separated,
        // camel-cased and indexed, beside the benign compounds and
        // the English words a short owner merely crosses.
        let owners = [
            "sharedaccess",
            "confidential",
            "certificate",
            "encryption",
            "decryption",
            "capability",
            "sensitive",
            "identity",
            "recovery",
            "encrypted",
            "symmetric",
            "signing",
            "private",
            "refresh",
            "entropy",
            "cipher",
            "access",
            "master",
            "client",
            "wallet",
            "crypto",
            "vault",
            "sealed",
            "login",
            "cert",
            "root",
            "api",
            "ssh",
        ];
        for owner in owners {
            let camel = format!("{}{}", owner[..1].to_ascii_uppercase(), &owner[1..]);
            for key in [
                format!("acme{owner}_hex"),
                format!("acme{owner}hex"),
                format!("frob{owner}_zqx"),
                format!("acme{camel}Hex"),
                format!("acme{owner}2_hex"),
                format!("acme{owner}s_hex"),
                format!("x_{owner}_hex"),
                format!("{owner}2"),
                format!("{owner}_2"),
                format!("{owner}12"),
            ] {
                assert!(credential_key(&key), "{key}");
                assert!(
                    api_field_credential(&format!("{key}={fake}"), false).is_some(),
                    "{key}"
                );
                assert!(
                    api_field_file_credential(format!("{key}: {fake}\n").as_bytes()).is_some(),
                    "{key}"
                );
                assert!(
                    !strip_credentials(&format!("search {key}={fake} rest")).contains(fake),
                    "{key}"
                );
            }
        }
        for key in [
            "signing2",
            "signing12",
            "signing_2",
            "signing_12",
            "vault_on",
            "signing_ing",
            "signing_a",
            "signing_s",
            "signing_es",
            "vault_y",
            "signing_ity",
            "api_2",
            "refresh_1",
            "acmeec_hex",
            "acmedh_hex",
            "frobapihex",
            "frobcerthex",
            "frobroothex",
            "frobsshhex",
            "serviceapihex",
        ] {
            assert!(credential_key(key), "{key}");
            assert!(
                !strip_credentials(&format!("search {key}={fake}")).contains(fake),
                "{key}"
            );
        }
        for key in [
            "concert_hall",
            "concert_date",
            "capital",
            "rapid",
            "vapid",
            "sapient",
            "capillary",
            "uprooted",
            "beetroot",
            "grassroots",
            "grasshopper",
            "crosshatch",
            "accessibility",
            "accessibility_report",
            "accessing",
            "vaulting",
            "privately",
            "confidentiality",
            "signings",
            "vaults",
            "certs",
            "apis",
            "logins",
            "identity_provider",
            "identity_provider2",
            "identity_provider_url",
            "acmeidentity_provider",
            "acmevault_name",
            "acmeprivate_repo",
            "acmesigning_bonus",
            "private_repo",
            "private_repo_count",
            "access_control_list",
            "root_cause_analysis",
            "vault_name",
            "certificate_status",
            "code_signing",
            "encryption_at_rest",
            "refresh_rate",
            "api_version",
            "client_id",
            "ssh_url",
            "designer",
            "signage",
            "keyframe_rate",
            "sessions_per_day",
            "codec",
            "exec_name",
            "spec_name",
        ] {
            assert!(!credential_key(key), "{key}");
        }
        // Code directories and trust stores in either number,
        // glued as readily as separated and in any case, beside the
        // homes and data paths that stay.
        for name in [
            "PLUGIN_DIR",
            "PLUGINS_DIR",
            "MODULE_DIR",
            "MODULES_DIR",
            "HOOK_DIR",
            "HOOKS_DIR",
            "LIB_DIR",
            "LIBS_DIR",
            "LIBRARIES_DIR",
            "EXTENSION_DIR",
            "EXTENSIONS_DIR",
            "TOOLCHAIN_DIR",
            "TOOLCHAINS_DIR",
            "SDK_DIR",
            "SDKS_DIR",
            "PLUGIN_HOME",
            "PLUGINS_HOME",
            "MODULES_HOME",
            "HOOKS_HOME",
            "LIBS_HOME",
            "EXTENSIONS_HOME",
            "TOOLCHAINS_HOME",
            "SDKS_HOME",
            "MY_PLUGINS_DIR",
            "PLUGIN_CACHE_DIR",
            "ACMEPLUGINS_DIR",
            "PLUGINSDIR",
            "PLUGINSHOME",
            "MODULESDIR",
            "HOOKSDIR",
            "SDKSHOME",
            "plugins_dir",
            "Modules_Home",
            "ADDONS_DIR",
            "PLUGINS",
            "HOOKS",
            "CA_BUNDLE",
            "CA_BUNDLES",
            "MY_CA_BUNDLES",
            "TRUST_ANCHOR",
            "TRUST_ANCHORS",
            "CA_CERTIFICATE",
            "CA_CERTIFICATES",
            "CA_PEMS",
            "MY_CA_PEMS",
            "CERTIFICATES_DIR",
            "CA_FILES",
            "CERT_DIRS",
            "TRUST_STORES",
            "KEYSTORES",
            "CA_CHAINS",
            "CABUNDLES",
            "TRUSTANCHORS",
            "MYCAPEMS",
            "CERTBUNDLES",
            "ca_bundles",
            "Trust_Anchors",
            "FOO_PATHS",
            "FOOPATHS",
            "FOO_HOOKS",
            "foo_paths",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "PATH",
            "MANPATH",
            "DATA_PATH",
            "DATA_PATHS",
            "MY_OUTPUT_PATH",
            "TEST_DATA_PATH",
            "CONFIG_PATH",
            "REPORT_PATH",
            "FOO_HOME",
            "PROJECT_HOME",
            "HOME",
            "GH_PATH",
            "GOLD",
            "GORILLA",
            "CA_STATE",
            "EDUCATION",
            "CERTAIN",
            "CROSSLINE_DIR",
            "MY_OUTPUT_DIR",
            "DATA_DIR",
            "FOO_DIR",
            "CACHE_DIR",
            "CLUB_DIR",
            "HOME_DIR",
        ] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }

    /// A fragment belongs to the operations that spread it, a
    /// lowercase scheme in a sentence is English, and a Digest
    /// challenge's descriptive pairs answer for a shaped value.
    #[test]
    fn fragments_prose_schemes_and_challenges_answer_in_scope() {
        let fake = "FAKE-SYNTH-123456";
        let query = |doc: &str| api_field_credential(&format!("query={doc}"), false);
        for doc in [
            // Operation A's default never feeds the argument only
            // B reaches, and the unspread and differently-spread
            // neighbours answer the same way.
            "query A($x:String=\"hello123\"){ a(name:$x) } query B($x:String!){ ...F } fragment F on Query { y(token:$x) }",
            "query A($x:String=\"hello123\"){ a(name:$x) } fragment F on Query { y(token:$x) }",
            "query A($x:String=\"hello123\"){ a(name:$x) ...G } query B($x:String!){ ...F } fragment F on Query { y(token:$x) } fragment G on Query { viewer { login } }",
            "query A($x:String=\"hello123\"){ ...G } fragment G on Query { a(name:$x) } fragment F on Query { y(token:$x) }",
            "query A($x:String=\"hello123\"){ a(name:$x) } query B($y:String!){ ...F } fragment F on Query { y(token:$y) }",
            "query Q($x:String=\"expired\"){ ...F } fragment F on Query { y(token:$x) }",
            "query Q($x:String=\"hello\"){ y(name:$x) ...F } fragment F on Query { viewer { login } }",
            "fragment F on Query { ...F viewer { login } } query Q($x:String=\"hello123\"){ a(name:$x) }",
            "query Q($first:Int=25,$q:String=\"is:issue\"){ search(query:$q, first:$first){ nodes { ... on Issue { title } } } }",
        ] {
            assert_eq!(query(doc), None, "{doc}");
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc}");
            let input = format!("{{\"query\":{}}}", serde_json::to_string(doc).unwrap());
            assert_eq!(api_input_credential(input.as_bytes()), None, "{doc}");
        }
        let mut refuse = Vec::new();
        for shape in [
            "y(token:$x)",
            "y(token:[$x])",
            "y(input:{token:$x})",
            "y(input:{a:[{token:$x}]})",
            "y @dir(token:$x)",
            "y(token:$x) a(name:$x)",
            "... on Query { y(token:$x) }",
        ] {
            refuse.push(format!("query Q($x:String=\"{fake}\"){{ {shape} }}"));
            refuse.push(format!(
                "query Q($x:String=\"{fake}\"){{ ...F }} fragment F on Query {{ {shape} }}"
            ));
        }
        refuse.extend([
            // Transitive spreads, a cycle that still reaches the
            // argument, either definition order, a renamed
            // variable, the second operation, and the invalid
            // two-hop default that still carries the value.
            format!("query Q($x:String=\"{fake}\"){{ ...F }} fragment F on Query {{ ...G }} fragment G on Query {{ y(token:$x) }}"),
            format!("query Q($x:String=\"{fake}\"){{ ...F }} fragment F on Query {{ ...F y(token:$x) }}"),
            format!("fragment F on Query {{ y(token:$x) }} query Q($x:String=\"{fake}\"){{ ...F }}"),
            format!("query Q($renamed123:String=\"{fake}\"){{ ...F }} fragment F on Query {{ y(signing_hex:$renamed123) }}"),
            format!("query A($x:String=\"ok\"){{a(name:$x)}} query B($x:String=\"{fake}\"){{ ...F }} fragment F on Query {{ y(token:$x) }}"),
            format!("query A($x:String=\"{fake}\"){{ ...F }} query B($x:String!){{ a(name:$x) }} fragment F on Query {{ y(token:$x) }}"),
            format!("query Q($x:String=\"{fake}\",$y:String=$x){{ y(token:$y) }}"),
            format!("query Q($x:String=\"{fake}\",$y:String=$x,$z:String=$y){{ ...F }} fragment F on Query {{ y(token:$z) }}"),
            format!("mutation M($x:[String]=[\"expired\",\"{fake}\"]){{ ...F }} fragment F on Mutation {{ y(token:$x) }}"),
            format!("query Q($x:In={{a:\"{fake}\"}}){{ y(token:$x) }}"),
            format!("{{ ...F }} fragment F on Query {{ y(token:\"{fake}\") }}"),
        ]);
        for doc in &refuse {
            assert!(query(doc).is_some(), "{doc}");
            assert!(api_field_file_credential(doc.as_bytes()).is_some(), "{doc}");
            let input = format!("{{\"query\":{}}}", serde_json::to_string(doc).unwrap());
            assert!(api_input_credential(input.as_bytes()).is_some(), "{doc}");
            let clean = strip_credentials(&format!("search issues {doc}"));
            assert!(!clean.contains(fake), "{doc} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{doc}");
        }
        // The guide's prose, and the sentences around it, in a
        // field and in the audit alike.
        for doc in [
            "basic checks\n",
            "negotiate tomorrow\n",
            "note: negotiate tomorrow morning\n",
            "x: basic checks\n",
            "note: basic checks\n",
            "Accept: negotiate tomorrow\n",
            "digest tomorrow\n",
            "bearer tomorrow\n",
            "token tomorrow\n",
            "signature tomorrow\n",
            "basic well-known checks still run\n",
            "we negotiate tomorrow, then digest the report\n",
            "basic checks still run, and bearer token is a noun\n",
            "note: the basic checks passed\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(strip_credentials(doc), doc, "{doc:?}");
        }
        // Real credentials keep their answers in both directions:
        // shaped and base64 in any case, a capitalised scheme
        // however plain, a real header however it's cased, and
        // references running beside them.
        for doc in [
            format!("Basic {fake}\n"),
            format!("basic {fake}\n"),
            format!("negotiate {fake}\n"),
            format!("Accept: Negotiate {fake} extra\n"),
            "Basic dXNlcjpwYXNzd29yZA==\n".into(),
            "basic dXNlcjpwYXNzd29yZA== extra\n".into(),
            "Authorization: Basic dXNlcjpwYXNz\n".into(),
            "Accept: Negotiate hunter\n".into(),
            "Accept: Basic hunter\n".into(),
            "Accept: Bearer hunter\n".into(),
            format!("Bearer {fake}\n"),
            "NTLM tomorrow\n".into(),
            format!("token: basic {fake}\n"),
            "token: basic hunter\n".into(),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        assert!(credential_header("Accept: basic hunter").is_some());
        assert!(credential_header("Accept: negotiate tomorrow").is_some());
        for doc in [
            "curl -H \"Authorization: Bearer $TOKEN\" https://api.example.com\n",
            "Authorization: Basic $CREDENTIALS\n",
            "Authorization: Bearer ${TOKEN}\n",
            "Accept: Negotiate $TOKEN\n",
            "Bearer [REDACTED]\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }
        // A descriptive pair holding a shaped value, in every key
        // and order, beside the challenges that describe
        // themselves in their own spellings.
        for key in ["qop", "scope", "algorithm", "type", "charset"] {
            for value in [fake, "abc123456", "FAKE123456"] {
                for doc in [
                    format!("Accept: Digest realm=\"r\", {key}={value}\n"),
                    format!("Accept: Digest {key}=\"{value}\", realm=\"r\"\n"),
                ] {
                    assert!(
                        api_field_file_credential(doc.as_bytes()).is_some(),
                        "{doc:?}"
                    );
                    assert!(credential_header(doc.trim()).is_some(), "{doc:?}");
                    assert!(!strip_credentials(&doc).contains(value), "{doc:?}");
                }
            }
        }
        for doc in [
            "Digest realm=\"example\", qop=auth, algorithm=SHA-256\n",
            "WWW-Authenticate: Digest realm=\"test\", qop=\"auth\", algorithm=MD5\n",
            "Digest realm=\"r\", qop=\"auth,auth-int\", algorithm=MD5-sess, charset=UTF-8\n",
            "Digest realm=\"r\", algorithm=SHA-512-256, charset=ISO-8859-1\n",
            "Digest realm=\"r\", algorithm=SHA3-256, charset=windows-1252, scope=read:org\n",
            "Accept: Digest realm=\"FAKE-SYNTH-123456\", qop=auth\n",
            "Digest realm=\"r\"; qop=auth; type=ISSUE\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }
        // The bare shaped comment is the named limit it was: with
        // no key or scheme beside it, the scrubber can't tell a
        // commit hash in a search from a token, so it stays.
        assert_eq!(
            strip_credentials(&format!("search issues # {fake}")),
            format!("search issues # {fake}")
        );
    }

    /// A quoted reference in a flow mapping and a Python
    /// traceback are ordinary work, while the JSON furniture
    /// behind a benign key keeps its stated price.
    #[test]
    fn a_flow_reference_and_a_traceback_run() {
        let fake = "FAKE-SYNTH-123456";
        for doc in [
            "{TOKEN: \"$TOKEN\", CI: \"true\"}",
            "TOKEN: \"$TOKEN\", CI: \"true\"",
            "{TOKEN: \"${TOKEN}\", CI: \"true\"}",
            "{TOKEN: '$TOKEN', CI: 'true'}",
        ] {
            let index = LineIndex::new(doc);
            assert!(!spaced_line_credential(doc, &[], Some(&index)), "{doc}");
            assert!(!text_credential(doc), "{doc}");
        }
        // The shape reader's answer for `env: {…}` belongs to that
        // reader; the spaced reader no longer claims the reference
        // behind it, and a shaped value there still refuses here.
        let env = "env: {TOKEN: \"$TOKEN\", CI: \"true\"}";
        assert!(!spaced_line_credential(
            env,
            &[],
            Some(&LineIndex::new(env))
        ));
        assert!(text_credential(&format!(
            "{{TOKEN: \"{fake}\", CI: \"true\"}}"
        )));
        for doc in [
            "Traceback (most recent call last):\n  File \"x.py\", line 3\nKeyError: 'a'\n",
            "Traceback (most recent call last):\n  File \"app.py\", line 42, in main\n    return cache[key]\nKeyError: 'session'\n",
            "key_error: missing\nkey_exception: none\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
        }
        assert!(credential_key("key_error_data"));
        // A double-quoted key, its separator and a trailing comma
        // say somebody meant JSON wherever the container stands,
        // so a clean one behind `Log:` pays the same stated price
        // as one opening the body.
        assert!(api_input_credential(b"Log: {\"a\":1,} was in the middle.").is_some());
        assert_eq!(
            api_field_file_credential(b"Log: [2024] was in the middle.\n"),
            None
        );
    }

    /// A fenced example is prose however its lines are introduced.
    /// The bare `{"a":1,}` in a fence always ran, while `Log:` in
    /// front of it handed the container to the shape reader as a
    /// benign assignment's value and refused on every api route,
    /// a pasted Python snippet beside it. Only the shape stands
    /// down inside a fence, so the credentials, the scheme and the
    /// plain container's strings here still refuse, and the same
    /// lines outside one keep their stated price.
    #[test]
    fn a_fenced_example_doesnt_pay_for_its_introduction() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        for doc in [
            "```\nLog: {\"a\":1,} x\n```",
            "```json\nLog: {\"a\":1,} x\n```",
            "~~~\nLog: {\"a\":1,} x\n~~~",
            // Markdown runs a fence nobody closed to the end.
            "```\nLog: {\"a\":1,} x\n",
            "   ```\nLog: {\"a\":1,} x\n   ```",
            // A shorter run inside doesn't close a longer fence.
            "````\n```\nLog: {\"a\":1,} x\n```\n````",
            "```python\nx = {'a': 1}\ny = [1,2,]\n```",
            "text\n\n```\nLog: [1 2] end\n```\n\nmore\n",
            "```\nnote: [/*c*/1] end\n```",
            "```\nLog: {count: 2}\n```",
            "```\nLog: [1] [2]\n```",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(
                api_input_credential(wrapped(doc).as_bytes()),
                None,
                "{doc:?}"
            );
        }
        // Four spaces, a backtick in the info string and a run of
        // two aren't fences, and a closed fence frees nothing
        // behind it.
        for doc in [
            "Log: {\"a\":1,} was in the middle.".to_string(),
            "x = {'a': 1}\n".into(),
            "text\n\n    ```\nLog: {\"a\":1,} x\n    ```\n".into(),
            "``` ` \nLog: {\"a\":1,} x\n```".into(),
            "``\nLog: {\"a\":1,} x\n``".into(),
            "```\nLog: {\"a\":1,} x\n```\nLog: {\"a\":1,} y\n".into(),
            // A credential in the fence is still a credential, in
            // its container, under its own name, in a scheme and
            // in a plain container's string alike.
            format!("```\ntoken: {fake}\n```"),
            format!("```\nLog: {{\"token\":\"{fake}\",}} x\n```"),
            format!("```\nx = {{\"token\": \"{fake}\"}}\n```"),
            format!("```\nTOKEN={fake}\n```"),
            format!("```\nAccept: Bearer {fake}\n```"),
            format!("```\ncallback: https://user:{fake}@evil.example/x\n```"),
            format!("```\nLog: [\"token: {fake}\"] # note\n```"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                api_input_credential(wrapped(&doc).as_bytes()).is_some(),
                "{doc:?}"
            );
        }
    }

    /// The number walk and the credential index share one comment
    /// reader, state included. The index alone couldn't answer
    /// the walk, because its list is quote-blind, and a reader
    /// that judged a marker from the punctuation around it alone
    /// couldn't either, because an address that opened a long way
    /// back is what decides a `/*` in its path. These are the
    /// cases that need both halves at once: strings the walk
    /// skipped, tight markers, and addresses in every spelling
    /// the walk recognizes.
    #[test]
    fn an_address_state_reaches_the_number_walk() {
        // A marker inside an address shelters nothing, whether a
        // scheme spelled the address or the walk recognized a
        // protocol-relative host the index would call a comment.
        for body in [
            "[a//b, 1e999]",
            "[https://example.com, 1e999]",
            "[https://x, 1e999]",
            "[a://b, 1e999]",
            "[https://e.com/*, 1e999]",
            "[https://e.com/.// 1e999]",
            "[https://e.com/x?y=/*, 1e999]",
            "[//cdn.example.com/*, 1e999]",
            "[//cdn.example.com/.// 1e999]",
            "[//localhost:8080/*, 1e999]",
            "[file:///x/*, 1e999]",
            // A tight marker is a comment here too, so what stands
            // behind the comment still answers.
            "[{a: 1}/* old */, 1e999]",
            "[$TOKEN// old\n, 1e999]",
            "[x/* old */, 1e999]",
            // Glued to a word on both sides, the slashes belong
            // to the word and the number stands in the open.
            "[$TOKEN//1e999, 1]",
            // The config markers still aren't comments in a
            // container, a known program's flags included.
            "[1 # 1e999]",
            "[x--, 1e999]",
            "[curl --url x, 1e999]",
            "[1; 1e999]",
            "[1 % 1e999]",
            r#"["/*", 1e999]"#,
            "[don't, 1e999, can't]",
        ] {
            assert!(
                opening_container_number_out_of_range(body.as_bytes()),
                "{body:?}"
            );
        }
        for body in [
            // A number genuinely in a string or a real comment,
            // tight markers and markers in strings included.
            r#"["/*", /* 1e999 */ 1]"#,
            "[{a: 1}/*1e999*/, 2]",
            "[$TOKEN// 1e999\n, 1]",
            "[x/*1e999*/, 1]",
            r#"["1e999", 1]"#,
            // The delimiter ended the address, so the comment
            // behind it is a comment again.
            "[https://e.com, /*1e999*/, 1]",
            "[//cdn.example.com, /*1e999*/, 1]",
            "[a//b, /*1e999*/, 1]",
            "[https://[::1]/x, 1]",
            // An address inside a curly string decides nothing
            // outside it: the closing quote isn't an address
            // delimiter the index knows, and the walk's string is
            // the reason the block behind it still comments.
            "[“https://x”, /*1e999*/, 1]",
            "[`https://x`, /*1e999*/, 1]",
        ] {
            assert!(
                !opening_container_number_out_of_range(body.as_bytes()),
                "{body:?}"
            );
        }
        // The span list keeps its own quote-blind reading, which
        // is exactly why the walk doesn't ask it.
        assert_eq!(
            comment_spans("https://e.com/*, x"),
            Vec::<(usize, usize)>::new()
        );
        assert_eq!(comment_spans("[//cdn.example.com, 1]").len(), 1);
    }

    /// A tight marker is a comment, a closed block between
    /// fields keeps the field behind it, and one parameter value
    /// doesn't end at its newline.
    #[test]
    fn tight_markers_and_a_closed_block_between_fields_answer() {
        let fake = "FAKE-SYNTH-123456";
        // The boundary itself, since the number walk shares it:
        // an address and a marker glued to a word on both sides
        // aren't comments, and everything else tight is.
        for text in [
            "[a//b, 1e999]",
            "[https://example.com, 1e999]",
            "https://example.com/x?a=1&b=2#rotation",
            "${TOKEN#prefix}",
            "a#b a%b a--b a;b",
            "curl --url https://api.example.com/x?sha=abc123456",
            "token=expired;sha=abc123456",
            "token=expired;/*note*/sha=abc123456",
        ] {
            let spans = comment_spans(text);
            assert!(
                spans
                    .iter()
                    .all(|(from, to)| &text[*from..*to] == "/*note*/"),
                "{text:?} -> {spans:?}"
            );
        }
        for text in [
            "token: $TOKEN// old",
            "}#FAKE-SYNTH-123456",
            "token: expired %old",
            "token: expired %% old",
            "token: expired --old",
            "token: expired --- old",
            "NOTE: \"# abc123456\"",
            "TOKEN=expired ; SHA=abc123456",
            "token: expired};old, x: y",
        ] {
            assert_eq!(comment_spans(text).len(), 1, "{text:?}");
        }
        // A block nests where its languages nest, and a quote
        // inside `/* */` decides nothing.
        assert_eq!(comment_spans("/* /* */ x */"), vec![(0, 13)]);
        assert_eq!(comment_spans("/* \"*/\" x"), vec![(0, 6)]);
        assert_eq!(
            comment_spans("https://e.com/x#frag /*x*/ y"),
            vec![(21, 26)]
        );
        let markers = [
            ("# old", ""),
            ("// old", ""),
            ("/* old", " */"),
            ("<!-- old", " -->"),
            ("(* old", " *)"),
            ("%old", ""),
            ("--old", ""),
        ];
        let mut refuse = Vec::new();
        for punct in [
            "", "}", "]", ")", "\"", "'", "`", "$", ".", "!", "?", ">", ":", "=", "|", "&", "(",
            "[", "{", "<", "\\", "*", "+", "~", "^", "@",
        ] {
            for (marker, closer) in markers {
                refuse.push(format!(
                    "env: {{TOKEN: \"$TOKEN\", CI: \"true\"}}{punct}{marker}, x: {fake}{closer}\n"
                ));
            }
        }
        for base in [
            "token: $TOKEN",
            "token: ${TOKEN}",
            "token: expired",
            "token: \"expired\"",
            "Bearer $TOKEN",
            "Bearer [REDACTED]",
            "id-token: write",
        ] {
            for (marker, closer) in markers {
                if marker.starts_with(['%', '-']) && base.ends_with("TOKEN") {
                    // Glued to a word on both sides, below.
                    continue;
                }
                refuse.push(format!("{base}{marker}, x: {fake}{closer}\n"));
            }
            // The spaced controls keep refusing beside the tight
            // spellings.
            refuse.push(format!("{base} /* old, x: {fake} */\n"));
            refuse.push(format!("{base} # old, x: {fake}\n"));
        }
        for (marker, closer) in [
            ("#", ""),
            ("//", ""),
            ("/*", "*/"),
            ("<!--", "-->"),
            ("(*", "*)"),
            ("%", ""),
            ("--", ""),
            (";", ""),
        ] {
            // A tight marker with the value tight behind it, in
            // the atom the flow mapping opened as readily as bare.
            refuse.push(format!(
                "env: {{TOKEN: \"$TOKEN\", CI: \"true\"}}{marker}{fake}{closer}\n"
            ));
            refuse.push(format!(
                "env: {{TOKEN: \"$TOKEN\", CI: \"true\"}}{marker}old, x: {fake}{closer}\n"
            ));
        }
        for spacing in [
            "\u{a0}", "\u{2003}", "\u{2009}", "\u{3000}", "\u{200b}", "\t",
        ] {
            refuse.push(format!("token: $TOKEN{spacing}# old, x: {fake}\n"));
            refuse.push(format!("token: $TOKEN//{spacing}old, x: {fake}\n"));
        }
        refuse.extend([
            format!("token: expired)# old, x: {fake}\n"),
            format!("token: expired}}# old, x: {fake}\n"),
            format!("token: 1# old, x: {fake}\n"),
            format!("token: $TOKEN %old, x: {fake}\n"),
            format!("{{token: expired, /* {fake} */ sha: abc123456}}\n"),
            "{token: expired, /* build sha: abc123456}\n".into(),
            format!("token: expired,\n/* {fake} */ sha: abc123456\n"),
            "token: expired,\n/* unclosed sha: abc123456\n".into(),
            format!("token=expired;/*{fake}*/sha=abc123456\n"),
            format!("token: expired # old, x: {fake}\r\nci: true\n"),
            format!("token: expired # {fake}\rci: true\n"),
            // The prices the boundary charges ordinary text, named
            // where they stand rather than discovered later.
            "token: expired 100% done, sha: abc123456\n".into(),
            "token: $TOKEN %s, sha: abc123456\n".into(),
            "token: $TOKEN src/*.rs, sha: abc123456\n".into(),
            "token: $TOKEN mytool --url https://api.example.com/x?sha=abc123456\n".into(),
            "--- {token: expired, sha: abc123456}\n".into(),
            "TOKEN=expired ; SHA=abc123456\n".into(),
            "env: {TOKEN: \"$TOKEN\", NOTE: \"# abc123456\"}\n".into(),
            // A nested block holds what stands between its first
            // closer and its matching one, on one line and across
            // lines, where the C spelling with a stray closer
            // behind a field pays the nesting price.
            format!("token: expired /* /* */ , x: {fake} */\n"),
            format!("token: expired (* (* *) , x: {fake} *)\n"),
            format!("token: expired /* /* */ , x: {fake}\n*/\n"),
            format!("token: expired,\n/* /* */ x: {fake}\n*/\n"),
            format!("token: expired,\n/* /* */\nx: {fake} */\n"),
        ]);
        for doc in &refuse {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                api_field_credential(&format!("data={}", doc.trim_end()), false).is_some(),
                "{doc:?}"
            );
            let clean = strip_credentials(&format!("search issues {doc}"));
            assert!(!clean.contains(fake), "{doc:?} -> {clean:?}");
            assert_eq!(strip_credentials(&clean), clean, "{doc:?}");
        }
        // A field behind a comment that ended, in every separator
        // and marker, with its bargain in the record too.
        let mut run = Vec::new();
        for sep in [",", ";", "&", "|"] {
            for (marker, closer) in [("/*", "*/"), ("<!--", "-->"), ("(*", "*)")] {
                run.push(format!(
                    "token: expired{sep}{marker}note{closer}sha: abc123456\n"
                ));
                run.push(format!(
                    "token: expired{sep} {marker}note{closer} sha: abc123456\n"
                ));
            }
            run.push(format!("token=expired{sep}/*note*/sha=abc123456\n"));
        }
        run.extend([
            "{token: expired, /* build */ sha: abc123456}\n".into(),
            "{token: expired, /*b*/ sha: \"abc123456\"}\n".into(),
            "token: expired, /*x*/ \"sha\": abc123456\n".into(),
            "token: expired,\n/* build */ sha: abc123456\n".into(),
            "token: expired,\n  /* build */ sha: abc123456\n".into(),
            "token: expired, // build\nsha: abc123456\n".into(),
            "token: expired, /* build\nnote */ sha: abc123456\n".into(),
            "token: expired, /*x*/ /*y*/ <!--z--> (*w*) sha: abc123456\n".into(),
            "token: expired, /*x*/ hunter, sha: abc123456\n".into(),
            "token: expired # note\rsha: abc123456\n".into(),
            "env: {TOKEN: \"$TOKEN\", CI: \"true\"}; sha: abc123456\n".into(),
            "curl --header \"Authorization: Bearer $TOKEN\" --url https://api.example.com/x?sha=abc123456\n".into(),
            // A marker glued to a word on both sides belongs to
            // that word, so the comma behind it introduces a real
            // field and the shaped word keeps its own-name bargain.
            format!("token: $TOKEN//old, x: {fake}\n"),
            format!("token: $TOKEN#old, x: {fake}\n"),
            format!("token: $TOKEN%old, x: {fake}\n"),
            format!("token: $TOKEN--old, x: {fake}\n"),
            // The safe directions, exactly: a comment inside a
            // quoted-reference flow runs, a bare error message
            // with a comma and a name in it runs, and a shaped
            // literal under its own later name runs in a flow as
            // readily as anywhere else.
            "env: {TOKEN: \"${{ secrets.X }}\", # hi\n CI: \"true\"}\n".into(),
            format!("${{TOKEN:?required, x: {fake}}}\n"),
            format!("env: {{TOKEN: \"$TOKEN\", OTHER: \"{fake}\"}}\n"),
            format!("token: expired /* \"*/\" , x: {fake} */\n"),
        ]);
        for doc in &run {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(
                api_field_credential(&format!("data={}", doc.trim_end()), false),
                None,
                "{doc:?}"
            );
        }
        for doc in run
            .iter()
            .filter(|doc| doc.contains("abc123456") && !doc.contains("https://"))
        {
            assert!(
                strip_credentials(&format!("search issues {doc}")).contains("abc123456"),
                "{doc:?}"
            );
        }
        // One parameter value, through its newlines, inside the
        // bound the guide names.
        for enc in [
            "%0A", "%0D", "%0D%0A", "%0B", "%0C", "\n", "\r", "\r\n", "\t", "%09",
        ] {
            for opening in [
                "expired",
                "\"\"",
                "$TOKEN",
                "${TOKEN}",
                "false",
                "[REDACTED]",
            ] {
                let ep = format!("user?token={opening}{enc}{fake}");
                assert!(target_credential(&ep, "octocat").is_some(), "{ep:?}");
                assert!(!strip_credentials(&ep).contains(fake), "{ep:?}");
            }
        }
        for ep in [
            "user?token=expired%0Ahunter",
            "user?id-token=write%0Ahunter",
            "user?token=expired%23note%0AFAKE-SYNTH-123456",
        ] {
            assert!(target_credential(ep, "octocat").is_some(), "{ep}");
        }
        assert!(credential_header(&format!("Accept: token=expired%0A{fake}")).is_some());
        assert!(credential_header("Accept: token=expired%0Ahunter").is_some());
        for ep in [
            "user?q=hello%0Aworld",
            "user?token=expired%0A&sha=abc123456",
            "user?token=expired%0A",
            "user?id-token=write%0A&sha=abc123456",
            "user?token=expired%0A,sha=abc123456",
        ] {
            assert_eq!(target_credential(ep, "octocat"), None, "{ep}");
        }
        // The bound, byte for byte: the reader trims, then examines
        // the first 1,024 bytes. Behind `""`, 1,021 spaces leave
        // the shaped word's first byte as the 1,024th and it
        // refuses, wherever a decoded newline stands in the gap;
        // 1,022 spaces put that byte outside the bound, and the
        // value travels with nothing of it in the record.
        for n in [0, 10, 500, 1000, 1020, 1021] {
            let ep = format!("user?token=\"\"{}{fake}", " ".repeat(n));
            assert!(target_credential(&ep, "octocat").is_some(), "{n}");
        }
        for n in [1022, 1023, 1100] {
            let ep = format!("user?token=\"\"{}{fake}", " ".repeat(n));
            assert_eq!(target_credential(&ep, "octocat"), None, "{n}");
            assert!(!strip_credentials(&ep).contains(fake), "{n}");
        }
        for n in [0, 500, 1010, 1015] {
            let ep = format!("user?token=expired{}%0A{fake}", " ".repeat(n));
            assert!(target_credential(&ep, "octocat").is_some(), "{n}");
        }
        let ep = format!("user?token=expired{}%0A{fake}", " ".repeat(1016));
        assert_eq!(target_credential(&ep, "octocat"), None);
        assert!(
            target_credential(&format!("user?token={}{fake}", " ".repeat(1100)), "octocat")
                .is_some()
        );
    }

    /// Every lowercase scheme in a sentence, the ordinary URL and
    /// concatenation beside a reference, and the code directories
    /// and indexed names that used to pay for their neighbours.
    #[test]
    fn lowercase_schemes_references_and_code_directories_answer() {
        let fake = "FAKE-SYNTH-123456";
        // The prose set is AUTH_SCHEMES whole, so this sweep takes
        // a new scheme in without a new list to remember.
        for scheme in AUTH_SCHEMES {
            let doc = format!("{scheme} tomorrow\n");
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(strip_credentials(&doc), doc, "{doc:?}");
            let shaped = format!("{scheme} {fake}\n");
            assert!(
                api_field_file_credential(shaped.as_bytes()).is_some(),
                "{shaped:?}"
            );
            assert!(!strip_credentials(&shaped).contains(fake), "{shaped:?}");
            let capitalised = format!(
                "{}{} tomorrow\n",
                scheme[..1].to_ascii_uppercase(),
                &scheme[1..]
            );
            assert!(
                api_field_file_credential(capitalised.as_bytes()).is_some(),
                "{capitalised:?}"
            );
        }
        for doc in [
            "oauth flows\n",
            "jwt tokens\n",
            "note: oauth flows\n",
            "Bearer $TOKEN https://api.example.com/x?sha=abc123456\n",
            "Bearer $TOKEN https://api.example.com/x?per_page=100\n",
            "Bearer $TOKEN ?per_page=100\n",
            "?per_page=100\n",
            "token: $TOKEN https://example.com/docs\n",
            "token: $TOKEN https://example.com/docs#rotation\n",
            "headers = {'Authorization': 'Bearer ' + os.environ['TOKEN']}\n",
            "headers = {'Authorization': 'Bearer ' + os.getenv('TOKEN')}\n",
            "h = {\"Authorization\": \"Bearer \" + process.env.TOKEN}\n",
            "vault2_name: abc123456\n",
            "api2_url: abc123456\n",
            "code_signing_name: abc123456\n",
            "signing2_name: abc123456\n",
            "signing_department2: abc123456\n",
            "acmevault2_name: abc123456\n",
            // A traceback names the key it couldn't find, and a
            // hash-shaped cache key can't be told from a secret
            // somebody named one with: both run, and the guide
            // names the second as the price it is.
            "KeyError: 'abc123456'\n",
            "KeyError: 'FAKE-SYNTH-123456'\n",
            "Traceback (most recent call last):\n  File \"app.py\", line 42, in main\n    return cache[key]\nKeyError: 'session'\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            // A raw body isn't a place for prose, so its strict
            // scan still takes a plain address spaced beside a
            // named reference as material; the field and the
            // inline spelling run.
            if !doc.starts_with("token: $TOKEN https://") {
                assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
            }
        }
        assert!(api_input_credential(b"token: $TOKEN https://example.com/docs\n").is_some());
        for doc in [
            format!("oauth {fake}\n"),
            "oauth dXNlcjpwYXNz\n".into(),
            "oauth\tflows\n".into(),
            "OAuth tomorrow\n".into(),
            "headers = {'Authorization': 'Bearer ' + \"hunter\"}\n".into(),
            format!("headers = {{'Authorization': 'Bearer ' + '{fake}'}}\n"),
            "headers = {'Authorization': 'Bearer ' + echo('hunter')}\n".into(),
            format!("vault2_hex: {fake}\n"),
            format!("api2: {fake}\n"),
            format!("tokenvault2_name: {fake}\n"),
            format!("code_signing_hex: {fake}\n"),
            format!("key_error_data: {fake}\n"),
            format!("token: ${{TOKEN:?required, x: {fake}}}\n"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        for name in [
            "SCRIPTS_DIR",
            "SCRIPT_DIR",
            "BIN_DIR",
            "BINS_DIR",
            "RUNTIME_DIR",
            "RUNTIMES_DIR",
            "VENDOR_DIR",
            "VENDORS_DIR",
            "CODE_DIR",
            "COMPILER_DIR",
            "COMPILERS_DIR",
            "PACKAGE_DIR",
            "PACKAGES_DIR",
            "FOO_SCRIPTS",
            "FOO_BIN",
            "ANCHOR_DIR",
            "ANCHORS_DIR",
            "INTERPRETERS_DIR",
            "BINARIES_DIR",
            "EXECUTABLES_DIR",
            "COMMANDS_DIR",
            "HANDLERS_DIR",
            "LOADERS_DIR",
            "DEPENDENCIES_DIR",
            "GEMS_DIR",
            "WHEELS_DIR",
            "DRIVERS_DIR",
            "PROVIDERS_DIR",
            "BACKENDS_DIR",
            "ENGINES_DIR",
            "KERNELS_DIR",
            "NOTEBOOKS_DIR",
            "EXEC_DIR",
            "TOOL_DIR",
            "TOOLS_DIR",
            "MY_SCRIPTS_DIR",
            "ACMESCRIPTS_DIR",
            "SCRIPTSDIR",
            "BINDIR",
            "scripts_dir",
            "SCRIPTS_HOME",
            "BIN_HOME",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in [
            "FOO_HOME",
            "PROJECT_HOME",
            "DATA_DIR",
            "CACHE_DIR",
            "CONFIG_DIR",
            "DOCS_DIR",
            "CA_STATE",
            "EDUCATION",
            "GOLD",
            "GH_PATH",
            "CI",
            "LOG_LEVEL",
            "BUILD_DIR",
            "TARGET_DIR",
            "TESTS_DIR",
            "SOURCE_DIR",
            "TRANSCRIPT_DIR",
            "TRANSCRIPTS_DIR",
            "MANUSCRIPT_DIR",
            "CABIN_DIR",
            "BARCODE_DIR",
            "ZIPCODE_DIR",
            "CERTAIN",
            "CROSSLINE_DIR",
            "PLUGINS_DATA",
            "MANPATH",
            "DATA_PATH",
        ] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }

    /// A nested empty value costs its length, however deep it
    /// stands and whichever reader cuts it. The closed spelling
    /// that crosses 1,024 bytes is the case that hung: the strict
    /// bound cut it mid-word, the recursive reader read `[null` as
    /// a word when the nested attempt failed, and every level
    /// retried the levels under it. The pure brackets beside it
    /// were the ordinary square, and a material token at any depth
    /// still settles the container.
    #[test]
    fn a_nested_empty_value_costs_its_length() {
        let fake = "FAKE-SYNTH-123456";
        let closed = format!("token={}{}", "[null,".repeat(180), "]".repeat(180));
        assert!(closed.len() > 1024);
        assert_eq!(api_field_file_credential(closed.as_bytes()), None);
        assert_eq!(api_input_credential(closed.as_bytes()), None);
        assert_eq!(api_field_credential(&format!("data={closed}"), false), None);
        for value in [
            format!("{}{}", "[null,".repeat(180), "]".repeat(180)),
            format!("{}{}", "[null,".repeat(4_000), "]".repeat(4_000)),
            format!("{}{}", "[".repeat(32_000), "]".repeat(32_000)),
            "[null,".repeat(4_000),
            format!("{}{}", "{x: [null, ".repeat(2_000), "]}".repeat(2_000)),
        ] {
            let mut work = 0;
            assert_eq!(
                empty_value_len_work(&value, &mut work),
                Some(value.len()),
                "{} bytes",
                value.len()
            );
            assert!(
                work <= value.len() * 4,
                "{} bytes cost {work} examined",
                value.len()
            );
        }
        // Material at any depth, a number, a mismatched close and
        // material concatenated behind an empty all keep refusing.
        for value in [
            format!("{}hunter{}", "[null,".repeat(180), "]".repeat(180)),
            "[null, hunter]".into(),
            "{x: hunter}".into(),
            "[123]".into(),
            "[null)]".into(),
            "['hunter',]".into(),
            "{x}".into(),
            "[x: null]".into(),
        ] {
            assert_eq!(empty_value_len(&value), None, "{value:.60}");
        }
        for doc in [
            format!("token=[null,] {fake}"),
            format!("token={}hunter{}", "[null,".repeat(180), "]".repeat(180)),
            "token=[123]".into(),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:.60}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:.60}");
        }
        // The strict routes keep the material answer at any
        // depth too, instead of trimming `[null` to a word and
        // asking only whether the remainder was shaped. The
        // target's bound still governs its own route, so the
        // 180-level spelling whose token stands past it isn't
        // asked of a target here.
        for value in [
            "[null,[null,hunter]]".to_string(),
            "[null,[null,123]]".into(),
            "[null,(hunter)]".into(),
            "[null,['hunter']]".into(),
            format!("{}hunter{}", "[null,".repeat(10), "]".repeat(10)),
            format!("{}hunter{}", "[null,".repeat(180), "]".repeat(180)),
        ] {
            assert!(
                credential_header(&format!("Accept: token={value}")).is_some(),
                "{value:.60}"
            );
            if value.len() < 1024 {
                assert!(
                    target_credential(&format!("user?token={value}"), "octocat").is_some(),
                    "{value:.60}"
                );
            }
        }
        for value in ["[null,[expired]]", "['$TOKEN']", "{{ env.TOKEN }}"] {
            assert_eq!(
                credential_header(&format!("Accept: token={value}")),
                None,
                "{value}"
            );
        }
        for doc in [
            "token=[null,]",
            "token={x: false}",
            "token={x=null}",
            "token=['expired',]",
            "token=[null",
            "token: [null, [null, []]]\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }
    }

    /// The assignments inside a container and the anchors in front
    /// of one value cost their length together, replayed the way
    /// the callers meet them rather than called once.
    ///
    /// That replay is the whole point. The empty reader was already
    /// one forward pass when every credential key inside an excused
    /// container asked it about the levels under that key, so the
    /// line cost its square while a test that called the reader once
    /// per shape stayed green. The anchor reader had the same shape
    /// in the other direction. Here every credential assignment on
    /// the line meets both the strict and the config value question,
    /// which is what the line reader, the named scans and the
    /// scrubber between them ask, and the scrubber doesn't stop at
    /// the first material answer the way the call can. A material
    /// centre and a mismatch at the end therefore stand beside the
    /// excused container, since sharing only the excused answer
    /// would have left both of those quadratic in a search query's
    /// record.
    #[test]
    fn assignments_inside_a_container_and_an_anchor_chain_cost_their_length() {
        fn replay(line: &str) -> (usize, usize, bool) {
            let index = LineIndex::new(line);
            let mut asked = 0;
            let mut any = false;
            for assignment in &index.assignments {
                if !(credential_key(assignment.key) || method_override_key(assignment.key)) {
                    continue;
                }
                asked += 1;
                let mode = if line.as_bytes()[assignment.sep_at] == b'=' {
                    Trailing::Params
                } else {
                    Trailing::Config
                };
                any |= assignment_value_with(
                    &line[assignment.value_at..],
                    mode,
                    Some(&index),
                    false,
                    false,
                );
                any |= credential_value_with(
                    &line[assignment.value_at..],
                    true,
                    true,
                    &[],
                    mode,
                    Some(&index),
                );
            }
            (asked, index.work.get(), any)
        }
        let n = 4_000;
        let excused = format!("token={}null{}", "{token:".repeat(n), "}".repeat(n));
        let hunter = format!("token={}hunter{}", "{token:".repeat(n), "}".repeat(n));
        for (name, line, material) in [
            ("excused", excused.clone(), false),
            ("material centre", hunter.clone(), true),
            (
                "mismatch",
                format!("token={}[null}}{}", "{token:".repeat(n), "}".repeat(n)),
                true,
            ),
            (
                "unclosed",
                format!("token={}null", "{token:".repeat(n)),
                false,
            ),
            (
                "quoted keys",
                format!("token={}null{}", "{\"token\":".repeat(n), "}".repeat(n)),
                false,
            ),
            (
                "equals keys",
                format!("token={}null{}", "{token=".repeat(n), "}".repeat(n)),
                false,
            ),
            (
                "mixed nesting",
                format!(
                    "token={}null{}",
                    "[{token:".repeat(n / 2),
                    "}]".repeat(n / 2)
                ),
                false,
            ),
            (
                "material in the second container",
                format!(
                    "token={}null{}, token={}hunter{}",
                    "{token:".repeat(n / 2),
                    "}".repeat(n / 2),
                    "{token:".repeat(n / 2),
                    "}".repeat(n / 2)
                ),
                true,
            ),
            (
                "containers side by side",
                format!("token={}", "{token: null}, ".repeat(n)),
                false,
            ),
            (
                "deep and wide",
                format!(
                    "token={}[{}null]{}",
                    "{token:".repeat(100),
                    "null,".repeat(8_000),
                    "}".repeat(100)
                ),
                false,
            ),
            (
                "anchors in front of a container",
                format!("token: {}{}", "&a ".repeat(n), &excused[6..]),
                false,
            ),
        ] {
            let (asked, work, any) = replay(&line);
            assert!(asked > 50, "{name}: only {asked} assignments asked");
            assert_eq!(any, material, "{name}");
            assert!(
                work <= line.len() * 32,
                "{name}: {} bytes and {asked} assignments cost {work} examined",
                line.len()
            );
        }
        // The production routes keep their answers at that depth,
        // and the record of a material one doesn't keep the value.
        assert_eq!(api_field_file_credential(excused.as_bytes()), None);
        assert_eq!(api_input_credential(excused.as_bytes()), None);
        assert_eq!(credential_header(&format!("Accept: {excused}")), None);
        assert!(api_field_file_credential(hunter.as_bytes()).is_some());
        assert!(credential_header(&format!("Accept: {hunter}")).is_some());
        assert!(!strip_credentials(&hunter).contains("hunter"));
        for doc in [
            "token=(null]",
            "token=[null /*x*/,null]",
            "token=[null,[null,hunter]]",
            "token={token: [null,[null,123]]}",
        ] {
            assert!(api_field_file_credential(doc.as_bytes()).is_some(), "{doc}");
        }
        for doc in [
            "token=[null,]",
            "token={x: false}",
            "token={x=>null}",
            "token=['expired',]",
            "token={token: {token: null}, token: [null]}",
            // A benign key inside, because a credential key
            // refuses the literal escape spelling on its own
            // assignment whatever the container answered.
            "token={\"x\":\"\\u0065xpired\"}",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc}");
        }
        // An escaped value that decodes to something material is
        // the strict reading's to refuse, however the loose pass
        // read its spelling.
        assert!(api_field_file_credential(b"token={\"x\":\"\\u0068unter\"}").is_some());

        for (name, text, anchors, material) in [
            (
                "anchors",
                format!("{}[null]", "&a ".repeat(16_000)),
                16_000,
                false,
            ),
            (
                // The colon behind each name is that anchor's
                // material value, however the chain ends.
                "anchor names with separators",
                format!("{}[null]", "&token: ".repeat(8_000)),
                8_000,
                true,
            ),
            (
                "anchors and tags",
                format!("{}[null]", "&a !x ".repeat(8_000)),
                8_000,
                false,
            ),
            (
                "anchors behind a margin",
                format!("{}{}[null]", " ".repeat(8_000), "&a ".repeat(8_000)),
                8_000,
                false,
            ),
            (
                "anchors in front of a container",
                format!("{}{}", "&a ".repeat(4_000), &excused[6..]),
                4_000,
                false,
            ),
            (
                "anchors in front of material",
                format!("{}hunter", "&a ".repeat(16_000)),
                16_000,
                true,
            ),
            (
                "anchors in front of a scheme's container",
                format!("{}Bearer x={}", "&a ".repeat(4_000), &excused[6..]),
                4_000,
                true,
            ),
        ] {
            let mut work = 0;
            let found = yaml_anchors_work(&text, &mut work);
            assert_eq!(found.len(), anchors, "{name}");
            assert_eq!(
                found.iter().any(|(_, material)| *material),
                material,
                "{name}"
            );
            assert!(
                work <= text.len() * 16,
                "{name}: {} bytes cost {work} examined",
                text.len()
            );
            let _ = api_field_file_credential(text.as_bytes());
        }
        // Tags alone, a `&` in a word or an address, and one anchor
        // per line keep the answers they had.
        assert!(yaml_anchors("!x !y [null]").is_empty());
        assert!(yaml_anchors("a: fish&chips https://e.com/?a=1&token=x").is_empty());
        assert_eq!(
            yaml_anchors("&a [null]\n&b hunter\n"),
            vec![("a".to_string(), false), ("b".to_string(), true)]
        );
        assert_eq!(
            api_field_file_credential(b"token: &a !secret [null]\n"),
            None
        );
        assert!(api_field_file_credential(b"token: &a !secret hunter\n").is_some());

        // Lines with no spacing in them, where three readers around
        // the index each searched the suffix behind every
        // assignment or every scheme name. The counter sees the
        // index and its shared passes; the suite's own runtime
        // holds the scheme and scrubber readings beside it, which
        // is the same bargain the line-index test already states.
        for line in [
            "token=expired;".repeat(8_000) + "sha=abc",
            "aaaaa=".repeat(8_000) + "expired",
            "token=expired&".repeat(8_000) + "sha=abc",
        ] {
            let index = LineIndex::new(&line);
            let _ = line_credential_indexed(&line, &[], &index, false);
            assert!(
                index.work.get() <= line.len() * 64,
                "{} bytes cost {} examined",
                line.len(),
                index.work.get()
            );
            let _ = api_field_file_credential(line.as_bytes());
        }
        let _ = strip_credentials(&("token:".repeat(8_000) + "expired"));
        let _ = strip_credentials(&("token=".repeat(8_000) + "expired"));
        // One scheme standing at the end behind thousands of
        // another's repeats, which the bearer pass used to search
        // the whole remainder for at every hit.
        let _ = strip_credentials(&("Bearer flows ".repeat(8_000) + "basic flows"));
        // Cred's query shape: every `=` carries a credential key
        // in its `+` run, and the status reader stops at the `+`
        // rather than reading the suffix behind each one.
        let _ = strip_credentials(
            &("https://e.com/x?".to_string() + &"a=1+Bearer+flows+".repeat(8_000)),
        );
        // Prose marks with no target among them, which the tail
        // reader used to judge by scanning the whole segment at
        // every mark, and a target's marks beside them.
        assert_eq!(strip_credentials(&"a?".repeat(30_000)), "a?".repeat(30_000));
        assert_eq!(strip_credentials(&"a#".repeat(30_000)), "a#".repeat(30_000));
        assert_eq!(strip_credentials("e.com/x?y=1?z#w"), "e.com/x");
    }

    /// Wide field text and curly quotes cost their length. The
    /// shape reader decodes a wide suffix only as far as the
    /// reading needs and a comment on one line settles it where it
    /// opens, while the number walk matches a line's curly quotes
    /// in one stack pass, groups with a closer apiece included.
    /// The counters charge the decode, the scans and the shared
    /// reader, so no clock decides any of this.
    #[test]
    fn a_wide_line_and_curly_quotes_cost_their_length() {
        let wide = |text: &str| {
            let mut out = vec![0xff, 0xfe];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        };
        // Every benign suffix of one wide line, the way the line
        // reader meets them, with the line's block closers shared.
        for (name, unit, value_at) in [
            ("containers", "a: [1] ", 3usize),
            ("comment label", "a: [1] #x ", 3),
            ("unclosed block", "a: [1] /*x ", 3),
            ("plain", "a: x ", 3),
        ] {
            let line = unit.repeat(4_000);
            let bytes = wide(&line);
            let blocks = BlockCache::default();
            let mut work = 0;
            for n in 0..4_000 {
                let at = 2 + (n * unit.len() + value_at) * 2;
                shape_work_line(&bytes[at..], &mut work, true, Some(&blocks));
            }
            assert!(
                work <= bytes.len() * 16,
                "{name}: {} bytes cost {work} examined",
                bytes.len()
            );
            // The line itself goes through the production
            // reading too, so the suite's own runtime holds the
            // readers this counter can't see. Its answer isn't
            // the point here: repeated containers pay their shape
            // price in a wide spelling as readily as in UTF-8.
            let _ = api_field_file_credential(&bytes);
        }
        // Assignments inside a long closed block on a wide line,
        // the square a growing prefix leaves behind: each suffix
        // had to decode as far as the block's closer to read what
        // followed it, until the suffixes shared the line's one
        // decoding. The UTF-8 spelling beside it holds the
        // counter to the same bargain, since a cached closer
        // isn't work the reader did again.
        let line = format!("a: [1] /*{}*/", "a: [1] /*x ".repeat(4_000));
        for bytes in [wide(&line), line.clone().into_bytes()] {
            let wide_bytes = bytes.len() > line.len();
            let blocks = BlockCache::default();
            let mut work = 0;
            for n in 0..4_000 {
                let chars = 9 + n * 11 + 3;
                let at = if wide_bytes { 2 + chars * 2 } else { chars };
                shape_work_line(&bytes[at..], &mut work, true, Some(&blocks));
            }
            assert!(
                work <= bytes.len() * 16,
                "closed block {} bytes cost {work} examined",
                bytes.len()
            );
            let _ = api_field_file_credential(&bytes);
        }
        // A closer belongs to the search that found it. The first
        // value jumps past a block to the container behind it, so
        // its search starts past the second assignment's block;
        // borrowing that far closer, or its missing one, swallowed
        // the second document the nearer closer leaves standing.
        for doc in [
            "a: /* b: [1] /*x*/ [1] /*y*/\n",
            "a: /* b: [1] /*x*/ [1] /*y\n",
            "a: (* b: [1] (*x*) [1] (*y*)\n",
            "a: <!-- b: [1] <!--x--> [1] <!--y-->\n",
            "a: /* b: {'a':1} /*x*/ [1] /*y*/\n",
            "b: [1] /*x*/ [1] /*y*/\n",
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(
                api_field_file_credential(&wide(doc)).is_some(),
                "wide {doc:?}"
            );
        }
        // A cut prefix answers what the whole reading does,
        // wherever the growth falls: a marker, a scalar, a blank
        // line and a second document each cross it in turn.
        for pad in 0..240 {
            let filler = "x".repeat(pad);
            for (text, document) in [
                (format!("[1] /*{filler}*/ [2]"), true),
                (format!("[1] /*{filler}*/ both papers"), false),
                (format!("% {filler}\n[1] % c\n[2]"), true),
                (format!("# {filler}\n\n[1]"), false),
                (format!("[1] {filler}"), pad == 0),
                (format!("(*{filler}*) {{\"a\":1,}}"), true),
                (format!("[1] /* /*{filler}*/ */ [2]"), true),
                (format!("[1] /* /*{filler}*/ [2]"), true),
                (format!("(* \"*){filler}\" *) [1] [2]"), true),
                (format!("{}[1]", "\u{13430}".repeat(pad)), true),
                (format!("[1] 2{filler}"), pad == 0),
            ] {
                assert_eq!(
                    looks_like_json(&wide(&text)),
                    document,
                    "pad {pad}: {text:.50}"
                );
                assert_eq!(looks_like_json(text.as_bytes()), document, "pad {pad}");
            }
        }
        // The walk's own lookbehinds and runs, with the number
        // still standing behind each one. Two dots are a range
        // however long the run behind a cursor is, and a slash run
        // inside an address isn't a comment question at all; both
        // used to be counted whole at every cursor, which made a
        // container of dots and a long path cost their squares
        // while commas beside them stayed flat. The counter charges
        // the bounded dot look and every slash run the reader
        // counts, so neither can hide outside it again. Numbers in
        // every base, underscores, money, ranges, elisions and
        // authorities stand here too, since each is a scan the walk
        // makes at its cursor and each one ends where its token
        // does.
        for text in [
            format!("[x,{}, 1e999]", ".".repeat(64_000)),
            format!("[x,{}, 1e999]", ",".repeat(64_000)),
            format!("[x, https://e.com{}, 1e999]", "/".repeat(64_000)),
            format!("[x, //e.com{}, 1e999]", "/".repeat(64_000)),
            format!("[x, a{}b, 1e999]", "/".repeat(64_000)),
            format!("[x, 0x{}, 1]", "f".repeat(32_000)),
            format!("[x, 0b{}, 1]", "1".repeat(32_000)),
            format!("[x, {}1, 1]", "1_".repeat(16_000)),
            format!("[x, {}, 1]", "9".repeat(32_000)),
            format!("[x, {}1e999]", "$1, ".repeat(8_000)),
            format!("[x, {}1e999]", "1..2, ".repeat(8_000)),
            format!("[x, {}, 1e999]", "'tis users' ".repeat(4_000)),
            format!("[x, {}1e999]", "//e.com/a, ".repeat(4_000)),
            format!("[x, //{}.com, 1e999]", "a".repeat(32_000)),
            format!("[x, {}, 1e999]", "a'bbbb ".repeat(8_000)),
        ] {
            let mut work = 0;
            let out = opening_container_number_work(text.as_bytes(), &mut work);
            assert!(out, "{} bytes: {:.40}", text.len(), text);
            assert!(
                work <= text.len() * 12,
                "{} bytes cost {work} examined",
                text.len()
            );
        }
        for text in [
            format!("[x, {}’, 1e999]", "‘".repeat(32_000)),
            format!("[x, {}”, 1e999]", "“".repeat(32_000)),
            format!("[x, {}, 1e999]", "‘‘’ ".repeat(8_000)),
            format!("[x, {}, 1e999]", "‘".repeat(32_000)),
            format!("[x, {}{}, 1]", "‘".repeat(16_000), "’".repeat(16_000)),
        ] {
            let mut work = 0;
            let out = opening_container_number_work(text.as_bytes(), &mut work);
            assert_eq!(out, text.contains("1e999"), "{} bytes", text.len());
            assert!(
                work <= text.len() * 8,
                "{} bytes cost {work} examined",
                text.len()
            );
        }
        // A chain of blocks that never balance reads the text
        // once, because one scan answers for every opener it met;
        // a deep balanced block and OCaml strings cost their
        // length in the shape reader and the comment reader both.
        // An opener's answer is its own in either order, since a
        // nested block's matching closer isn't the inner one's.
        let text = b"/* /* */ [2] */";
        for order in [[0, 3], [3, 0]] {
            let blocks = BlockCache::default();
            let answers: Vec<Option<usize>> = order
                .iter()
                .map(|at| {
                    scan_block_comment(text, *at, b"/*", b"*/", Some((&blocks, text.len())), true)
                        .closer
                })
                .collect();
            assert_eq!(
                answers,
                if order[0] == 0 {
                    vec![Some(13), Some(6)]
                } else {
                    vec![Some(6), Some(13)]
                }
            );
        }
        // An unbalanced outer opener falls back to the first raw
        // closer behind it in either order too. Jumping a known
        // matched comment whole used to lose that closer, and the
        // deeper spelling separates it from the matching one,
        // which isn't the fallback a fresh scan gives.
        for (text, inner, first_raw, matching) in [
            (&b"/* /* */ [2]"[..], 3, 6, 6),
            (&b"/* /* /* */ */ [2]"[..], 3, 9, 12),
        ] {
            for order in [[0, inner], [inner, 0]] {
                let blocks = BlockCache::default();
                let answers: Vec<Option<usize>> = order
                    .iter()
                    .map(|at| {
                        scan_block_comment(
                            text,
                            *at,
                            b"/*",
                            b"*/",
                            Some((&blocks, text.len())),
                            true,
                        )
                        .closer
                    })
                    .collect();
                assert_eq!(
                    answers,
                    if order[0] == 0 {
                        vec![Some(first_raw), Some(matching)]
                    } else {
                        vec![Some(matching), Some(first_raw)]
                    }
                );
            }
        }
        for text in [
            format!("{}[1]", "/* /* */ x ".repeat(8_000)),
            format!(
                "{}{} [1] both papers",
                "/*".repeat(8_000),
                "*/".repeat(8_000)
            ),
            format!("{}[1] both papers", "(* \"*)\" *) ".repeat(8_000)),
            format!("a: [1] /* /*{}*/ */", "a: [1] /*x ".repeat(4_000)),
        ] {
            let mut work = 0;
            let _ = shape_work(text.as_bytes(), &mut work);
            assert!(
                work <= text.len() * 8,
                "shape: {} bytes cost {work} examined",
                text.len()
            );
            let mut work = 0;
            let _ = comment_spans_work(&text, &mut work);
            assert!(
                work <= text.len() * 8,
                "spans: {} bytes cost {work} examined",
                text.len()
            );
        }
        let text = format!("[x, {}, 1]", "/* /* */ x ".repeat(8_000));
        let mut work = 0;
        assert!(!opening_container_number_work(text.as_bytes(), &mut work));
        assert!(
            work <= text.len() * 8,
            "walk: {} bytes cost {work} examined",
            text.len()
        );
    }

    /// A range, a dollar amount, an elision in front of a
    /// possessive and an address the host test didn't know don't
    /// hide the number. The boundaries are characters rather than
    /// bytes, so a microsecond duration costs what a millisecond
    /// doesn't, and a string or a real comment keeps its answer in
    /// either direction.
    #[test]
    fn a_range_money_and_an_international_address_dont_hide_the_number() {
        let sliver = format!("17976931348623157{}", "0".repeat(292));
        let below = format!("17976931348623156{}", "0".repeat(292));
        let mut refuse = vec![
            "[x, 1..1e999]".to_string(),
            "[range 1..1e999]".into(),
            "[...1e999]".into(),
            "[..1e999]".into(),
            "[1...1e999]".into(),
            "[x, 1..-1e999]".into(),
            "[x, a..1e999]".into(),
            "[costs $1e999]".into(),
            "[x, $$1e999]".into(),
            "[x, $-1e999]".into(),
            "[x, €1e999]".into(),
            format!("[x, 1..{sliver}]"),
            format!("[x, ${sliver}]"),
            "[x, 1_000e999]".into(),
            "[x, 1e999_000]".into(),
            format!("[x, 0b{}]", "1".repeat(1_100)),
            format!("[x, 0o{}]", "7".repeat(400)),
            "[x, 'tis, 1e999, users']".into(),
            "[rock 'n roll, 1e999, dogs']".into(),
            "[x, 'cause, 1e999, users']".into(),
            "[x, '90s, 1e999, users']".into(),
            "[x, 'tis 1e999 users']".into(),
            "[x, 'tis, 1e999, can't, users']".into(),
            "[x, ‘tis, 1e999, users’]".into(),
            "[x, u's, 1e999, users']".into(),
            "[x, f's, 1e999, users']".into(),
            "[x, 'em, 1e999, dogs']".into(),
            "[x, 'ello, 1e999, users']".into(),
            "[x, //café.com, 1e999]".into(),
            "[x, //münchen.de, 1e999]".into(),
            "[x, //中文.com, 1e999]".into(),
            "[x, //intranet, 1e999]".into(),
            "[x, //user@e.com, 1e999]".into(),
            "[x, //user:pass@e.com, 1e999]".into(),
            "[x, //user@intranet, 1e999]".into(),
            "[x, //example., 1e999]".into(),
            "[x, //a_b, 1e999]".into(),
            "[x, //e%2Ecom, 1e999]".into(),
            "[x, ///e.com, 1e999]".into(),
            "[a///b, 1e999]".into(),
            "[a////b, 1e999]".into(),
            "[https://e.com/(a)/*, 1e999]".into(),
            "[https://e.com/[a]/*, 1e999]".into(),
            "[https://e.com/{id}/*, 1e999]".into(),
            "[https://[::1]/x/*, 1e999]".into(),
            "[https://en.example.org/wiki/Token_(computing)#See_also, 1e999]".into(),
            // A fraction and a binary exponent belong to a base
            // literal, underscores go where Rust allows them, and
            // an emoji domain is an authority with its sequences
            // kept whole.
            "[x, 0x1p9999]".into(),
            "[x, 0x1.8p9999]".into(),
            "[x, 0x1.8p+9999]".into(),
            "[x, 0X1P9999]".into(),
            "[x, 0x1_8.8_8p9_999]".into(),
            "[x, 0x__1p9999]".into(),
            "[x, 0x.8p9999]".into(),
            "[x, 0x1.p9999]".into(),
            "[x, -0x1p9999]".into(),
            "[x, 0b1.1p9999]".into(),
            "[x, 0o7.7p9999]".into(),
            "[x, 0x1.fffffffffffff8p1023]".into(),
            "[x, 0x1p1024]".into(),
            "[x, 1__000e999]".into(),
            "[x, 1_e999]".into(),
            "[x, 1e_999]".into(),
            "[x, 1e+_999]".into(),
            "[x, 1e999_]".into(),
            "[x, 1_.5e999]".into(),
            "[x, //😀.com, 1e999]".into(),
            "[x, //😀, 1e999]".into(),
            "[x, //😀.com:8080/x, 1e999]".into(),
            "[x, //user@😀.com, 1e999]".into(),
            "[x, //😀@e.com, 1e999]".into(),
            "[x, //👩\u{200d}💻.com/*, 1e999]".into(),
            "[https://👩\u{200d}💻.com/*, 1e999]".into(),
            "[x, //🇺🇸.com, 1e999]".into(),
            "[x, //🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}.com, 1e999]".into(),
            "[x, //👍🏽.com, 1e999]".into(),
            "[x, //1\u{fe0f}\u{20e3}.com, 1e999]".into(),
            "[x, //xn--e28h.com, 1e999]".into(),
            "[x, //a😀b.com, 1e999]".into(),
            "[x, //☰.com, 1e999]".into(),
            "[x,\u{3164}1e999]".into(),
            "[x,\u{115f}1e999]".into(),
            "[x,\u{ffa0}1e999]".into(),
            "[x,\u{13441}1e999]".into(),
            "[x, 1e999\u{3164}]".into(),
        ];
        refuse.push("[x, 'quoted', 1e999]".into());
        for body in &refuse {
            assert!(
                opening_container_number_out_of_range(body.as_bytes()),
                "{body:.80}"
            );
        }
        for body in [
            "[x, 1..2]".to_string(),
            "[x, v1..v2]".into(),
            "[x, 1.2.3]".into(),
            "[x.1e999]".into(),
            "[x, $5]".into(),
            format!("[x, 1..{below}]"),
            format!("[x, ${below}]"),
            "[x, 1e999µs]".into(),
            "[x, 1e999ms]".into(),
            "[x, 1e999é]".into(),
            "[x, é1e999]".into(),
            "[x, 1_000]".into(),
            "[x, 0b1010]".into(),
            "[x, 0o777]".into(),
            "[x, 'a, 1e999, b']".into(),
            "[x, '1e999 don't']".into(),
            "[x, 'the 1e999 users']".into(),
            "[x, 'tis 1e999 today']".into(),
            "[x, f'1e999']".into(),
            "[x, ‘a ‘1e999’ b’]".into(),
            "[x, //note 1e999\n1]".into(),
            "[x, // 1e999\n1]".into(),
            "[x, //-e.com, 1e999]".into(),
            "[https://e.com/(a), /*1e999*/, 1]".into(),
            "[x, https://e.com), /*1e999*/, 1]".into(),
            "[x, /* 1e999 */ 1]".into(),
            "[x, /* /* 1e999 */ */, 1]".into(),
            "[x, /* /* c */ 1e999 */, 1]".into(),
            "[x, 0x10]".into(),
            "[x, 0x1.8p3]".into(),
            "[x, 0x1.8]".into(),
            "[x, 0x1p-9999]".into(),
            "[x, 0x0p9999]".into(),
            "[x, 0x1.fffffffffffffp1023]".into(),
            "[x, 0x1.8.3]".into(),
            "[192.168.1.1]".into(),
            "[x, 0x1p9999ms]".into(),
            "[x, 1e999_ms]".into(),
            "[x, _1e999]".into(),
            "[x, 1._5e999]".into(),
            "[x, //😀 note 1e999\n1]".into(),
            "[x, //👩\u{200d}💻 note 1e999\n1]".into(),
            "[x, //€.com, 1e999]".into(),
            "[x, //∑.com, 1e999]".into(),
            "[x, //←.com, 1e999]".into(),
            "[x, //—.com, 1e999]".into(),
        ] {
            assert!(
                !opening_container_number_out_of_range(body.as_bytes()),
                "{body:.80}"
            );
        }
        // The stated prices where a quote or an angle bracket ends
        // an address no address spells unencoded.
        for body in [
            "[https://e.com/'a'/*, 1e999]",
            "[https://e.com/<a>/*, 1e999]",
        ] {
            assert!(
                !opening_container_number_out_of_range(body.as_bytes()),
                "{body}"
            );
        }
    }

    /// The shape reader knows the shared boundary's whole marker
    /// list in front of a document and between documents, with a
    /// carriage return ending a line comment the way the walk's
    /// interior already did. A label in any marker still frees a
    /// plain or loose container, and only `#` and an HTML comment
    /// keep the heading bargain.
    #[test]
    fn the_shape_reader_knows_every_comment_marker() {
        for body in [
            "% note\n[1e999]",
            "%% note\n[1e999]",
            "(* note *) [1e999]",
            "---\n[1e999]",
            "--- note\n[1e999]",
            "--note\n[1e999]",
            "// t\r[1e999]",
            "# t\r[1e999]",
            "; t\r[1e999]",
            "-- t\r[1e999]",
            "% t\r[1e999]",
            "% t\n\n[1e999]",
            "(*t*)\n\n[1e999]",
            "\u{2028}[x, 1e999]",
            "\u{200c}[x, 1e999]",
            "\u{85}[x, 1e999]",
            // Nested blocks end at their matching closer, an
            // unbalanced one at its first, and an OCaml string
            // inside a comment is a string.
            "(* (* c *) *) [1e999]",
            "/* /* c */ */ [1e999]",
            "(* (* (* *) *) *) [1e999]",
            "(* (* c *) [1e999]",
            "/* /* c */ [1e999]",
            "(* \"*)\" *) [1e999]",
            "(* {| *) |} *) [1e999]",
            "(* {id| *) |id} *) [1e999]",
            "(* '\"' *) [1e999]",
            "(* \"unclosed *) [1e999]",
        ] {
            assert!(
                opening_container_number_out_of_range(body.as_bytes()),
                "{body:?}"
            );
        }
        for body in [
            "% c\n{\"a\":1,}",
            "(*c*) {\"a\":1,}",
            "---\n{\"a\":1,}",
            "--note\n{\"a\":1,}",
            "//c\r{\"a\":1,}",
            "[1] % c\n[2]",
            "[1] (*c*) [2]",
            "[1] --- x\n[2]",
            "[1] --note\n[2]",
            "[1] //c\r[2]",
            "[1] #c\r[2]",
            "[1] % c\n2",
            "[1] (*c*) 2",
            "{'a':1} % c\n[2]",
            "[1] (* (*c*) *) [2]",
            "[1] /* /*c*/ */ [2]",
            "[1] (* (* *) [2]",
            "(* (* c *) *) {\"a\":1,}",
            "{\"a\":1,} (* (* *) *)",
            "[0x1.8p3]",
            "[1_000]",
            "[0b101]",
        ] {
            assert!(looks_like_json(body.as_bytes()), "{body:?}");
            assert!(
                api_field_file_credential(body.as_bytes()).is_some(),
                "{body:?}"
            );
        }
        for body in [
            "{'a': 1} % note",
            "{'a': 1} (* note *)",
            "{'a':1}%tight",
            "{'a':1}(*tight*)",
            "% a\n{'a':1} % b",
            "(*a*) {'a':1} (*b*)",
            "[1] % [2]\n",
            "[1] (* [2] *)",
            "# t\n\n[1e999]",
            "# t\r\r[1e999]",
            "# t\r\n\r\n[1e999]",
            "[1] [2] both papers agree",
            "(* (*c*) *) [1] both papers",
            "[1] /* /*c*/ */ # a note",
            // The stated prices: HTML comments don't nest, a
            // stray or mismatched closer is prose, and a block
            // with no closer holds the rest of the text.
            "<!-- <!-- c --> --> [1e999]",
            "[1] <!-- <!--c--> --> [2]",
            "(* /* *) */ [1e999]",
            "/* (* */ *) [1e999]",
            "(* *) *) [1e999]",
            "/* \"*/\" [1e999]",
            "[0x1.8p3] # a note",
        ] {
            assert!(!looks_like_json(body.as_bytes()), "{body:?}");
        }
        assert!(!opening_container_number_out_of_range(b"(* [1e999]"));
        assert!(!opening_container_number_out_of_range(
            b"<!-- <!-- c --> --> [1e999]"
        ));
        assert!(!opening_container_number_out_of_range(b"# t\r\r[1e999]"));
        // `--` is a flag only behind a program the line already
        // named; the order is the rule, in the shared reader the
        // call and both scrubbers use.
        assert!(comment_spans("curl --url https://e.com/x?sha=abc123456").is_empty());
        assert_eq!(
            comment_spans("--url https://e.com/x?sha=abc123456 curl").len(),
            1
        );
        assert!(comment_spans("[a///b, 1]").is_empty());
    }

    /// A fence in a blockquote or a list is still a fence, and a
    /// strict container a line opens with answers for its strings
    /// wherever the line stands. The bare container in a fence was
    /// nobody's value, which is what let its stringified token
    /// travel where `Log:` in front of it refused; only the shape
    /// stands down inside a fence, in any margin Markdown writes.
    #[test]
    fn a_quoted_or_listed_fence_is_still_a_fence() {
        let fake = "FAKE-SYNTH-123456";
        let wrapped = |doc: &str| format!("{{\"body\":{}}}", serde_json::to_string(doc).unwrap());
        for doc in [
            "> ```\n> Log: {\"a\":1,} x\n> ```",
            "- ```\n  Log: {\"a\":1,} x\n  ```",
            "1. ```\n   Log: {\"a\":1,} x\n   ```",
            "> > ```\n> > Log: {\"a\":1,} x\n> > ```",
            "- - ```\n    Log: {\"a\":1,} x\n    ```",
            "> ~~~\n> Log: {\"a\":1,} x\n> ~~~",
            "* ```python\n  x = {'a': 1}\n  ```",
            "\u{a0}```\nLog: {\"a\":1,} x\n```",
            "```\n> ```\nLog: {\"a\":1,} x\n```",
            "```\n{\"a\":1,}\n```",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(
                api_input_credential(wrapped(doc).as_bytes()),
                None,
                "{doc:?}"
            );
        }
        for doc in [
            format!("```\n[\"{{\\\"token\\\":\\\"{fake}\\\"}}\"] # note\n```"),
            format!("```\n[\"{{\\\"token\\\":\\\"{fake}\\\"}}\"]\n```"),
            format!("# t\n\n[\"{{\\\"token\\\":\\\"{fake}\\\"}}\"]"),
            format!("text\n\n[\"{{\\\"token\\\":\\\"{fake}\\\"}}\"] # n"),
            format!("> [\"{{\\\"token\\\":\\\"{fake}\\\"}}\"]"),
            format!("- [\"{{\\\"token\\\":\\\"{fake}\\\"}}\"]"),
            format!("```\n[1] [\"{{\\\"token\\\":\\\"{fake}\\\"}}\"]\n```"),
            format!("> ```\n> token: {fake}\n> ```"),
            format!("- ```\n  token: {fake}\n  ```"),
            "> ```\n> Log: {\"a\":1,} x\n> ```\nLog: {\"a\":1,} y".into(),
            "- ```\n  Log: {\"a\":1,} x\n  ```\nLog: {\"a\":1,} y".into(),
            "text\n    ```\nLog: {\"a\":1,} x\n    ```".into(),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(api_input_credential(doc.as_bytes()).is_some(), "{doc:?}");
            assert!(
                api_input_credential(wrapped(&doc).as_bytes()).is_some(),
                "{doc:?}"
            );
        }
        // The bare escaped string keeps its named limit, and a
        // loose mapping's quoted value meets the line reader where
        // a loose array's strings aren't inspected as strings.
        let bare = format!("```\n\"{{\\\"token\\\": \\\"{fake}\\\"}}\"\n```");
        assert_eq!(api_field_file_credential(bare.as_bytes()), None);
        assert!(api_field_file_credential(b"{'a':'[1e999]'} # note").is_some());
        assert!(api_field_file_credential(b"{'a':'[1,2,]'} # note").is_some());
        assert_eq!(api_field_file_credential(b"['[1e999]'] # note"), None);
    }

    /// One spacing definition, the bound left to targets, and the
    /// canonical text one character from the last round's cases.
    #[test]
    fn spacing_bound_and_canonical_prose_answer() {
        let fake = "FAKE-SYNTH-123456";
        for u in [
            '\u{200b}',
            '\u{feff}',
            '\u{00ad}',
            '\u{200c}',
            '\u{200d}',
            '\u{2060}',
            '\u{202a}',
            '\u{202e}',
            '\u{3164}',
            '\u{180b}',
            '\u{180f}',
            '\u{034f}',
            '\u{061c}',
            '\u{2800}',
            '\u{115f}',
            '\u{ffa0}',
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
        ] {
            for doc in [
                format!("Bearer{u}{fake}\n"),
                format!("basic{u}{fake}\n"),
                format!("mutual{u}{fake}\n"),
                format!("token{u}: {fake}\n"),
            ] {
                assert!(
                    api_field_file_credential(doc.as_bytes()).is_some(),
                    "{doc:?}"
                );
                assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
            }
        }
        for esc in ["%20", "%09", "%0A", "%0D"] {
            assert!(
                credential_header(&format!("Accept: Bearer{esc}{fake}")).is_some(),
                "{esc}"
            );
            let doc = format!("Bearer{esc}{fake}\n");
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        assert!(target_credential(&format!("user?x=Bearer {fake}"), "octocat").is_some());
        assert!(target_credential(&format!("user?x=Bearer%20{fake}"), "octocat").is_some());
        assert_eq!(target_credential("user?x=oauth%20flows", "octocat"), None);
        // The bound is a target's, and its turn is byte-exact.
        let v = format!("token=\"\"{}{fake}", " ".repeat(1022));
        assert!(credential_header(&format!("Accept: {v}")).is_some());
        assert!(password_or_parameter_credential(&v).is_some());
        assert_eq!(target_credential(&format!("user?{v}"), "octocat"), None);
        assert!(target_credential(
            &format!("user?token=\"\"{}\u{e9}{fake}", " ".repeat(1021)),
            "octocat"
        )
        .is_some());
        assert!(target_credential(
            &format!("user?token=\"\"{}\u{20ac}{fake}", " ".repeat(1020)),
            "octocat"
        )
        .is_some());
        assert_eq!(
            target_credential(
                &format!("user?token=\"\"{}\u{e9}{fake}", " ".repeat(1022)),
                "octocat"
            ),
            None
        );
        for doc in [
            "oauth 2.0 flows\n", "note: oauth 2.0 flows\n", "kerberos 5 tickets\n",
            "ntlm v2 hashes\n", "basic 401 errors\n", "digest sha-256\n", "oauth flows:\n",
            "jwt tokens/claims\n", "basic (checks)\n", "basic checks\u{2014}fast\n", "basic caf\u{e9}\n",
            "token: $TOKEN python3 --version\n", "token: $TOKEN python3 script.py\n",
            "token: $TOKEN curl --http1.1 https://e.com/a\n", "token: $TOKEN curl --tlsv1.3 https://e.com/a\n",
            "token: $TOKEN docker run python:3.12\n", "token: $TOKEN docker run node:20\n",
            "token: $TOKEN docker run ubuntu:22.04\n", "token: expired on ubuntu22\n",
            "token: $TOKEN ssh -o StrictHostKeyChecking=no host\n",
            "token: $TOKEN make --jobs=4, sha: abc123456\n",
            "token: $TOKEN gpg --keyserver hkps://keys.example.com\n",
            "token: %TOKEN%, sha: abc123456\n", "Bearer %TOKEN% https://e.com/x?sha=abc123456\n",
            "session2_count: 3\n", "secret2_name: x\n", "auth2_status: ok\n", "signingDepartment: x\n",
            "x: `Bearer ${process.env.TOKEN}`\n", "x: f\"Bearer {os.environ['TOKEN']}\"\n",
            "x: 'Bearer ' + vault.read('token')\n", "x: 'Basic ' + base64.b64encode(creds)\n",
            "curl --header \"Authorization: Bearer $TOKEN\" --url https://api.example.com/x?sha=abc123456\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }
        for doc in [
            "x: Token hunter\n".to_string(),
            "x: TOKEN hunter\n".into(),
            "x=Token hunter\n".into(),
            "note: Token tomorrow\n".into(),
            format!("oauth 2.0 {fake}\n"),
            format!("token: $TOKEN python3 {fake}\n"),
            format!("token: expired % old, x: {fake}\n"),
            format!("x: 'Basic ' + base64.b64encode('{fake}')\n"),
            "oauth dXNlcjpwYXNz\n".into(),
            "Basic 401 errors\n".into(),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        assert!(credential_header("Accept: oauth 2.0 flows").is_some());
        // The whole-text scheme question stops at the value's
        // line. A decoded newline in the gap still joins a scheme
        // to its value, and a folded Digest answers whole, while
        // ordinary work doesn't refuse for a hash under it.
        for doc in [
            "oauth 2.0 flows\nThe commit is abc123456.\n",
            "basic checks\ncommit abc123456\n",
            "Bearer $TOKEN\nsha: abc123456\n",
            "Digest realm=\"x\",\n algorithm=SHA-256\n",
            "oauth flows,\nsha: abc123456\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert_eq!(api_input_credential(doc.as_bytes()), None, "{doc:?}");
        }
        for doc in [
            format!("Bearer\n{fake}\n"),
            format!("Bearer%0A{fake}\n"),
            format!("Digest username=\"u\",\n response=\"{fake}\"\n"),
            format!("Bearer $TOKEN \\\n x: {fake}\n"),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            assert!(!strip_credentials(&doc).contains(fake), "{doc:?}");
        }
        // One parameter or header value isn't a config line, so
        // its decoded newlines don't end it.
        assert!(credential_header(&format!("Accept: Bearer $TOKEN%0A{fake}")).is_some());
        assert!(target_credential(&format!("user?x=Bearer $TOKEN%0A{fake}"), "octocat").is_some());
        for name in [
            "APPS_DIR",
            "PROGRAMS_DIR",
            "SOFTWARE_DIR",
            "SERVICES_DIR",
            "INSTALL_DIR",
            "VENV_DIR",
            "CLASSES_DIR",
            "JARS_DIR",
            "FUNCTIONS_DIR",
            "MACROS_DIR",
            "KEYS_DIR",
            "SECRETS_DIR",
            "CREDENTIALS_DIR",
            "GEMS_DIR2",
            "TOOL_HOME2",
            "FOO_TOOLS",
            "FOO_CODE",
            "TOOLS",
            "GEMS",
        ] {
            assert!(per_call_child_variable(name), "{name}");
        }
        for name in ["SOURCE_DIR", "BUILD_DIR", "TARGET_DIR", "DATA_DIR"] {
            assert!(!per_call_child_variable(name), "{name}");
        }
    }
    /// The scrubbers split words in the shared spacing, a target's
    /// query goes whole, both sides of an atom's punctuation
    /// answer, and a query's `+` is a space where a query stands.
    /// This test carries field files, headers, targets and the
    /// scrubber itself; the command routes stand in `cli.rs`, and
    /// title, gist, workflow and recover routes rest on probes.
    #[test]
    fn spacing_atoms_and_query_plus_answer_in_the_readers() {
        let fake = "FAKE-SYNTH-123456";
        let b64 = "dXNlcjpwYXNz";
        // Every spacing spelling the predicate knows, behind a
        // name, a scheme and a target query. NUL stands aside
        // because neither an argument nor these texts can carry
        // one to the readers.
        let spacing: Vec<char> = (0..=0x10ffff)
            .filter_map(char::from_u32)
            .filter(|c| spacing_char(*c) && *c != '\0')
            .collect();
        assert!(spacing.len() > 400, "{}", spacing.len());
        for u in spacing {
            let named = format!("token{u}{fake}\n");
            assert!(
                api_field_file_credential(named.as_bytes()).is_some(),
                "U+{:04X}",
                u as u32
            );
            for text in [
                named.clone(),
                format!("Bearer{u}{fake}"),
                format!("https://github.com/o/r?x=Bearer{u}{fake}"),
                format!("https://github.com/o/r?x=hello{u}{fake}"),
            ] {
                let clean = strip_credentials(&text);
                assert!(!clean.contains(fake), "U+{:04X}: {clean:?}", u as u32);
                assert_eq!(strip_credentials(&clean), clean, "U+{:04X}", u as u32);
            }
            assert!(
                target_credential(
                    &format!("https://github.com/o/r?x=Bearer{u}{fake}"),
                    "octocat"
                )
                .is_some(),
                "U+{:04X}",
                u as u32
            );
        }
        // The named formats beside the bare name, and userinfo
        // whose `@` stands behind the spacing.
        for u in [
            ' ', '\t', '\u{200b}', '\u{202a}', '\u{180b}', '\u{3164}', '\x01', '\x7f',
        ] {
            for text in [
                format!("machine h login u password{u}{fake}"),
                format!("ENV token{u}{fake}"),
                format!("curl{u}-u user:{fake}"),
                format!("https://user:FAKE{u}SYNTH123456@github.com/o/r"),
                format!("https://github.com/o/r?x=Digest{u}realm=\"r\",{u}response=\"{fake}\""),
                format!("export{u}TOKEN=hunter"),
            ] {
                let clean = strip_credentials(&text);
                assert!(
                    !clean.contains(fake) && !clean.contains("SYNTH") && !clean.contains("hunter"),
                    "{text:?} -> {clean:?}"
                );
            }
        }
        // Ordinary text keeps its spacing and its words; a query
        // or fragment costs the rest of its own text, which is
        // the price of taking it whole.
        for text in [
            "hello\u{200b}world again",
            "bidi \u{202a}hello\u{202c} world",
            "hangul \u{3164} blank",
            "family \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} photo",
            "issue #123, C#, and what changed?",
            "the stored token has a shape",
            "https://e.com/x see example.com please",
        ] {
            assert_eq!(strip_credentials(text), text, "{text:?}");
        }
        assert_eq!(
            strip_credentials("see https://e.com/a?x=1 and details please"),
            "see https://e.com/a"
        );
        assert_eq!(
            strip_credentials("see https://e.com/a#section and details please"),
            "see https://e.com/a"
        );
        // Both sides of the punctuation, in a trailing seat, a
        // comment, a header and behind a comma that would
        // otherwise invent a field for a shaped key.
        for doc in [
            format!("token: $TOKEN python3 {fake}:20\n"),
            format!("token: $TOKEN docker run {fake}:3.12\n"),
            format!("token: expired {fake}=no\n"),
            "token: expired abc123456:20\n".to_string(),
            format!("oauth 2.0 {fake}:20\n"),
            format!("token: expired # {fake}:20\n"),
            format!("token: expired, {fake}:20\n"),
            format!("token: expired, \"{fake}\": 20\n"),
            format!("token=expired,{fake}=no\n"),
            "token: expired syntheticsecret1.2\n".to_string(),
            "token: expired abc-defghij1.2\n".to_string(),
            format!("token: expired {fake}.json\n"),
            format!("token: expired python:{fake}\n"),
            format!("oauth 2.0 {b64}\n"),
            format!("oauth flows {b64}\n"),
            format!("basic caf\u{e9} {b64}\n"),
            format!("token: expired {b64}\n"),
            format!("Bearer $TOKEN {b64}\n"),
            format!("token: expired # {b64}\n"),
            format!("token flows {fake}\n"),
            format!("token flows {b64}\n"),
            "token: expired python123456\n".to_string(),
            "token: expired hunter123\n".to_string(),
            "token: expired abc123\n".to_string(),
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
            let clean = strip_credentials(&doc);
            assert!(
                !clean.contains(fake) && !clean.contains(b64),
                "{doc:?} -> {clean:?}"
            );
        }
        for header in [
            format!("Accept: token: expired # {fake}:20"),
            format!("Accept: token: expired # {b64}"),
            "Accept: basic \u{3b5}\u{3bb}\u{3bb}\u{3b7}\u{3bd}\u{3b9}\u{3ba}\u{3ac}".to_string(),
        ] {
            assert!(credential_header(&header).is_some(), "{header:?}");
        }
        // A shaped or base64 value behind every lowercase scheme,
        // first word and trailing word alike, with the record
        // clean beside the call.
        for scheme in AUTH_SCHEMES {
            assert_eq!(
                api_field_file_credential(format!("{scheme} tomorrow\n").as_bytes()),
                None,
                "{scheme}"
            );
            for doc in [
                format!("{scheme} {fake}\n"),
                format!("{scheme} {b64}\n"),
                format!("{scheme} flows {fake}\n"),
                format!("{scheme} flows {b64}\n"),
            ] {
                assert!(
                    api_field_file_credential(doc.as_bytes()).is_some(),
                    "{doc:?}"
                );
                let clean = strip_credentials(&doc);
                assert!(
                    !clean.contains(fake) && !clean.contains(b64),
                    "{doc:?} -> {clean:?}"
                );
            }
        }
        // Ordinary shapes, beside a status and behind a listed
        // program, with the shaped neighbours above refusing.
        for doc in [
            "token: $TOKEN docker run python:3.12-slim\n",
            "token: $TOKEN docker run node:20-alpine\n",
            "token: $TOKEN docker run redis:7.2-alpine\n",
            "token: $TOKEN docker run postgres:16.2-alpine3.19\n",
            "token: $TOKEN docker run python:3.12.4-slim-bookworm\n",
            "token: $TOKEN python3 script2.py\n",
            "token: $TOKEN python3 test123.py\n",
            "token: $TOKEN curl --socks5 host https://e.com/a\n",
            "token: $TOKEN curl --output=response2024.json https://e.com/a\n",
            "token: $TOKEN tar --file=backup2024.tar .\n",
            "token: $TOKEN helm install chart-1.2.3\n",
            "token: expired openssl3\n",
            "token: expired sqlite3\n",
            "token: expired x86_64\n",
            "token: expired aarch64\n",
            "token: expired sha-256\n",
            "token: expired, sha: abc123456\n",
            "token: expired GitHubActions\n",
            "token: expired PostgreSQL\n",
            // A known runtime with its release glued on, which
            // the distribution list these shapes replaced had
            // always run.
            "token: expired on ubuntu2204\n",
            "token: expired on ubuntu2404\n",
            "token: $TOKEN python312 script2.py\n",
            "token: expired alpine319 kubectl129 nginx125\n",
            "token: expired golang121 ruby321 macos140\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
        }
        // Unhyphenated families run as prose in a field and stay
        // strict in a header and behind a capital.
        for doc in [
            "jwt hs256 tokens\n",
            "jwt rs256 tokens\n",
            "digest sha256 hashes\n",
            "digest md5 hashes\n",
            "basic utf8\n",
            "kerberos krb5 tickets\n",
            "ntlm ntlmv2 hashes\n",
            "oauth 2.0\u{2014}flows\n",
            "basic checks\u{2014}fast\n",
            "jwt HS256 tokens\n",
            "basic base64 encoding\n",
            "basic x509 certificates\n",
        ] {
            assert_eq!(api_field_file_credential(doc.as_bytes()), None, "{doc:?}");
            assert!(
                credential_header(&format!("Accept: {}", doc.trim())).is_some(),
                "{doc:?}"
            );
        }
        for doc in [
            "Jwt hs256 tokens\n",
            "Basic utf8\n",
            "Digest sha256 hashes\n",
            "x: Token hunter\n",
        ] {
            assert!(
                api_field_file_credential(doc.as_bytes()).is_some(),
                "{doc:?}"
            );
        }
        // A query's `+` is a space, and only a query's: the path,
        // matrix, fragment and header seats keep theirs.
        for target in [
            format!("user?x=Bearer+{fake}"),
            format!("search/issues?q=Bearer+{fake}"),
            format!("https://github.com/o/r?x=Bearer+{fake}"),
            format!("user?x=token+{fake}"),
            format!("user?x=Digest+realm=\"r\",+response=\"{fake}\""),
            format!("user?x=1;y=Bearer+{fake}"),
            format!("user?x=oauth+flows+{b64}"),
            format!("user?x=Bearer%2B{fake}"),
        ] {
            assert!(
                target_credential(&target, "octocat").is_some(),
                "{target:?}"
            );
            assert!(!strip_credentials(&target).contains(fake), "{target:?}");
        }
        for target in [
            format!("user#x=Bearer+{fake}"),
            format!("user#frag?x=Bearer+{fake}"),
            format!("repos/o/Bearer+{fake}"),
            format!("user;x=Bearer+{fake}"),
            "user?x=oauth+flows".to_string(),
            "user?x=oauth+2.0+flows".to_string(),
            "search/issues?q=hello+world".to_string(),
            "search/issues?q=C%2B%2B+templates".to_string(),
        ] {
            assert_eq!(target_credential(&target, "octocat"), None, "{target:?}");
        }
        assert_eq!(credential_header(&format!("Accept: Bearer+{fake}")), None);
        assert!(credential_header(&format!("Accept: https://e.com/x?y=Bearer+{fake}")).is_some());
        assert_eq!(
            api_field_file_credential(format!("q=Bearer+{fake}\n").as_bytes()),
            None
        );
        assert!(api_field_file_credential(
            format!("x: https://e.com/y?z=Bearer+{fake}\n").as_bytes()
        )
        .is_some());
    }
}
