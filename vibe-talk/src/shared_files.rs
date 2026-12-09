//! `#1697 slack-file-download-through-vibe-talk`: a shared file fetched once,
//! behind the server, for authorised readers.
//!
//! The cache is memory-only and bounded: file content is other people's, so it
//! never rests on disk here, and a file unshared upstream stops serving at
//! eviction or restart at the latest. An entry exists only after the provider
//! proved the file shared in its channel (see
//! [`crate::chat::ChatClient::fetch_shared_file`]); the key carries provider
//! and channel, so that proof is never borrowed across either. One lock is
//! held across a fetch: two agents racing one file cause exactly one upstream
//! fetch, and files are rare enough that serialising them costs nothing.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::chat::{ChatClient, ChatError, SharedFile};
use crate::model::ChannelId;

/// The most file content kept in memory, oldest out first.
pub const MAX_CACHED_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct Held {
    entries: HashMap<(String, String, String), Arc<SharedFile>>,
    order: Vec<(String, String, String)>,
    bytes: usize,
}

/// The server's shared-file cache.
#[derive(Default)]
pub struct SharedFiles {
    held: Mutex<Held>,
}

impl SharedFiles {
    /// `file_id` of `channel`, from memory or one provider fetch.
    ///
    /// # Errors
    ///
    /// The provider's refusal, unchanged: not shared there, too large, or
    /// unfetchable is loud, never an empty file.
    pub async fn file(
        &self,
        provider: &str,
        client: &dyn ChatClient,
        channel: &ChannelId,
        file_id: &str,
    ) -> Result<Arc<SharedFile>, ChatError> {
        let key = (
            provider.to_owned(),
            channel.as_str().to_owned(),
            file_id.to_owned(),
        );
        let mut held = self.held.lock().await;
        if let Some(file) = held.entries.get(&key) {
            return Ok(Arc::clone(file));
        }
        let file = Arc::new(client.fetch_shared_file(channel, file_id).await?);
        held.bytes += file.bytes.len();
        held.order.push(key.clone());
        held.entries.insert(key, Arc::clone(&file));
        while held.bytes > MAX_CACHED_BYTES && held.order.len() > 1 {
            let oldest = held.order.remove(0);
            if let Some(gone) = held.entries.remove(&oldest) {
                held.bytes -= gone.bytes.len();
            }
        }
        Ok(file)
    }
}
