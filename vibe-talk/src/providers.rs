//! Several chat providers behind the one [`ChatClient`] the rest of the server speaks to.
//!
//! A deployment may read Discord, a Discord-compatible bridge for another service, and Slack from
//! one running instance. Every channel belongs to exactly one configured provider, so every
//! channel-scoped call is routed to the provider that owns the channel. The few calls that name no
//! channel are answered as follows:
//!
//! * **Registration** asks each provider whether it recognises the pasted reference
//!   ([`ChatClient::claims_source`]). A provider that is certain wins; otherwise the only provider
//!   that might accept it is used; otherwise the operator must say which, by writing the
//!   provider's key and a colon in front of the reference (`gchat:spaces/AAA`).
//! * **Discovery** lists each discovery-capable provider in turn behind one opaque cursor.
//! * **Identity and capability questions** are answered for the whole deployment as "any provider
//!   can", and per provider through [`ChatRouter::entries`] for the page to use per channel.
//!
//! A deployment with one provider is a router with one entry, so it behaves exactly as it did
//! before multi-provider support existed: every call reaches that provider whatever the channel.
//!
//! Every provider's client is wrapped in a [`ProfiledClient`] as the router is built, so each
//! operation is timed whoever calls it, including the live poller, which holds a provider's
//! client directly. `#208 persistent-cache`; see [`crate::upstream_profile`]. The same wrapper
//! reports each outcome to the router's one [`AccessWatch`] ([`ChatRouter::access`]), which the
//! message cache listens to while one is open: see [`crate::cache::access`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use crate::cache::access::AccessWatch;
use crate::chat::{ChatClient, ChatError, ChatIdentity, RegisteredChannel, SourceClaim};
use crate::config::{Config, ProviderKind};
use crate::model::{ChannelId, ChannelInfo, Message, MessageId};
use crate::upstream_profile::{ProfiledClient, UpstreamProfile};

/// One configured provider and the client that reaches it.
pub struct ProviderEntry {
    /// The key channels use to name this provider in configuration.
    pub key: String,
    /// The namespace recorded beside channels this provider registered.
    pub namespace: String,
    /// The client for this provider. Inside a [`ChatRouter`], always a [`ProfiledClient`] around
    /// the client the entry was built with.
    pub client: Arc<dyn ChatClient>,
    /// This provider's live poll interval in seconds, `0` when it is not polled.
    pub live_poll_seconds: u64,
}

impl std::fmt::Debug for ProviderEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderEntry")
            .field("key", &self.key)
            .field("namespace", &self.namespace)
            .field("provider", &self.client.provider_name())
            .field("live_poll_seconds", &self.live_poll_seconds)
            .finish()
    }
}

/// Routes every channel-scoped call to the provider that owns the channel.
pub struct ChatRouter {
    // `#1843 vibe-talk-discuss-uncovered-messages-line`: the in-memory fake
    // backend, where this router serves one (test instances only), so a
    // browser walk can seed non-owner messages through the seed route.
    fake: Option<Arc<crate::discord::fake::FakeDiscord>>,
    entries: Vec<ProviderEntry>,
    discord_gateways: BTreeSet<String>,
    default: Option<usize>,
    routes: RwLock<BTreeMap<ChannelId, usize>>,
    display_name: String,
    profile: Arc<UpstreamProfile>,
    access: Arc<AccessWatch>,
}

impl std::fmt::Debug for ChatRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatRouter")
            .field("entries", &self.entries)
            .field("default", &self.default)
            .finish_non_exhaustive()
    }
}

/// The separator between an explicit provider key and the reference it qualifies.
const KEY_SEPARATOR: char = ':';

/// Prefix of a discovery cursor; the provider index and its own cursor follow.
const CURSOR_PREFIX: &str = "p";

impl ChatRouter {
    /// A router over `entries`; channels that name no provider belong to `default_key`.
    ///
    /// Each entry's client is timed into a new [`UpstreamProfile`]; see
    /// [`ChatRouter::with_profile`].
    ///
    /// # Panics
    ///
    /// Panics when `entries` is empty: a deployment always has at least one provider, and the
    /// configuration loader refuses one that does not.
    #[must_use]
    pub fn new(entries: Vec<ProviderEntry>, default_key: Option<&str>) -> Self {
        Self::with_profile(entries, default_key, Arc::new(UpstreamProfile::new()))
    }

    /// [`ChatRouter::new`], timing each entry's client into `profile` under the entry's key, and
    /// reporting each outcome to a new [`AccessWatch`] that nothing listens to yet. The watch reads
    /// no entry's 403 or 404 as a lost channel until told the entry's dialect
    /// ([`AccessWatch::set_dialect`]), as [`ChatRouter::from_config`] tells it for each provider.
    ///
    /// For a builder that hands the same profile to a provider's own client first, as
    /// [`ChatRouter::from_config`] does for Slack's per-call timings.
    ///
    /// # Panics
    ///
    /// As [`ChatRouter::new`].
    #[must_use]
    pub fn with_profile(
        mut entries: Vec<ProviderEntry>,
        default_key: Option<&str>,
        profile: Arc<UpstreamProfile>,
    ) -> Self {
        assert!(
            !entries.is_empty(),
            "a chat router needs at least one provider"
        );
        let access = Arc::new(AccessWatch::new());
        for entry in &mut entries {
            let recorder = profile.provider(&entry.key, entry.client.provider_name());
            entry.client = Arc::new(ProfiledClient::with_access(
                Arc::clone(&entry.client),
                recorder,
                Arc::clone(&access),
            ));
        }
        let default = match entries.len() {
            1 => Some(0),
            _ => default_key.and_then(|key| entries.iter().position(|entry| entry.key == key)),
        };
        let display_name = join_names(&entries);
        Self {
            fake: None,
            entries,
            discord_gateways: BTreeSet::new(),
            default,
            routes: RwLock::new(BTreeMap::new()),
            display_name,
            profile,
            access,
        }
    }

    /// This router, serving the in-memory fake backend it was built over
    /// (`#1843`): the seed route's handle. Only a test instance built with
    /// `--fake-discord` has one; every real deployment answers None.
    #[must_use]
    pub fn with_fake(mut self, fake: Arc<crate::discord::fake::FakeDiscord>) -> Self {
        self.fake = Some(fake);
        self
    }

    /// Seed one non-owner message into the fake backend (`#1843`), as a test
    /// walk's inject; None where this router serves no fake.
    /// Seed one message through the fake handle, where there is one.
    pub fn seed_fake_message(
        &self,
        channel: &crate::model::ChannelId,
        author: &str,
        text: &str,
        at_ms: Option<i64>,
    ) -> Option<crate::model::MessageId> {
        let fake = self.fake.as_ref()?;
        Some(match at_ms {
            Some(at) => fake.seed_at(channel, author, text, at),
            None => fake.seed(channel, author, text),
        })
    }

    /// Seed one non-owner message in a named thread of the fake backend
    /// (`#1843`); None where this router serves no fake. `reply_count`, for a
    /// root only, gives it that exact reply count, raised by each reply seeded
    /// in its thread after (`#2385`, [`crate::discord::fake::FakeDiscord::count_thread_replies`]).
    #[allow(clippy::too_many_arguments)]
    pub fn seed_fake_thread_message(
        &self,
        channel: &crate::model::ChannelId,
        author: &str,
        text: &str,
        at_ms: Option<i64>,
        thread_id: &str,
        is_root: bool,
        root_message_id: Option<&crate::model::MessageId>,
        reply_count: Option<u64>,
    ) -> Option<crate::model::MessageId> {
        self.fake.as_ref().map(|fake| {
            let id = fake.seed_thread_at(
                channel,
                author,
                text,
                thread_id,
                is_root,
                root_message_id,
                at_ms,
            );
            if let (true, Some(count)) = (is_root, reply_count) {
                fake.count_thread_replies(&id, count);
            }
            id
        })
    }

    /// Mark a channel of the fake backend as containing only threads (`#2858`), before a
    /// walk seeds into it; false where this router serves no fake.
    pub fn mark_fake_thread_container(&self, channel: &crate::model::ChannelId) -> bool {
        self.fake.as_ref().is_some_and(|fake| {
            fake.mark_thread_container(channel);
            true
        })
    }

    /// A router with a single provider under the legacy key, as every pre-router deployment had:
    /// a Discord-protocol one, whose failures the watch reads as such.
    #[must_use]
    pub fn single(client: Arc<dyn ChatClient>, namespace: &str, live_poll_seconds: u64) -> Self {
        let router = Self::new(
            vec![ProviderEntry {
                key: crate::config::LEGACY_DISCORD_PROVIDER_KEY.to_owned(),
                namespace: namespace.to_owned(),
                client,
                live_poll_seconds,
            }],
            None,
        );
        router.access.set_dialect(
            crate::config::LEGACY_DISCORD_PROVIDER_KEY,
            crate::cache::access::Dialect::DiscordProtocol,
        );
        router
    }

