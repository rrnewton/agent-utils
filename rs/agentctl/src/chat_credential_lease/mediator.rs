//! An executable socket adapter for bounded synthetic operations. This module
//! does not start a provider or pass credential bytes through the socket.

use super::{Access, Adapter, AdapterUnavailable, Grant, Lease, Phase};
use agent_queue::fsio::{
    atomic_json, open_private_lock, read_private_json, sync_directory, validate_private_directory,
};
use agent_queue::identity::{liveness, observe, ProcessIdentity, ProcessLiveness};
use agent_queue::queue::{directory_identity, verify_queue_lock, DirectoryIdentity};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::num::NonZeroU64;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod peer;

const LOCK: &str = "credential mediator lock";
const TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_LEN: usize = 17;
const SOCKET_NAME: &str = "request.sock";

/// Fixed operation vocabulary for synthetic providers. Arguments are fixture IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    /// Read an inbound channel or thread.
    Inbound(u64),
    /// Send an outbound channel message.
    Outbound(u64),
    /// Open a thread from a root message.
    OpenThread(u64),
    /// Reply within an existing thread.
    ReplyThread(u64),
}

impl Operation {
    fn parts(self) -> (u8, u64) {
        match self {
            Self::Inbound(id) => (1, id),
            Self::Outbound(id) => (2, id),
            Self::OpenThread(id) => (3, id),
            Self::ReplyThread(id) => (4, id),
        }
    }

    fn parse(code: u8, id: u64) -> Option<Self> {
        Some(match code {
            1 => Self::Inbound(id),
            2 => Self::Outbound(id),
            3 => Self::OpenThread(id),
            4 => Self::ReplyThread(id),
            _ => return None,
        })
    }
}

/// The mediator's trusted synchronous provider. Treat return values as
/// structured fixture receipt IDs. The executor must finish all work before
/// returning and keep credentials entirely on its side of the IPC boundary.
/// It must never spawn a credential-bearing child or retain an outstanding
/// authenticated connection after returning.
pub trait Provider {
    /// Execute an authorized fixture operation after exact peer and lease checks.
    fn execute(
        &mut self,
        grant: &Grant,
        actor: &ProcessIdentity,
        operation: Operation,
    ) -> Option<NonZeroU64>;
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Authority {
    bot: NonZeroU64,
    generation: u64,
    active: Option<Grant>,
}

/// One same-user mediator instance, serialized for its lifetime by a private
/// lock. The same user and alternate launch paths remain outside its trust boundary.
pub struct Mediator<P> {
    root: PathBuf,
    identity: DirectoryIdentity,
    lock: File,
    bot: NonZeroU64,
    listener: UnixListener,
    provider: P,
}

fn invalid() -> io::Error {
    io::Error::other("credential mediator authority unavailable")
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

// Linux has a short sun_path limit. Keep the actual socket on private scratch
// and resolve only the last component through the caller's open directory.
fn socket_address(directory: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd())).join(SOCKET_NAME)
}

impl<P: Provider> Mediator<P> {
    /// Initialize a fresh private directory. The caller attests that the
    /// synthetic provider has never exposed this fixture credential elsewhere.
    pub fn create(root: &Path, bot: NonZeroU64, provider: P) -> io::Result<Self> {
        let parent = root.parent().ok_or_else(invalid)?;
        validate_private_directory(parent, "mediator parent", false).map_err(|_| invalid())?;
        DirBuilder::new().mode(0o700).create(root)?;
        let root = root.canonicalize()?;
        let (identity, lock) = Self::take_lock(&root)?;
        Self::store(
            &root,
            &Authority {
                bot,
                generation: 0,
                active: None,
            },
        )?;
        sync_directory(parent).map_err(|_| invalid())?;
        Self::bind(root, identity, lock, bot, provider)
    }

    /// Reopen the existing authority after its previous mediator exited.
    /// Missing state is a refusal. The old socket is replaced under the singleton lock.
    pub fn open(root: &Path, bot: NonZeroU64, provider: P) -> io::Result<Self> {
        validate_private_directory(root, "mediator directory", false).map_err(|_| invalid())?;
        let root = root.canonicalize()?;
        let (identity, lock) = Self::take_lock(&root)?;
        Self::load(&root, bot)?;
        Self::bind(root, identity, lock, bot, provider)
    }

    /// Location of the credential-free local request socket.
    pub fn socket_path(&self) -> PathBuf {
        self.root.join(SOCKET_NAME)
    }