    /// Build every configured provider's client.
    ///
    /// # Errors
    ///
    /// Returns [`ChatError`] when a provider's client cannot be built.
    pub fn from_config(config: &Config) -> Result<Self, ChatError> {
        let profile = Arc::new(UpstreamProfile::new());
        let mut entries = Vec::with_capacity(config.providers.len());
        for provider in &config.providers {
            let client: Arc<dyn ChatClient> = match &provider.kind {
                ProviderKind::Discord(discord) => {
                    Arc::new(crate::discord::http::HttpDiscordClient::new(discord)?)
                }
                ProviderKind::Slack(slack) => Arc::new(
                    crate::slack::HttpSlackClient::new(&crate::slack::SlackConfig {
                        provider_name: provider.name.clone(),
                        api_base: slack.api_base.clone(),
                        token: slack.token.clone(),
                        owner_user_id: slack.owner_user_id.clone(),
                        request_timeout_seconds: slack.request_timeout_seconds,
                        channel_registration: slack.channel_registration,
                        registered_channels_writable: slack.registered_channels_writable,
                        channel_discovery: slack.channel_discovery,
                        upstream_clear: slack.upstream_clear,
                        max_post_chars: slack.max_post_chars,
                        max_post_bytes: slack.max_post_bytes,
                        workspace_url: slack.workspace_url.clone(),
                    })?
                    .with_calls_per_minute(&slack.calls_per_minute)
                    .with_shim_profile(profile.provider(&provider.key, &provider.name)),
                ),
            };
            entries.push(ProviderEntry {
                key: provider.key.clone(),
                namespace: provider.namespace(),
                client,
                live_poll_seconds: provider.live_poll_seconds,
            });
        }
        let mut router = Self::with_profile(entries, config.default_provider_key(), profile);
        // Each provider's failures are read as its configured kind says it speaks, never as their
        // bodies look: `#208 persistent-cache`, see [`crate::cache::access::Dialect`].
        for provider in &config.providers {
            if matches!(&provider.kind, ProviderKind::Discord(discord)
                if crate::config::is_official_discord_api_base(&discord.api_base))
            {
                router.discord_gateways.insert(provider.key.clone());
            }
            router.access.set_dialect(
                &provider.key,
                crate::cache::access::Dialect::of(&provider.kind),
            );
        }
        router.replace_routes(&config.channels);
        for entry in router.entries() {
            if let Some(first) = router.namespace_owner_before(&entry.key) {
                tracing::warn!(
                    provider = %entry.key,
                    shares_with = %first.key,
                    "two chat providers share one API base; channels for the later one can be \
                     listed in the configuration file, but not added from the app (#356 \
                     provider-namespace-per-key)"
                );
            }
        }
        Ok(router)
    }

    /// Whether this router uses a real Discord Gateway for the named provider.
    #[must_use]
    pub fn uses_discord_gateway(&self, key: &str) -> bool {
        self.discord_gateways.contains(key)
    }

    /// How long each provider's operations and calls have taken, in numbers only.
    #[must_use]
    pub fn profile(&self) -> &Arc<UpstreamProfile> {
        &self.profile
    }

    /// What every provider's operations have said about access to what they read: the watch
    /// the message cache listens to. `#208 persistent-cache`; see [`crate::cache::access`].
    #[must_use]
    pub fn access(&self) -> &Arc<AccessWatch> {
        &self.access
    }

    /// Every provider, in configuration order.
    #[must_use]
    pub fn entries(&self) -> &[ProviderEntry] {
        &self.entries
    }

    /// The provider configured under `key`.
    #[must_use]
    pub fn entry(&self, key: &str) -> Option<&ProviderEntry> {
        self.entries.iter().find(|entry| entry.key == key)
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.entries.iter().position(|entry| entry.key == key)
    }