    /// Serve one bounded request. Every connection and message must come from
    /// the same live kernel process, and its exact identity must be listed in
    /// the held lease. No request ever returns credential material.
    pub fn serve_one(&mut self, lease: &Lease) -> io::Result<()> {
        if !peer::readable(self.listener.as_raw_fd(), TIMEOUT) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no mediator request",
            ));
        }
        let (mut stream, _) = self.listener.accept()?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;

        let result = peer::request(&mut stream).and_then(|(actor, frame)| {
            let generation = u64::from_be_bytes(frame[..8].try_into().ok()?);
            let operation =
                Operation::parse(frame[8], u64::from_be_bytes(frame[9..].try_into().ok()?))?;
            let status = lease.status().ok()?;
            let authority = self.authority().ok()?;
            let grant = authority.active?;
            if status.phase != Phase::Held
                || status.active.as_ref() != Some(&grant)
                || generation != grant.generation
                || !grant.holder.processes().any(|member| *member == actor)
                || liveness(&actor) != ProcessLiveness::Alive
            {
                return None;
            }
            self.provider.execute(&grant, &actor, operation)
        });
        // Zero denotes refusal. Provider errors and credential bytes are never
        // serialized. A disconnected peer cannot obtain a replacement result.
        stream.write_all(&result.map_or(0, NonZeroU64::get).to_be_bytes())
    }

    fn take_lock(root: &Path) -> io::Result<(DirectoryIdentity, File)> {
        let identity = directory_identity(root).map_err(|_| invalid())?;
        let path = root.join("mediator.lock");
        let lock = open_private_lock(&path, LOCK).map_err(|_| invalid())?;
        FileExt::try_lock_exclusive(&lock)?;
        verify_queue_lock(root, identity, &path, &lock, LOCK).map_err(|_| invalid())?;
        Ok((identity, lock))
    }

    fn bind(
        root: PathBuf,
        identity: DirectoryIdentity,
        lock: File,
        bot: NonZeroU64,
        provider: P,
    ) -> io::Result<Self> {
        let directory = open_directory(&root)?;
        let socket = socket_address(&directory);
        match fs::symlink_metadata(&socket) {
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&socket)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(invalid()),
        }
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            root,
            identity,
            lock,
            bot,
            listener,
            provider,
        })
    }

    fn authority(&self) -> io::Result<Authority> {
        verify_queue_lock(
            &self.root,
            self.identity,
            &self.root.join("mediator.lock"),
            &self.lock,
            LOCK,
        )
        .map_err(|_| invalid())?;
        Self::load(&self.root, self.bot)
    }

    fn load(root: &Path, bot: NonZeroU64) -> io::Result<Authority> {
        let value = read_private_json(&root.join("authority.json")).map_err(|_| invalid())?;
        let state: Authority = serde_json::from_value(value).map_err(|_| invalid())?;
        if state.bot != bot
            || state.active.as_ref().is_some_and(|grant| {
                grant.bot != bot
                    || grant.generation == 0
                    || grant.generation != state.generation
                    || !grant.holder.valid()
            })
        {
            return Err(invalid());
        }
        Ok(state)
    }

    fn store(root: &Path, authority: &Authority) -> io::Result<()> {
        let value = serde_json::to_value(authority).map_err(|_| invalid())?;
        atomic_json(&root.join("authority.json"), &value).map_err(|_| invalid())
    }
}

impl<P: Provider> Adapter for Mediator<P> {
    fn observe(&self, bot: NonZeroU64) -> std::result::Result<Access, AdapterUnavailable> {
        if self.bot != bot {
            return Err(AdapterUnavailable);
        }
        let state = self.authority().map_err(|_| AdapterUnavailable)?;
        Ok(match state.active {
            Some(grant) => Access::Exclusive(Box::new(grant)),
            None => Access::Fenced(state.generation),
        })
    }

    fn grant(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable> {
        let state = self.authority().map_err(|_| AdapterUnavailable)?;
        if grant.bot != self.bot
            || state.active.is_some()
            || state.generation.checked_add(1) != Some(grant.generation)
            || !grant.holder.valid()
            || grant
                .holder
                .processes()
                .any(|process| liveness(process) != ProcessLiveness::Alive)
        {
            return Err(AdapterUnavailable);
        }
        Self::store(
            &self.root,
            &Authority {
                bot: self.bot,
                generation: grant.generation,
                active: Some(grant.clone()),
            },
        )
        .map_err(|_| AdapterUnavailable)
    }

    fn fence(&mut self, grant: &Grant) -> std::result::Result<(), AdapterUnavailable> {
        let state = self.authority().map_err(|_| AdapterUnavailable)?;
        if grant.bot != self.bot {
            return Err(AdapterUnavailable);
        }
        match state.active {
            Some(active) if active == *grant => {}
            None if state.generation == grant.generation => return Ok(()),
            None if state.generation.checked_add(1) == Some(grant.generation) => {}
            _ => return Err(AdapterUnavailable),
        }
        // This executor completes all authenticated work under &mut self and
        // provisions no client-side credentials. By this point there is
        // nothing outstanding to flush, and no future request can use the grant.
        Self::store(
            &self.root,
            &Authority {
                bot: self.bot,
                generation: grant.generation,
                active: None,
            },
        )
        .map_err(|_| AdapterUnavailable)
    }
}

/// Submit one fixed-size request from the current process and read a synthetic
/// receipt ID. Refusal returns no ID.
pub fn request(
    socket: &Path,
    generation: u64,
    operation: Operation,
) -> io::Result<Option<NonZeroU64>> {
    if socket.file_name().and_then(|name| name.to_str()) != Some(SOCKET_NAME) {
        return Err(invalid());
    }
    let directory = open_directory(socket.parent().ok_or_else(invalid)?)?;
    let mut stream = UnixStream::connect(socket_address(&directory))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut ready = [0];
    stream.read_exact(&mut ready)?;
    if ready != [1] {
        return Err(invalid());
    }
    let (code, id) = operation.parts();
    let mut frame = [0; REQUEST_LEN];
    frame[..8].copy_from_slice(&generation.to_be_bytes());
    frame[8] = code;
    frame[9..].copy_from_slice(&id.to_be_bytes());
    if stream.write(&frame)? != frame.len() {
        return Err(invalid());
    }
    let mut reply = [0; 8];
    stream.read_exact(&mut reply)?;
    Ok(NonZeroU64::new(u64::from_be_bytes(reply)))
}

#[cfg(test)]
mod tests;