    /// The configured provider key written in front of `source` with a colon, and the reference
    /// after it (`gchat:spaces/AAA`). A prefix naming no configured provider is part of the
    /// reference (`https:`), so the whole source comes back with no key. The one parser of
    /// `key:reference`, for registration and for the add route's own checks.
    /// `#355 provider-grouped-channels`.
    #[must_use]
    pub fn split_key<'s>(&self, source: &'s str) -> (Option<&str>, &'s str) {
        if let Some((key, rest)) = source.split_once(KEY_SEPARATOR) {
            if let Some(entry) = self.entry(key) {
                return (Some(entry.key.as_str()), rest.trim());
            }
        }
        (None, source)
    }

    /// The key of the provider registration would hand `source` to, or `None` when registration
    /// would refuse it: the same choice [`ChatClient::register_channel`] makes, for a check that
    /// must run before anything is created upstream. `#355 provider-grouped-channels`.
    #[must_use]
    pub fn registrar_key(&self, source: &str) -> Option<&str> {
        self.select_registrar(source)
            .ok()
            .map(|(index, _)| self.entries[index].key.as_str())
    }

    /// The provider configured before `key` with the same namespace, when there is one: a second
    /// account of one service at the same API base. A channel added from the app is stored under
    /// its namespace, and [`ChatRouter::key_for_namespace`] maps that back to the FIRST provider
    /// with it, so a channel added for `key` would move to that provider as soon as the routes
    /// are re-derived. `#355 provider-grouped-channels`; storing the key beside the channel is
    /// `#356 provider-namespace-per-key`.
    #[must_use]
    pub fn namespace_owner_before(&self, key: &str) -> Option<&ProviderEntry> {
        let entry = self.entry(key)?;
        self.entries
            .iter()
            .find(|other| other.namespace == entry.namespace)
            .filter(|first| first.key != key)
    }

    /// Route `channel` to the provider under `key` before the allowlist holds it, so that the add
    /// route's probe reaches it: a direct addition, which no registration bound. Refused when
    /// another provider holds the channel. The next [`ChatRouter::replace_routes`] drops a binding
    /// the allowlist does not hold, so a refused addition leaves none behind.
    /// `#355 provider-grouped-channels`.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] when no provider is configured under `key`, or another provider
    /// already owns `channel`.
    pub fn bind_key(&self, channel: &ChannelId, key: &str) -> Result<(), ChatError> {
        let index = self.position(key).ok_or_else(|| {
            ChatError::Refused(format!(
                "no chat provider is configured under the key {key}"
            ))
        })?;
        self.bind(channel, index)
    }

    /// One page of the channels the provider under `key` can see, and only that provider's.
    /// `#355 provider-grouped-channels`.
    ///
    /// The cursor is the router's own (`p<index>.`), so one from another provider's walk is
    /// refused rather than handed to this provider as garbage, and the walk ends with this
    /// provider's last page instead of moving on to the next provider.
    ///
    /// # Errors
    ///
    /// [`ChatError::Refused`] when no provider is configured under `key`, it cannot list its
    /// channels, or the cursor is not one this walk issued; otherwise the provider's own failure.
    pub async fn discover_channels_of(
        &self,
        key: &str,
        request: &crate::directory::DirectoryRequest,
    ) -> Result<crate::directory::DirectoryPage, ChatError> {
        let index = self.position(key).ok_or_else(|| {
            ChatError::Refused(format!(
                "no chat provider is configured under the key {key}"
            ))
        })?;
        if !self.entries[index].client.supports_channel_discovery() {
            return Err(ChatError::Refused(format!(
                "{} cannot list its channels through this chat connector",
                self.entries[index].client.provider_name()
            )));
        }
        let inner = match request.cursor.as_deref() {
            None => None,
            Some(cursor) => {
                decode_cursor(cursor)
                    .filter(|(at, _)| *at == index)
                    .ok_or_else(|| {
                        ChatError::Refused(
                            "that directory cursor is not one this server issued for that service"
                                .to_owned(),
                        )
                    })?
                    .1
            }
        };
        self.discover_page(index, inner, request).await
    }

    /// Refresh the listing of the provider under `key`, when its last directory
    /// answer left it wanting one. `#2949
    /// vibe-talk-channel-add-slow-slack-timeout`.
    pub async fn refresh_channel_directory_of(&self, key: &str) {
        if let Some(index) = self.position(key) {
            self.entries[index].client.refresh_channel_directory().await;
        }
    }

    /// One page from the provider at `index`, its entries' sources as registration should be
    /// handed them, and a cursor for its next page, or none after its last.
    async fn discover_page(
        &self,
        index: usize,
        inner: Option<String>,
        request: &crate::directory::DirectoryRequest,
    ) -> Result<crate::directory::DirectoryPage, ChatError> {
        let inner_request = crate::directory::DirectoryRequest {
            query: request.query.clone(),
            cursor: inner,
            limit: request.limit,
        };
        let page = self.entries[index]
            .client
            .discover_channels(&inner_request)
            .await?;
        let entries = page
            .entries
            .into_iter()
            .map(|mut entry| {
                entry.source = self.qualify_source(index, entry.source);
                entry
            })
            .collect();
        Ok(crate::directory::DirectoryPage {
            entries,
            next_cursor: page
                .next_cursor
                .as_deref()
                .map(|inner| encode_cursor(index, Some(inner))),
            truncated: page.truncated,
            partial: page.partial,
            pending: page.pending,
            as_of_ms: page.as_of_ms,
        })
    }

    /// Whether this deployment has more than one provider.
    #[must_use]
    pub fn is_multi(&self) -> bool {
        self.entries.len() > 1
    }

    /// What the voice agent calls each provider; empty with one. `#355 provider-grouped-channels`.
    #[must_use]
    pub fn service_names(&self) -> ServiceNames {
        if !self.is_multi() {
            return ServiceNames::default();
        }
        let names = self
            .entries
            .iter()
            .map(|entry| {
                let name = entry.client.provider_name();
                let shared = self
                    .entries
                    .iter()
                    .filter(|other| other.client.provider_name() == name)
                    .count()
                    > 1;
                let spoken = if shared {
                    format!("{name} ({})", entry.key)
                } else {
                    name.to_owned()
                };
                (entry.key.clone(), spoken)
            })
            .collect();
        ServiceNames(names)
    }

    /// The provider key for a stored registration namespace; `None` means the default provider.
    ///
    /// A namespace no configured provider has (the deployment changed bridges since the channel
    /// was added) also resolves to the default provider: the channel stays listed and readable as
    /// it always was, and [`ChatRouter::knows_namespace`] lets the caller withhold posting.
    #[must_use]
    pub fn key_for_namespace(&self, namespace: Option<&str>) -> Option<&str> {
        namespace
            .and_then(|namespace| {
                self.entries
                    .iter()
                    .find(|entry| entry.namespace == namespace)
            })
            .or_else(|| self.default.map(|index| &self.entries[index]))
            .map(|entry| entry.key.as_str())
    }

    /// Whether some configured provider owns registrations recorded under `namespace`.
    ///
    /// With one provider that also requires it to manage registration, as it always did: a
    /// deployment that turned registration off no longer vouches for the rows it once recorded.
    #[must_use]
    pub fn knows_namespace(&self, namespace: &str) -> bool {
        self.entries.iter().any(|entry| {
            entry.namespace == namespace
                && (self.is_multi() || entry.client.supports_channel_registration())
        })
    }

    /// The namespace to record for a channel owned by `key`.
    #[must_use]
    pub fn namespace_for_key(&self, key: &str) -> Option<&str> {
        self.entry(key).map(|entry| entry.namespace.as_str())
    }

    /// The provider key that owns `channel`, when it is known.
    #[must_use]
    pub fn key_for(&self, channel: &ChannelId) -> Option<String> {
        self.index_for(channel)
            .map(|index| self.entries[index].key.clone())
    }

    /// The provider that owns `channel`, when it is known, for a question about that channel's
    /// own capabilities rather than the deployment's. `#232 upstream-mark-read`.
    #[must_use]
    pub fn client_for(&self, channel: &ChannelId) -> Option<&Arc<dyn ChatClient>> {
        self.index_for(channel)
            .map(|index| &self.entries[index].client)
    }

    /// Replace the channel routes with those `channels` declare.
    ///
    /// Called with every channel the server answers for whenever that list changes, so a removed
    /// channel stops being routable and an added one starts.
    pub fn replace_routes(&self, channels: &[ChannelInfo]) {
        let routes = channels
            .iter()
            .filter_map(|channel| {
                let key = channel.provider.as_deref()?;
                let index = self.entries.iter().position(|entry| entry.key == key)?;
                Some((channel.id.clone(), index))
            })
            .collect();
        if let Ok(mut slot) = self.routes.write() {
            *slot = routes;
        }
    }

    fn index_for(&self, channel: &ChannelId) -> Option<usize> {
        if self.entries.len() == 1 {
            return Some(0);
        }
        self.routes.read().ok()?.get(channel).copied()
    }

    /// The positions in `channels` of each provider's channels, by provider, in order, and the
    /// positions of the channels no provider holds. For a call about several channels, which asks
    /// each provider once for its own. remote-ops-audit W12 and W13 `#287 bulk-reads`.
    fn by_provider(&self, channels: &[ChannelId]) -> (BTreeMap<usize, Vec<usize>>, Vec<usize>) {
        let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut unrouted = Vec::new();
        for (at, channel) in channels.iter().enumerate() {
            match self.index_for(channel) {
                Some(index) => groups.entry(index).or_default().push(at),
                None => unrouted.push(at),
            }
        }
        (groups, unrouted)
    }

    /// The account the channel's own provider posts as, when it says. `#465
    /// replication-c6-op-key-marker`: [`ChatClient::self_author_id`] answers for the default
    /// provider only, which is another provider's account for a channel routed elsewhere.
    #[must_use]
    pub fn self_author_for(&self, channel: &ChannelId) -> Option<String> {
        self.route(channel).ok()?.client.self_author_id()
    }

    fn route(&self, channel: &ChannelId) -> Result<&ProviderEntry, ChatError> {
        self.index_for(channel)
            .map(|index| &self.entries[index])
            .ok_or_else(|| {
                ChatError::Refused(format!(
                    "channel {channel} is not assigned to any configured chat provider"
                ))
            })
    }

    fn bind(&self, channel: &ChannelId, index: usize) -> Result<(), ChatError> {
        let mut routes = self.routes.write().map_err(|_| {
            ChatError::Refused("the channel routing table lock is poisoned".to_owned())
        })?;
        match routes.get(channel) {
            Some(existing) if *existing != index => Err(ChatError::Refused(format!(
                "channel {channel} already belongs to the {} provider",
                self.entries[*existing].client.provider_name()
            ))),
            _ => {
                routes.insert(channel.clone(), index);
                Ok(())
            }
        }
    }

    fn unbind(&self, channel: &ChannelId) {
        if let Ok(mut routes) = self.routes.write() {
            routes.remove(channel);
        }
    }

    /// Which provider should register `source`, and the reference to hand it.
    fn select_registrar<'s>(&self, source: &'s str) -> Result<(usize, &'s str), ChatError> {
        if let (Some(key), rest) = self.split_key(source) {
            if let Some(index) = self.position(key) {
                return Ok((index, rest));
            }
        }
        if self.entries.len() == 1 {
            return Ok((0, source));
        }
        let claims: Vec<SourceClaim> = self
            .entries
            .iter()
            .map(|entry| match entry.client.claims_source(source) {
                // Only a registration-managing provider resolves references it cannot recognise.
                SourceClaim::Possible if !entry.client.supports_channel_registration() => {
                    SourceClaim::Never
                }
                claim => claim,
            })
            .collect();
        let certain: Vec<usize> = indices_with(&claims, SourceClaim::Certain);
        if let [only] = certain.as_slice() {
            return Ok((*only, source));
        }
        if certain.is_empty() {
            if let [only] = indices_with(&claims, SourceClaim::Possible).as_slice() {
                return Ok((*only, source));
            }
        }
        let keys: Vec<&str> = self
            .entries
            .iter()
            .map(|entry| entry.key.as_str())
            .collect();
        if certain.len() > 1 || claims.contains(&SourceClaim::Possible) {
            Err(ChatError::Refused(format!(
                "more than one chat provider could own that reference; put a provider key and a \
                 colon in front of it, one of: {}",
                keys.join(", ")
            )))
        } else {
            Err(ChatError::Refused(format!(
                "no configured chat provider recognises that reference ({})",
                self.display_name
            )))
        }
    }

    /// `source` as the page should hand it back to registration: prefixed with the provider key
    /// only when the bare reference would not reach the provider that listed it.
    fn qualify_source(&self, index: usize, source: String) -> String {
        match self.select_registrar(&source) {
            Ok((chosen, rest)) if chosen == index && rest == source => source,
            _ => format!("{}{KEY_SEPARATOR}{source}", self.entries[index].key),
        }
    }

    fn discovery_indices(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.client.supports_channel_discovery())
            .map(|(index, _)| index)
            .collect()
    }
}

/// What the voice agent calls each provider, by key, in a deployment with several: the provider's
/// own name, or its name and key where two share a name (`Slack (work)`). Empty with one provider,
/// so nothing a model reads changes there. `#355 provider-grouped-channels`: two channels called
/// "general" on two services are told apart by it, and a model may say either back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceNames(BTreeMap<String, String>);

impl ServiceNames {
    /// The service `channel` is read through, when there is one to name.
    #[must_use]
    pub fn of_channel(&self, channel: &ChannelInfo) -> Option<&str> {
        channel
            .provider
            .as_deref()
            .and_then(|key| self.0.get(key))
            .map(String::as_str)
    }

    /// `team on Slack (id C0123)`, or `team (id C0123)` where there is no service to name. The
    /// `(id …)` part is what a model is told to pass back, and stays last for it.
    #[must_use]
    pub fn describe(&self, channel: &ChannelInfo) -> String {
        match self.of_channel(channel) {
            Some(service) => format!(
                "{} on {service} (id {})",
                channel.display_name(),
                channel.id
            ),
            None => format!("{} (id {})", channel.display_name(), channel.id),
        }
    }

    /// The provider keys whose name is `spoken`, compared without case.
    #[must_use]
    pub fn keys_named(&self, spoken: &str) -> Vec<&str> {
        let spoken = spoken.trim().to_lowercase();
        self.0
            .iter()
            .filter(|(_, name)| name.to_lowercase() == spoken)
            .map(|(key, _)| key.as_str())
            .collect()
    }
}

fn indices_with(claims: &[SourceClaim], wanted: SourceClaim) -> Vec<usize> {
    claims
        .iter()
        .enumerate()
        .filter(|(_, claim)| **claim == wanted)
        .map(|(index, _)| index)
        .collect()
}

/// "Slack", "Slack and Google Chat", "Discord, Slack, and Google Chat".
fn join_names(entries: &[ProviderEntry]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for entry in entries {
        let name = entry.client.provider_name();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    match names.as_slice() {
        [] => "Chat".to_owned(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

fn encode_cursor(index: usize, inner: Option<&str>) -> String {
    format!("{CURSOR_PREFIX}{index}.{}", inner.unwrap_or_default())
}

fn decode_cursor(cursor: &str) -> Option<(usize, Option<String>)> {
    let rest = cursor.strip_prefix(CURSOR_PREFIX)?;
    let (index, inner) = rest.split_once('.')?;
    let index = index.parse().ok()?;
    Some((index, (!inner.is_empty()).then(|| inner.to_owned())))
}

/// The answers of the channels at `positions` of `channels`, which no provider holds: each refused
/// in its own place, as a read of one of them always was. For [`ChatRouter::by_provider`]'s
/// callers.
fn unrouted_part<T>(
    channels: &[ChannelId],
    positions: Vec<usize>,
) -> (Vec<usize>, crate::chat::ChannelAnswers<T>) {
    let answers = positions
        .iter()
        .map(|at| {
            let channel = &channels[*at];
            (
                channel.clone(),
                Err(ChatError::Refused(format!(
                    "channel {channel} is not assigned to any configured chat provider"
                ))),
            )
        })
        .collect();
    (positions, answers)
}

#[async_trait]
impl ChatClient for ChatRouter {
    fn provider_name(&self) -> &str {
        &self.display_name
    }

    fn provider_name_for(&self, channel: &ChannelId) -> Option<&str> {
        self.client_for(channel)
            .map(|client| client.provider_name())
    }

    fn is_discord_itself(&self) -> bool {
        match self.entries.as_slice() {
            [only] => only.client.is_discord_itself(),
            _ => false,
        }
    }

    fn discord_itself_for(&self, channel: &ChannelId) -> bool {
        self.client_for(channel)
            .is_some_and(|client| client.is_discord_itself())
    }

    fn claims_source(&self, source: &str) -> SourceClaim {
        match self.select_registrar(source) {
            Ok(_) if self.entries.len() == 1 => self.entries[0].client.claims_source(source),
            Ok(_) => SourceClaim::Certain,
            Err(_) => SourceClaim::Never,
        }
    }

    fn self_author_id(&self) -> Option<String> {
        self.default
            .and_then(|index| self.entries[index].client.self_author_id())
    }

    fn self_author(&self) -> crate::chat::SelfAuthor {
        // The default provider's, as `self_author_id` is; a question about
        // one channel goes through `client_for`.
        self.default
            .map_or(crate::chat::SelfAuthor::Unavailable, |index| {
                self.entries[index].client.self_author()
            })
    }

    fn posting_identity(&self) -> Option<crate::chat::ChatIdentity> {
        self.default
            .and_then(|index| self.entries[index].client.posting_identity())
    }

    fn owner_author_id(&self) -> Option<String> {
        self.default
            .and_then(|index| self.entries[index].client.owner_author_id())
    }

    /// The owning provider's address for the message. `#408 copy-upstream-link`.
    ///
    /// Routed by the channel the message was served in. A thread-scoped Slack channel
    /// (`C…~ts`) is not itself routed — its conversation is — so that one falls back to the
    /// conversation's provider. A channel no provider holds forms no address: another
    /// provider's shape is never guessed at, because a link into the wrong service is worse
    /// than none.
    fn upstream_url(
        &self,
        channel: &ChannelId,
        id: &MessageId,
        thread: Option<&crate::threads::MessageThread>,
    ) -> Option<String> {
        let index = self.index_for(channel).or_else(|| {
            channel
                .as_str()
                .split_once(crate::slack::ids::THREAD_SEPARATOR)
                .and_then(|(base, _)| self.index_for(&ChannelId(base.to_owned())))
        })?;
        self.entries[index].client.upstream_url(channel, id, thread)
    }

    /// The owning provider's app address for the message, routed as `upstream_url` is.
    /// `#481 slack-app-deep-link`.
    fn upstream_app_url(
        &self,
        channel: &ChannelId,
        id: &MessageId,
        thread: Option<&crate::threads::MessageThread>,
    ) -> Option<String> {
        let index = self.index_for(channel).or_else(|| {
            channel
                .as_str()
                .split_once(crate::slack::ids::THREAD_SEPARATOR)
                .and_then(|(base, _)| self.index_for(&ChannelId(base.to_owned())))
        })?;
        self.entries[index]
            .client
            .upstream_app_url(channel, id, thread)
    }

    fn supports_threading(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.client.supports_threading())
    }

    /// Like the other deployment-wide flags, whether ANY provider does; the page reads each
    /// channel's own provider's answer from its description.
    fn replies_in_thread(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.client.replies_in_thread())
    }

    fn supports_broadcast(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.client.supports_broadcast())
    }

    async fn fetch_timeline(
        &self,
        channel: &ChannelId,
        request: &crate::threads::TimelineRequest,
    ) -> Result<crate::threads::TimelinePage, ChatError> {
        self.route(channel)?
            .client
            .fetch_timeline(channel, request)
            .await
    }

    /// `#203 incremental-refresh`. The channel's own provider decides how to catch up, so one that
    /// overrides the generic default keeps its override behind the router. There is no
    /// deployment-wide answer: a bridge channel and a Slack channel in the same server each get
    /// their own kind of forward cursor.
    async fn fetch_timeline_since(
        &self,
        channel: &ChannelId,
        request: &crate::threads::TimelineRequest,
        since: &crate::timeline_forward::GenericPosition,
    ) -> Result<crate::timeline_forward::GenericDelta, ChatError> {
        self.route(channel)?
            .client
            .fetch_timeline_since(channel, request, since)
            .await
    }

    async fn post_in_thread(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_in_thread(channel, thread_id, content, reply_to)
            .await
    }

    async fn post_in_thread_keyed(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_in_thread_keyed(channel, thread_id, content, reply_to, key)
            .await
    }

    async fn post_in_thread_keyed_marked(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_in_thread_keyed_marked(channel, thread_id, content, reply_to, key, raw)
            .await
    }

    /// The channel's own provider's limit: a Slack channel and a Google Chat channel in one
    /// server are cut at their own sizes. `#263 post-split-per-provider`. A channel no provider
    /// holds cannot be posted to at all, so the default it falls back to is never spent.
    fn post_limit(&self, channel: &ChannelId) -> crate::chat::PostLimit {
        match self.route(channel) {
            Ok(entry) => entry.client.post_limit(channel),
            Err(_) => crate::chat::PostLimit::chars(crate::discord::http::DISCORD_MAX_CONTENT_LEN),
        }
    }

    /// The channel's own provider's say: a Google Chat channel's posts are defused and a Slack
    /// channel's beside it are not. `#445 gchat-mention-defuse`.
    fn defuses_mentions(&self, channel: &ChannelId) -> bool {
        self.route(channel)
            .is_ok_and(|entry| entry.client.defuses_mentions(channel))
    }

    fn continuation_thread(&self, channel: &ChannelId, first: &Message) -> Option<String> {
        self.route(channel)
            .ok()?
            .client
            .continuation_thread(channel, first)
    }

    async fn open_thread(
        &self,
        channel: &ChannelId,
        title: &str,
        content: &str,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .open_thread(channel, title, content, key)
            .await
    }

    /// The channel's own provider's say, from memory: a channel no provider holds contains
    /// no threads this server can open (`#2858`).
    fn thread_container(&self, channel: &ChannelId) -> bool {
        self.route(channel)
            .is_ok_and(|entry| entry.client.thread_container(channel))
    }

    async fn fetch_thread_message(
        &self,
        channel: &ChannelId,
        thread_id: &str,
        message_id: &MessageId,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .fetch_thread_message(channel, thread_id, message_id)
            .await
    }

    /// The channel's own provider's capabilities: a Slack channel and a bridge channel in one
    /// server read by time each their own way. remote-ops-audit W10 `#287 bulk-reads`. A channel no
    /// provider holds cannot be read at all, so it is answered as emulated.
    fn read_caps(&self, channel: &ChannelId) -> crate::chat::ReadCaps {
        match self.route(channel) {
            Ok(entry) => entry.client.read_caps(channel),
            Err(_) => crate::chat::ReadCaps::default(),
        }
    }

    async fn fetch_range(
        &self,
        channel: &ChannelId,
        scope: &crate::chat::ReadScope,
        range: crate::chat::TimeRange,
        order: crate::chat::RangeOrder,
        limit: u16,
        cursor: Option<&str>,
    ) -> Result<crate::chat::RangeRead, ChatError> {
        self.route(channel)?
            .client
            .fetch_range(channel, scope, range, order, limit, cursor)
            .await
    }

    /// The channel's own provider looks its messages up. remote-ops-audit W11 `#287 bulk-reads`. A
    /// channel no provider holds is refused, as a lookup of one of its messages always was.
    async fn fetch_messages(
        &self,
        channel: &ChannelId,
        thread: Option<&str>,
        ids: &[MessageId],
    ) -> Result<Vec<crate::chat::Lookup>, ChatError> {
        self.route(channel)?
            .client
            .fetch_messages(channel, thread, ids)
            .await
    }

    /// Each provider is asked once, for its own channels, and every provider at once; the answers
    /// go back in the order asked. remote-ops-audit W12 `#287 bulk-reads`. So three channels on two
    /// providers are two calls, and a Discord server's channel list and a bridge's heads are each
    /// read once whatever else is asked beside them. A channel no provider holds is refused in its
    /// own place and asked of nobody.
    async fn channel_heads(&self, channels: &[ChannelId]) -> crate::chat::HeadAnswers {
        let (groups, unrouted) = self.by_provider(channels);
        let asks = groups.into_iter().map(|(index, positions)| async move {
            let subset: Vec<ChannelId> = positions.iter().map(|at| channels[*at].clone()).collect();
            let answered = self.entries[index].client.channel_heads(&subset).await;
            (positions, answered)
        });
        let mut parts = futures_util::future::join_all(asks).await;
        parts.push(unrouted_part(channels, unrouted));
        crate::chat::heads_in_order(channels, parts)
    }

    /// Each provider is asked once, for its own channels, and every provider at once; the answers
    /// go back in the order asked. remote-ops-audit W13 `#287 bulk-reads`. So five bridge channels
    /// and a Slack channel are two calls: one to the bridge, which may answer all five in one
    /// request, and one to Slack, whose default reads its channel as before. A channel no provider
    /// holds is refused in its own place and asked of nobody.
    async fn fetch_recent_many(
        &self,
        asks: &[(ChannelId, crate::chat::RecentAsk)],
    ) -> crate::chat::RecentAnswers {
        let channels: Vec<ChannelId> = asks.iter().map(|(channel, _)| channel.clone()).collect();
        let (groups, unrouted) = self.by_provider(&channels);
        let reads = groups.into_iter().map(|(index, positions)| async move {
            let subset: Vec<(ChannelId, crate::chat::RecentAsk)> =
                positions.iter().map(|at| asks[*at].clone()).collect();
            let answered = self.entries[index].client.fetch_recent_many(&subset).await;
            (positions, answered)
        });
        let mut parts = futures_util::future::join_all(reads).await;
        parts.push(unrouted_part(&channels, unrouted));
        crate::chat::recent_in_order(&channels, parts)
    }

    /// The channel's own provider reads its threads, so a bridge channel's threads may be one
    /// request while a Slack channel's are read Slack's way. remote-ops-audit W14
    /// `#287 bulk-reads`. A channel no provider holds is refused in every thread's place and asked
    /// of nobody, as a read of one of its threads always was.
    async fn fetch_threads(
        &self,
        channel: &ChannelId,
        asks: &[crate::chat::ThreadAsk],
    ) -> crate::chat::ThreadAnswers {
        match self.route(channel) {
            Ok(entry) => entry.client.fetch_threads(channel, asks).await,
            Err(error) => asks
                .iter()
                .map(|ask| (ask.id.clone(), Err(error.clone())))
                .collect(),
        }
    }

    fn supports_channel_registration(&self) -> bool {
        match self.entries.as_slice() {
            [only] => only.client.supports_channel_registration(),
            entries => entries
                .iter()
                .any(|entry| entry.client.supports_channel_registration()),
        }
    }

    async fn register_channel(
        &self,
        source: &str,
        label: &str,
    ) -> Result<RegisteredChannel, ChatError> {
        let (index, reference) = self.select_registrar(source)?;
        let entry = &self.entries[index];
        let registered = if !entry.client.supports_channel_registration() && self.is_multi() {
            // Direct Discord: the reference IS the channel id, and nothing exists upstream to
            // create. Posting stays off, exactly as a direct addition defaults it.
            if entry.client.claims_source(reference) != SourceClaim::Certain {
                return Err(ChatError::Refused(format!(
                    "{} accepts only a numeric channel id",
                    entry.client.provider_name()
                )));
            }
            RegisteredChannel {
                id: ChannelId(reference.to_owned()),
                created: false,
                writable: false,
            }
        } else {
            entry.client.register_channel(reference, label).await?
        };
        if let Err(error) = self.bind(&registered.id, index) {
            if registered.created {
                if let Err(undo) = entry.client.unregister_channel(&registered.id).await {
                    tracing::warn!(channel = %registered.id, %undo, "could not undo a registration that collided with another provider");
                }
            }
            return Err(error);
        }
        Ok(registered)
    }

    async fn unregister_channel(&self, channel: &ChannelId) -> Result<(), ChatError> {
        let entry = self.route(channel)?;
        if entry.client.supports_channel_registration() || !self.is_multi() {
            entry.client.unregister_channel(channel).await?;
        }
        if self.is_multi() {
            self.unbind(channel);
        }
        Ok(())
    }

    fn supports_channel_discovery(&self) -> bool {
        !self.discovery_indices().is_empty()
    }

    fn forget_channel_directory(&self) {
        for entry in &self.entries {
            entry.client.forget_channel_directory();
        }
    }

    async fn refresh_channel_directory(&self) {
        // Concurrently (`#3201`): a hung provider's behind walk must not
        // block the next provider's in the same spawned task.
        futures_util::future::join_all(
            self.entries
                .iter()
                .map(|entry| entry.client.refresh_channel_directory()),
        )
        .await;
    }

    async fn warm_channel_directory(&self) {
        futures_util::future::join_all(
            self.entries
                .iter()
                .map(|entry| entry.client.warm_channel_directory()),
        )
        .await;
    }

    /// One provider's own policy; among several there is no one policy, and each channel is
    /// asked of its own provider (`state::added_channel_info`).
    fn added_channels_writable(&self) -> Option<bool> {
        match self.entries.as_slice() {
            [only] => only.client.added_channels_writable(),
            _ => None,
        }
    }

    async fn discover_channels(
        &self,
        request: &crate::directory::DirectoryRequest,
    ) -> Result<crate::directory::DirectoryPage, ChatError> {
        let indices = self.discovery_indices();
        if let [only] = indices.as_slice() {
            if !self.is_multi() {
                return self.entries[*only].client.discover_channels(request).await;
            }
        }
        let Some(&first) = indices.first() else {
            return Err(ChatError::Refused(
                "no configured chat provider can list its channels".to_owned(),
            ));
        };
        let (index, inner) = match request.cursor.as_deref() {
            None => (first, None),
            Some(cursor) => decode_cursor(cursor)
                .filter(|(index, _)| indices.contains(index))
                .ok_or_else(|| {
                    ChatError::Refused(
                        "that directory cursor is not one this server issued".to_owned(),
                    )
                })?,
        };
        let mut page = self.discover_page(index, inner, request).await?;
        // A pending page has no cursor by contract (`#3201`): substituting
        // the next provider's would silently skip the cold one.
        if !page.pending && page.next_cursor.is_none() {
            page.next_cursor = indices
                .iter()
                .find(|candidate| **candidate > index)
                .map(|next| encode_cursor(*next, None));
        }
        Ok(page)
    }

    fn supports_upstream_read_mark(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.client.supports_upstream_read_mark())
    }

    async fn fetch_shared_file(
        &self,
        channel: &ChannelId,
        file_id: &str,
    ) -> Result<crate::chat::SharedFile, ChatError> {
        self.route(channel)?
            .client
            .fetch_shared_file(channel, file_id)
            .await
    }

    async fn identity(&self) -> Result<ChatIdentity, ChatError> {
        let index = self.default.unwrap_or(0);
        self.entries[index].client.identity().await
    }

    fn credential_fingerprint(
        &self,
        salt: &[u8],
        provider_key: &str,
        account_id: &str,
        workspace_id: Option<&str>,
    ) -> Option<String> {
        self.entry(provider_key)?.client.credential_fingerprint(
            salt,
            provider_key,
            account_id,
            workspace_id,
        )
    }

    async fn fetch_page(
        &self,
        channel: &ChannelId,
        limit: u16,
        before: Option<&MessageId>,
        after: Option<&MessageId>,
    ) -> Result<Vec<Message>, ChatError> {
        self.route(channel)?
            .client
            .fetch_page(channel, limit, before, after)
            .await
    }

    async fn probe_channel(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        self.route(channel)?
            .client
            .probe_channel(channel, limit)
            .await
    }

    async fn fetch_recent(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<Vec<Message>, ChatError> {
        self.route(channel)?
            .client
            .fetch_recent(channel, limit)
            .await
    }

    /// `#208 persistent-cache`. Forwarded, so a provider that serves its newest messages from a
    /// copy it keeps can say how old that copy is; the trait's default would read `fetch_recent`
    /// and drop the label.
    async fn fetch_recent_dated(
        &self,
        channel: &ChannelId,
        limit: u16,
    ) -> Result<crate::chat::RecentRead, ChatError> {
        self.route(channel)?
            .client
            .fetch_recent_dated(channel, limit)
            .await
    }

    /// `#307 slack-reply-live`. The channel's own provider's answer; a channel no provider holds is
    /// polled as before, and its read is refused there.
    fn polls_thread_replies(&self, channel: &ChannelId) -> bool {
        self.route(channel)
            .is_ok_and(|entry| entry.client.polls_thread_replies(channel))
    }

    /// `#708 vt-live-push`. Forwarded, so the provider moves its own place in the thread.
    fn reread_thread(&self, channel: &ChannelId, thread: &str, after: Option<&MessageId>) -> bool {
        self.route(channel)
            .is_ok_and(|entry| entry.client.reread_thread(channel, thread, after))
    }

    /// `#452 slack-live-ingest`. Forwarded: the channel's own provider normalizes what its
    /// stream pushed.
    fn takes_pushed_messages(&self, channel: &ChannelId) -> bool {
        self.route(channel)
            .is_ok_and(|entry| entry.client.takes_pushed_messages(channel))
    }

    async fn pushed_message(
        &self,
        channel: &ChannelId,
        raw: serde_json::Value,
    ) -> Result<Option<Message>, ChatError> {
        self.route(channel)?
            .client
            .pushed_message(channel, raw)
            .await
    }

    /// `#307 slack-reply-live`. Forwarded, so the provider keeps its own place in each thread.
    async fn fetch_live(
        &self,
        channel: &ChannelId,
        limit: u16,
        after: Option<&MessageId>,
    ) -> Result<crate::chat::LiveRead, ChatError> {
        self.route(channel)?
            .client
            .fetch_live(channel, limit, after)
            .await
    }

    async fn post_message(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_message(channel, content, reply_to)
            .await
    }

    /// Whether ANY provider posts keyed messages at most once, like the other deployment-wide
    /// flags; the key itself goes to the channel's own provider, which ignores it if it cannot.
    fn supports_idempotent_posts(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.client.supports_idempotent_posts())
    }

    /// The channel's own provider's carrier: a Slack channel's key is metadata, a bridge
    /// channel's beside it a provider request id. A channel no provider holds carries nothing.
    /// `#465 replication-c6-op-key-marker`.
    fn op_key_carrier(&self, channel: &ChannelId) -> crate::chat::OpKeyCarrier {
        self.route(channel)
            .map_or(crate::chat::OpKeyCarrier::NONE, |entry| {
                entry.client.op_key_carrier(channel)
            })
    }

    async fn post_message_keyed(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_message_keyed(channel, content, reply_to, key)
            .await
    }

    async fn post_message_top_level_keyed(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_message_top_level_keyed(channel, content, reply_to, key)
            .await
    }

    async fn post_message_keyed_marked(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_message_keyed_marked(channel, content, reply_to, key, raw)
            .await
    }

    async fn post_message_top_level_keyed_marked(
        &self,
        channel: &ChannelId,
        content: &str,
        reply_to: Option<&MessageId>,
        key: Option<&str>,
        raw: bool,
    ) -> Result<Message, ChatError> {
        self.route(channel)?
            .client
            .post_message_top_level_keyed_marked(channel, content, reply_to, key, raw)
            .await
    }

    async fn mark_read_upstream(
        &self,
        channel: &ChannelId,
        through: &MessageId,
    ) -> Result<(), ChatError> {
        self.route(channel)?
            .client
            .mark_read_upstream(channel, through)
            .await
    }

    async fn upstream_read_scope(
        &self,
        channel: &ChannelId,
    ) -> Result<crate::chat::UpstreamReadScope, ChatError> {
        self.route(channel)?
            .client
            .upstream_read_scope(channel)
            .await
    }

    fn supports_upstream_clear(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.client.supports_upstream_clear())
    }

    /// The longest any provider asks: a caller of the router as a whole cannot tell which
    /// provider it will read. The backfill asks each provider's own client
    /// ([`ChatRouter::client_for`]). `#602 history-settings-and-limits`.
    fn crawl_hold(&self) -> Option<std::time::Duration> {
        self.entries
            .iter()
            .filter_map(|entry| entry.client.crawl_hold())
            .max()
    }

    /// Every provider's together, each route named `key:route`.
    fn rate_limit_pressure(&self) -> Option<crate::chat::RateLimitPressure> {
        let mut merged: Option<crate::chat::RateLimitPressure> = None;
        for entry in &self.entries {
            let Some(pressure) = entry.client.rate_limit_pressure() else {
                continue;
            };
            let total = merged.get_or_insert_with(Default::default);
            total.limited_last_10_min = total
                .limited_last_10_min
                .saturating_add(pressure.limited_last_10_min);
            total.crawl_hold_s = total.crawl_hold_s.max(pressure.crawl_hold_s);
            total.invalid_last_10_min =
                match (total.invalid_last_10_min, pressure.invalid_last_10_min) {
                    (Some(a), Some(b)) => Some(a.saturating_add(b)),
                    (a, b) => a.or(b),
                };
            for (route, value) in pressure.routes {
                total.routes.insert(format!("{}:{route}", entry.key), value);
            }
        }
        merged
    }

    async fn clear_upstream_through(
        &self,
        channel: &ChannelId,
        through: &MessageId,
        dry_run: bool,
    ) -> Result<crate::chat::UpstreamClearOutcome, ChatError> {
        self.route(channel)?
            .client
            .clear_upstream_through(channel, through, dry_run)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory::{DirectoryEntry, DirectoryRequest};
    use crate::discord::fake::FakeDiscord;

    /// A fake provider with its own name and its own idea of which references are its.
    struct Named {
        inner: Arc<FakeDiscord>,
        name: &'static str,
        claim: fn(&str) -> SourceClaim,
    }

    #[async_trait]
    impl ChatClient for Named {
        fn provider_name(&self) -> &str {
            self.name
        }
        fn claims_source(&self, source: &str) -> SourceClaim {
            (self.claim)(source)
        }
        fn self_author_id(&self) -> Option<String> {
            Some(format!("{}-self", self.name))
        }
        fn supports_channel_registration(&self) -> bool {
            self.inner.supports_channel_registration()
        }
        async fn register_channel(
            &self,
            source: &str,
            label: &str,
        ) -> Result<RegisteredChannel, ChatError> {
            ChatClient::register_channel(self.inner.as_ref(), source, label).await
        }
        async fn unregister_channel(&self, channel: &ChannelId) -> Result<(), ChatError> {
            self.inner.unregister_channel(channel).await
        }
        fn supports_channel_discovery(&self) -> bool {
            self.inner.supports_channel_discovery()
        }
        async fn discover_channels(
            &self,
            request: &DirectoryRequest,
        ) -> Result<crate::directory::DirectoryPage, ChatError> {
            self.inner.discover_channels(request).await
        }
        fn forget_channel_directory(&self) {
            self.inner.forget_channel_directory();
        }
        async fn refresh_channel_directory(&self) {
            self.inner.refresh_channel_directory().await
        }
        async fn warm_channel_directory(&self) {
            self.inner.warm_channel_directory().await
        }
        fn credential_fingerprint(
            &self,
            salt: &[u8],
            provider_key: &str,
            account_id: &str,
            workspace_id: Option<&str>,
        ) -> Option<String> {
            self.inner
                .credential_fingerprint(salt, provider_key, account_id, workspace_id)
        }
        async fn identity(&self) -> Result<ChatIdentity, ChatError> {
            self.inner.identity().await
        }
        async fn fetch_page(
            &self,
            channel: &ChannelId,
            limit: u16,
            before: Option<&MessageId>,
            after: Option<&MessageId>,
        ) -> Result<Vec<Message>, ChatError> {
            self.inner.fetch_page(channel, limit, before, after).await
        }
        async fn post_message(
            &self,
            channel: &ChannelId,
            content: &str,
            reply_to: Option<&MessageId>,
        ) -> Result<Message, ChatError> {
            self.inner.post_message(channel, content, reply_to).await
        }
    }

    fn slack_claim(source: &str) -> SourceClaim {
        if source.starts_with('C') || source.contains("slack.com") {
            SourceClaim::Certain
        } else {
            SourceClaim::Never
        }
    }

    fn possible(_source: &str) -> SourceClaim {
        SourceClaim::Possible
    }

    fn channel(id: &str, provider: &str) -> ChannelInfo {
        ChannelInfo {
            id: ChannelId(id.to_owned()),
            label: id.to_owned(),
            writable: true,
            alias: None,
            added: false,
            provider: Some(provider.to_owned()),
            write_source: None,
        }
    }

    struct Pair {
        router: ChatRouter,
        gchat: Arc<FakeDiscord>,
        slack: Arc<FakeDiscord>,
    }

    fn pair() -> Pair {
        let gchat = Arc::new(FakeDiscord::new());
        let slack = Arc::new(FakeDiscord::new());
        let entry =
            |key: &str, name: &'static str, inner: &Arc<FakeDiscord>, claim, poll| ProviderEntry {
                key: key.to_owned(),
                namespace: format!("ns:{key}"),
                client: Arc::new(Named {
                    inner: Arc::clone(inner),
                    name,
                    claim,
                }),
                live_poll_seconds: poll,
            };
        let router = ChatRouter::new(
            vec![
                entry("gchat", "Google Chat", &gchat, possible, 0),
                entry("slack", "Slack", &slack, slack_claim, 15),
            ],
            None,
        );
        router.replace_routes(&[channel("900", "gchat"), channel("C0123ABCDE", "slack")]);
        Pair {
            router,
            gchat,
            slack,
        }
    }

    #[tokio::test]
    async fn each_channel_is_read_and_posted_through_the_provider_that_owns_it() {
        let Pair {
            router,
            gchat,
            slack,
        } = pair();
        let space = ChannelId("900".to_owned());
        let team = ChannelId("C0123ABCDE".to_owned());
        gchat.seed(&space, "ada", "from chat");
        slack.seed(&team, "grace", "from slack");

        let read = router.fetch_recent(&team, 10).await.expect("slack read");
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].content, "from slack");
        let read = router.fetch_recent(&space, 10).await.expect("chat read");
        assert_eq!(read[0].content, "from chat");

        router
            .post_message(&team, "hello", None)
            .await
            .expect("post");
        assert_eq!(slack.posted().len(), 1);
        assert!(
            gchat.posted().is_empty(),
            "a post must reach only the owning provider"
        );

        assert_eq!(router.key_for(&team).as_deref(), Some("slack"));
        assert_eq!(router.provider_name(), "Google Chat and Slack");
        // `#3471`: a channel's name comes from the backend that serves it, and a
        // channel none of them serves gets no name to guess with.
        assert_eq!(router.provider_name_for(&team), Some("Slack"));
        assert_eq!(router.provider_name_for(&space), Some("Google Chat"));
        assert_eq!(router.provider_name_for(&ChannelId("777".to_owned())), None);
    }

    #[tokio::test]
    async fn a_channel_no_provider_owns_is_refused_rather_than_sent_somewhere() {
        let Pair { router, .. } = pair();
        let stray = ChannelId("777".to_owned());
        assert!(matches!(
            router.fetch_recent(&stray, 1).await,
            Err(ChatError::Refused(_))
        ));
        // A single provider has always answered for every channel, routed or not.
        let fake = Arc::new(FakeDiscord::new());
        fake.seed(&stray, "ada", "hi");
        let single = ChatRouter::single(fake, "ns", 0);
        assert_eq!(
            single.fetch_recent(&stray, 1).await.expect("single").len(),
            1
        );
    }

    #[tokio::test]
    async fn registration_goes_to_the_provider_that_recognises_the_reference() {
        let Pair {
            router,
            gchat,
            slack,
        } = pair();
        let team = ChannelId("C0999ZZZZZ".to_owned());
        let space = ChannelId("901".to_owned());
        slack.enable_channel_registration(&team, false, true);
        gchat.enable_channel_registration(&space, true, false);

        // Certain beats possible.
        let registered = router
            .register_channel("https://acme.slack.com/archives/C0999ZZZZZ", "team")
            .await
            .expect("slack registration");
        assert_eq!(registered.id, team);
        assert_eq!(router.key_for(&team).as_deref(), Some("slack"));
        assert!(gchat.registration_calls().is_empty());

        // Only the bridge might own a reference nobody is certain of.
        let registered = router
            .register_channel("https://chat.example/room/1", "space")
            .await
            .expect("bridge registration");
        assert_eq!(registered.id, space);
        assert_eq!(router.key_for(&space).as_deref(), Some("gchat"));

        // An explicit key wins, and the key is not part of what the provider sees.
        router
            .register_channel("gchat:C0-looks-like-slack", "forced")
            .await
            .expect("explicit provider");
        assert_eq!(
            gchat
                .registration_calls()
                .last()
                .map(|(source, _)| source.as_str()),
            Some("C0-looks-like-slack")
        );
    }

    #[tokio::test]
    async fn an_ambiguous_reference_asks_for_a_provider_key() {
        let one = Arc::new(FakeDiscord::new());
        let two = Arc::new(FakeDiscord::new());
        one.enable_channel_registration(&ChannelId("1".to_owned()), false, false);
        two.enable_channel_registration(&ChannelId("2".to_owned()), false, false);
        let entry = |key: &str, inner: &Arc<FakeDiscord>| ProviderEntry {
            key: key.to_owned(),
            namespace: key.to_owned(),
            client: Arc::new(Named {
                inner: Arc::clone(inner),
                name: "Bridge",
                claim: possible,
            }),
            live_poll_seconds: 0,
        };
        let router = ChatRouter::new(vec![entry("a", &one), entry("b", &two)], None);
        let error = router
            .register_channel("room/1", "x")
            .await
            .expect_err("ambiguous");
        assert!(error.to_string().contains("a, b"), "{error}");
        assert_eq!(
            router
                .register_channel("b:room/1", "x")
                .await
                .expect("named")
                .id,
            ChannelId("2".to_owned())
        );
    }

    #[tokio::test]
    async fn a_registration_colliding_with_another_providers_channel_is_undone() {
        let Pair { router, gchat, .. } = pair();
        // The bridge claims to have just created a channel whose id Slack already owns.
        let taken = ChannelId("C0123ABCDE".to_owned());
        gchat.enable_channel_registration(&taken, true, false);
        let error = router
            .register_channel("room/2", "clash")
            .await
            .expect_err("collision");
        assert!(error.to_string().contains("Slack"), "{error}");
        assert_eq!(gchat.unregistration_calls(), std::slice::from_ref(&taken));
        assert_eq!(router.key_for(&taken).as_deref(), Some("slack"));
    }

    #[tokio::test]
    async fn discovery_walks_every_provider_behind_one_cursor() {
        let Pair {
            router,
            gchat,
            slack,
        } = pair();
        let entry = |source: &str, name: &str| DirectoryEntry {
            source: source.to_owned(),
            name: name.to_owned(),
            registered_channel_id: None,
        };
        gchat.enable_channel_registration(&ChannelId("9".to_owned()), false, false);
        gchat.enable_channel_directory(
            vec![entry("spaces/A", "Alpha"), entry("spaces/B", "Beta")],
            false,
        );
        slack.enable_channel_registration(&ChannelId("C1".to_owned()), false, false);
        slack.enable_channel_directory(vec![entry("C0123ABCDE", "#team")], false);

        let mut cursor = None;
        let mut seen = Vec::new();
        for _ in 0..5 {
            let page = router
                .discover_channels(&DirectoryRequest {
                    query: None,
                    cursor: cursor.clone(),
                    limit: 1,
                })
                .await
                .expect("page");
            seen.extend(page.entries.into_iter().map(|entry| entry.source));
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        // Slack's own ids reach Slack unqualified; the bridge's references are bare too, because
        // it is the only provider that would take them.
        assert_eq!(seen, ["spaces/A", "spaces/B", "C0123ABCDE"]);
        assert!(router
            .discover_channels(&DirectoryRequest {
                query: None,
                cursor: Some("forged".to_owned()),
                limit: 1,
            })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn one_providers_walk_asks_only_that_provider_and_ends_with_its_last_page() {
        let Pair {
            router,
            gchat,
            slack,
        } = pair();
        let entry = |source: &str, name: &str| DirectoryEntry {
            source: source.to_owned(),
            name: name.to_owned(),
            registered_channel_id: None,
        };
        gchat.enable_channel_registration(&ChannelId("9".to_owned()), false, false);
        gchat.enable_channel_directory(vec![entry("spaces/A", "Alpha")], false);
        slack.enable_channel_registration(&ChannelId("C1".to_owned()), false, false);
        slack.enable_channel_directory(
            vec![entry("C0123ABCDE", "#team"), entry("C0999ZZZZZ", "#other")],
            false,
        );
        let ask = |cursor: Option<String>| DirectoryRequest {
            query: None,
            cursor,
            limit: 1,
        };
        let first = router
            .discover_channels_of("slack", &ask(None))
            .await
            .expect("first page");
        assert_eq!(first.entries[0].source, "C0123ABCDE");
        let second = router
            .discover_channels_of("slack", &ask(first.next_cursor.clone()))
            .await
            .expect("second page");
        assert_eq!(second.entries[0].source, "C0999ZZZZZ");
        assert_eq!(
            second.next_cursor, None,
            "the walk moved on to another provider"
        );
        assert!(gchat.directory_calls().is_empty());
        // Slack's cursor is no cursor for the bridge, and an unknown key is refused.
        assert!(router
            .discover_channels_of("gchat", &ask(first.next_cursor))
            .await
            .is_err());
        assert!(router
            .discover_channels_of("teams", &ask(None))
            .await
            .is_err());
        assert!(gchat.directory_calls().is_empty());
    }

    #[test]
    fn a_key_in_front_of_a_reference_is_split_off_only_when_it_is_configured() {
        let Pair { router, .. } = pair();
        assert_eq!(
            router.split_key("slack:C0123ABCDE"),
            (Some("slack"), "C0123ABCDE")
        );
        assert_eq!(
            router.split_key("https://chat.example/room/1"),
            (None, "https://chat.example/room/1")
        );
        assert_eq!(router.split_key("teams:x"), (None, "teams:x"));
        assert_eq!(router.registrar_key("C0999ZZZZZ"), Some("slack"));
        assert_eq!(router.registrar_key("gchat:C0999ZZZZZ"), Some("gchat"));
    }

    #[test]
    fn a_channel_is_bound_to_a_named_provider_unless_another_holds_it() {
        let Pair { router, .. } = pair();
        let fresh = ChannelId("901".to_owned());
        router.bind_key(&fresh, "gchat").expect("bind");
        assert_eq!(router.key_for(&fresh).as_deref(), Some("gchat"));
        let taken = ChannelId("C0123ABCDE".to_owned());
        assert!(router.bind_key(&taken, "gchat").is_err());
        assert_eq!(router.key_for(&taken).as_deref(), Some("slack"));
        assert!(router.bind_key(&fresh, "teams").is_err());
        // The allowlist is what routes: a binding it does not hold goes with the next redraw.
        router.replace_routes(&[channel("C0123ABCDE", "slack")]);
        assert_eq!(router.key_for(&fresh), None);
    }

    #[test]
    fn only_the_later_of_two_providers_sharing_a_namespace_is_shadowed() {
        let entry = |key: &str, namespace: &str| ProviderEntry {
            key: key.to_owned(),
            namespace: namespace.to_owned(),
            client: Arc::new(Named {
                inner: Arc::new(FakeDiscord::new()),
                name: "Slack",
                claim: slack_claim,
            }),
            live_poll_seconds: 0,
        };
        let router = ChatRouter::new(
            vec![
                entry("work", "slack:api"),
                entry("other", "bridge"),
                entry("home", "slack:api"),
            ],
            None,
        );
        assert!(router.namespace_owner_before("work").is_none());
        assert!(router.namespace_owner_before("other").is_none());
        assert_eq!(
            router
                .namespace_owner_before("home")
                .map(|first| first.key.as_str()),
            Some("work")
        );
        assert!(router.namespace_owner_before("teams").is_none());
    }

    #[test]
    fn namespaces_resolve_to_providers_and_unknown_ones_to_the_default() {
        let Pair { router, .. } = pair();
        assert_eq!(router.key_for_namespace(Some("ns:slack")), Some("slack"));
        assert_eq!(
            router.key_for_namespace(Some("ns:gone")),
            None,
            "no default among several"
        );
        assert!(router.knows_namespace("ns:gchat"));
        assert!(!router.knows_namespace("ns:gone"));
        assert_eq!(
            router.self_author_id(),
            None,
            "several providers have no single self"
        );
    }

    #[test]
    fn the_voice_agent_hears_each_channels_service_only_where_there_are_several() {
        let Pair { router, .. } = pair();
        let names = router.service_names();
        let team = channel("C0123ABCDE", "slack");
        assert_eq!(names.describe(&team), "C0123ABCDE on Slack (id C0123ABCDE)");
        assert_eq!(names.keys_named(" slack "), ["slack"]);
        let stray = ChannelInfo {
            provider: None,
            ..channel("777", "gchat")
        };
        assert_eq!(names.describe(&stray), "777 (id 777)");
        // One provider: nothing changes.
        let single = ChatRouter::single(Arc::new(FakeDiscord::new()), "ns", 0);
        assert_eq!(
            single.service_names().describe(&channel("1", "discord")),
            "1 (id 1)"
        );
        // Two services with one name are told apart by key.
        let entry = |key: &str| ProviderEntry {
            key: key.to_owned(),
            namespace: key.to_owned(),
            client: Arc::new(Named {
                inner: Arc::new(FakeDiscord::new()),
                name: "Slack",
                claim: slack_claim,
            }),
            live_poll_seconds: 0,
        };
        let twins = ChatRouter::new(vec![entry("work"), entry("home")], None);
        assert_eq!(
            twins.service_names().describe(&channel("C1", "home")),
            "C1 on Slack (home) (id C1)"
        );
    }

    #[test]
    fn display_names_read_as_a_list() {
        let fake = || -> Arc<dyn ChatClient> { Arc::new(FakeDiscord::new()) };
        let entry = |key: &str, name: &'static str| ProviderEntry {
            key: key.to_owned(),
            namespace: key.to_owned(),
            client: Arc::new(Named {
                inner: Arc::new(FakeDiscord::new()),
                name,
                claim: possible,
            }),
            live_poll_seconds: 0,
        };
        assert_eq!(ChatRouter::single(fake(), "", 0).provider_name(), "Discord");
        let three = ChatRouter::new(
            vec![
                entry("a", "Discord"),
                entry("b", "Slack"),
                entry("c", "Google Chat"),
            ],
            Some("a"),
        );
        assert_eq!(three.provider_name(), "Discord, Slack, and Google Chat");
        assert_eq!(three.self_author_id().as_deref(), Some("Discord-self"));
    }
    #[tokio::test]
    async fn a_pending_provider_is_never_skipped_for_the_next_one() {
        // `#3201 vibe-talk-directory-pending-first`: pending has no cursor by
        // contract, so the unscoped walk must not substitute the next
        // provider's; scoped, pending propagates.
        let Pair {
            router,
            gchat,
            slack,
        } = pair();
        let entry = |source: &str, name: &str| DirectoryEntry {
            source: source.to_owned(),
            name: name.to_owned(),
            registered_channel_id: None,
        };
        gchat.enable_channel_registration(&ChannelId("9".to_owned()), false, false);
        gchat.enable_channel_directory(vec![entry("spaces/A", "Alpha")], false);
        gchat.set_directory_pending(true);
        slack.enable_channel_registration(&ChannelId("C1".to_owned()), false, false);
        slack.enable_channel_directory(vec![entry("C0123ABCDE", "#team")], false);
        let ask = DirectoryRequest {
            query: None,
            cursor: None,
            limit: 2,
        };
        let page = router.discover_channels(&ask).await.expect("pending");
        assert!(page.pending && page.partial);
        assert_eq!(page.next_cursor, None, "the cold provider was skipped");
        assert_eq!(page.entries[0].source, "spaces/A");
        assert!(slack.directory_calls().is_empty());
        let scoped = router
            .discover_channels_of("gchat", &ask)
            .await
            .expect("scoped");
        assert!(scoped.pending && scoped.next_cursor.is_none());
        gchat.set_directory_pending(false);
        let page = router.discover_channels(&ask).await.expect("landed");
        assert!(
            !page.pending && page.next_cursor.is_some(),
            "the walk never resumed"
        );
    }
    #[tokio::test]
    async fn a_hung_providers_directory_refresh_blocks_no_other() {
        // `#3201`: refresh and warm run per provider concurrently.
        let Pair {
            router,
            gchat,
            slack,
        } = pair();
        let router = Arc::new(router);
        for warm in [false, true] {
            let gate = gchat.hold_directory_refreshes();
            let before = slack.directory_refreshes();
            let behind = {
                let router = router.clone();
                tokio::spawn(async move {
                    if warm {
                        router.warm_channel_directory().await;
                    } else {
                        router.refresh_channel_directory().await;
                    }
                })
            };
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                while slack.directory_refreshes() == before {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the other provider refreshed while one was hung");
            gate.add_permits(1);
            behind.await.expect("refresh");
        }
    }
}
