//! The farm server's shelf of container images, and who may have each one.
//!
//! An image is a single archive written by `podman save --format
//! oci-archive`, named by the digest a job pins. Every image is called
//! [`FARM_IMAGE`], so the name says nothing about the work, and a worker's
//! default runner accepts that name and no other.
//!
//! Treat every managed archive as potentially carrying private model
//! weights. Only workers approved locally for a trusted owner may receive
//! offers, downloads or jobs, even when a worker reports a cached digest.
//! The exception is an image the operator has named public ([`set_public`]):
//! every registered worker may have it.

use crate::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Seek as _, SeekFrom};

/// The only repository name a farm image may have.
pub const FARM_IMAGE: &str = "localhost/farm-image";
pub use shared::IMAGE_CHUNK_MAX;
const IMAGE_SCHEMA: &str = "farmd/image/v1";
const TRUSTED: &str = "trusted-owners.json";
const PUBLIC: &str = "public-images.json";

/// One image on the shelf.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FarmImage {
    schema: String,
    /// What a worker is told about it.
    pub offer: ImageOffer,
    /// When it was added.
    pub added_ms: u64,
}

fn shelf(state: &Path) -> PathBuf {
    state.join("images")
}
fn archive_path(state: &Path, digest: &str) -> PathBuf {
    shelf(state).join(format!("{digest}.tar"))
}
fn record_path(state: &Path, digest: &str) -> PathBuf {
    shelf(state).join(format!("{digest}.json"))
}

/// The image with this digest, if it is on the shelf. A record that cannot be
/// read is an error, never an image anyone may have.
pub(crate) fn find(state: &Path, digest: &str) -> Result<Option<FarmImage>, String> {
    if !sha256_id(digest) {
        return Err("bad-image-digest: want 64 lowercase hex".into());
    }
    let path = record_path(state, digest);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("image record {}: {e}", path.display())),
    };
    let image: FarmImage = serde_json::from_slice(&bytes)
        .map_err(|e| format!("image record {}: {e}", path.display()))?;
    if image.schema != IMAGE_SCHEMA || oci_image_digest(&image.offer.image) != Some(digest) {
        return Err(format!("image record {}: wrong image", path.display()));
    }
    Ok(Some(image))
}

/// Server-local decisions. An owner label is private to the operator.
/// Bind each worker to the credential approved for that owner. A reused
/// registration name alone must not inherit a previous owner's access.
type Trust = BTreeMap<String, BTreeMap<String, String>>;

fn grants(state: &Path) -> Result<Trust, String> {
    match std::fs::read(shelf(state).join(TRUSTED)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "bad-trusted-owners".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Trust::new()),
        Err(e) => Err(format!("trusted owners: {e}")),
    }
}

fn worker_key(state: &Path, id: &str) -> Option<String> {
    if !safe_id(id) {
        return None;
    }
    let bytes = std::fs::read(state.join("tokens").join(format!("{id}.json"))).ok()?;
    let record: TokenRecord = serde_json::from_slice(&bytes).ok()?;
    (record.id == id && record.role == "worker" && sha256_id(&record.sha256))
        .then_some(record.sha256)
}

/// Show effective approvals without revealing credential fingerprints.
pub fn trusted(state: &Path) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let mut out = BTreeMap::new();
    for (owner, ids) in grants(state)? {
        let current = ids
            .into_iter()
            .filter_map(|(id, key)| (worker_key(state, &id).as_ref() == Some(&key)).then_some(id))
            .collect();
        out.insert(owner, current);
    }
    Ok(out)
}

/// Replace one approved owner's worker set. An empty set revokes approval.
pub fn set_trusted(state: &Path, owner: &str, workers: &BTreeSet<String>) -> Result<(), String> {
    if !safe_id(owner) {
        return Err("bad-owner: use a private local identifier".into());
    }
    let _lock = server::txn_lock(state)?;
    let mut all = grants(state)?;
    all.remove(owner);
    let mut approved = BTreeMap::new();
    for id in workers {
        if all.values().any(|ids| ids.contains_key(id)) {
            return Err(format!("worker already assigned to another owner: {id}"));
        }
        let key = worker_key(state, id).ok_or_else(|| format!("no registered worker: {id}"))?;
        approved.insert(id.clone(), key);
    }
    if !approved.is_empty() {
        all.insert(owner.to_owned(), approved);
    }
    atomic_write(
        &shelf(state).join(TRUSTED),
        serde_json::to_string_pretty(&all).unwrap().as_bytes(),
    )
}

/// Digests every registered worker may have. An unreadable list is an error,
/// never an empty or a longer one.
pub fn public(state: &Path) -> Result<BTreeSet<String>, String> {
    match std::fs::read(shelf(state).join(PUBLIC)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "bad-public-images".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(format!("public images: {e}")),
    }
}

/// Let every registered worker have this image, or take that back.
pub fn set_public(state: &Path, digest: &str, on: bool) -> Result<(), String> {
    let _lock = server::txn_lock(state)?;
    let mut all = public(state)?;
    if on {
        find(state, digest)?.ok_or("no-such-image")?;
        all.insert(digest.to_owned());
    } else if !all.remove(digest) {
        return Err("not-a-public-image".into());
    }
    atomic_write(
        &shelf(state).join(PUBLIC),
        serde_json::to_string_pretty(&all).unwrap().as_bytes(),
    )
}

fn may_have(state: &Path, worker: &str, digest: &str) -> Result<bool, String> {
    let Some(key) = worker_key(state, worker) else {
        return Ok(false);
    };
    if public(state)?.contains(digest) {
        return Ok(true);
    }
    Ok(grants(state)?
        .values()
        .any(|ids| ids.get(worker) == Some(&key)))
}

/// Owner-installed images outside the farm namespace need no shelf entry.
/// A deleted farm archive must not become public just because it is cached.
pub(crate) fn may_run(state: &Path, worker: &str, image: &str) -> bool {
    let Some(digest) = oci_image_digest(image) else {
        return false;
    };
    match find(state, digest) {
        Ok(None) => image
            .split_once('@')
            .is_none_or(|(repo, _)| repo != FARM_IMAGE),
        Ok(Some(_)) => may_have(state, worker, digest).unwrap_or(false),
        Err(e) => {
            eprintln!("farmd serve: {e}");
            false
        }
    }
}

/// The offer for `image`, when it is on the shelf and `worker` may have it.
pub(crate) fn offer(state: &Path, worker: &str, image: &str) -> Option<ImageOffer> {
    let digest = oci_image_digest(image)?;
    let found = find(state, digest).ok().flatten()?;
    (found.offer.image == image && may_have(state, worker, digest).unwrap_or(false))
        .then_some(found.offer)
}

/// Open one piece of an image for `worker`. An image kept back and an image
/// that does not exist answer the same.
pub(crate) fn open_piece(
    state: &Path,
    worker: &str,
    digest: &str,
    offset: u64,
    len: u64,
) -> Result<(std::fs::File, u64), String> {
    let found = find(state, digest)?;
    let image = match found {
        Some(i) if may_have(state, worker, digest)? => i,
        _ => return Err("no-such-image".into()),
    };
    if len == 0 || len > IMAGE_CHUNK_MAX || offset >= image.offer.bytes {
        return Err("bad-image-range".into());
    }
    let mut f = std::fs::File::open(archive_path(state, digest))
        .map_err(|e| format!("image-missing: {digest}: {e}"))?;
    f.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("image-seek: {digest}: {e}"))?;
    Ok((f, len.min(image.offer.bytes - offset)))
}

/// Read the pinned digest out of an archive, refusing one that carries several
/// images or a name other than [`FARM_IMAGE`].
fn archive_digest(archive: &Path) -> Result<String, String> {
    let out = std::process::Command::new("tar")
        .arg("-xOf")
        .arg(archive)
        .arg("index.json")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    let index: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|_| {
        "bad-image-archive: no index.json; make it with podman save --format oci-archive"
    })?;
    let manifests = index["manifests"].as_array().map_or(&[][..], Vec::as_slice);
    let [manifest] = manifests else {
        return Err(format!(
            "bad-image-archive: {} images in it, want one",
            manifests.len()
        ));
    };
    let name = manifest["annotations"]["org.opencontainers.image.ref.name"]
        .as_str()
        .unwrap_or("");
    if name.split_once(':').map(|(repo, _)| repo) != Some(FARM_IMAGE) {
        return Err(format!(
            "bad-image-name: {name:?}; name it {FARM_IMAGE}:TAG first, so a worker's owner sees no job names"
        ));
    }
    manifest["digest"]
        .as_str()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| sha256_id(d))
        .map(str::to_string)
        .ok_or_else(|| "bad-image-archive: no sha256 digest".into())
}

/// Put an archive on the shelf.
pub fn add(state: &Path, archive: &Path, unpacked_bytes: u64) -> Result<FarmImage, String> {
    secure_state_root(state)?;
    if unpacked_bytes == 0 || unpacked_bytes > 1 << 45 {
        return Err("bad-unpacked-bytes: want the Size from podman image inspect".into());
    }
    let digest = archive_digest(archive)?;
    if let Some(old) = find(state, &digest)? {
        return Ok(old);
    }
    std::fs::create_dir_all(shelf(state)).map_err(|e| format!("image shelf: {e}"))?;
    let tmp = shelf(state).join(format!(".{digest}.{}.tmp", std::process::id()));
    let kept = (|| {
        let mut from =
            std::fs::File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
        let mut to = std::fs::File::create(&tmp).map_err(|e| format!("image copy: {e}"))?;
        std::io::copy(&mut from, &mut to).map_err(|e| format!("image copy: {e}"))?;
        to.sync_all().map_err(|e| format!("image copy: {e}"))?;
        let (sha256, bytes) =
            sha256_reader(std::fs::File::open(&tmp).map_err(|e| format!("image copy: {e}"))?)?;
        let image = FarmImage {
            schema: IMAGE_SCHEMA.into(),
            offer: ImageOffer {
                image: format!("{FARM_IMAGE}@sha256:{digest}"),
                sha256,
                bytes,
                unpacked_bytes,
            },
            added_ms: now_ms(),
        };
        std::fs::rename(&tmp, archive_path(state, &digest))
            .map_err(|e| format!("image copy: {e}"))?;
        atomic_write(
            &record_path(state, &digest),
            serde_json::to_string_pretty(&image).unwrap().as_bytes(),
        )?;
        Ok(image)
    })();
    if kept.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    kept
}

/// Every image on the shelf, oldest first.
pub fn list(state: &Path) -> Result<Vec<FarmImage>, String> {
    let mut out = vec![];
    let entries = match std::fs::read_dir(shelf(state)) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(format!("image shelf: {e}")),
    };
    for entry in entries {
        let name = entry.map_err(|e| format!("image shelf: {e}"))?.file_name();
        if let Some(digest) = name.to_str().and_then(|n| n.strip_suffix(".json")) {
            if sha256_id(digest) {
                out.extend(find(state, digest)?);
            }
        }
    }
    out.sort_by_key(|i| (i.added_ms, i.offer.image.clone()));
    Ok(out)
}

/// Take an image off the shelf. Workers that hold it keep it until they need the room.
pub fn remove(state: &Path, digest: &str) -> Result<(), String> {
    if find(state, digest)?.is_none() {
        return Err("no-such-image".into());
    }
    // The approval was for this image's life on the shelf, not for a later return.
    if public(state)?.contains(digest) {
        set_public(state, digest, false)?;
    }
    std::fs::remove_file(record_path(state, digest)).map_err(|e| format!("image record: {e}"))?;
    std::fs::remove_file(archive_path(state, digest)).map_err(|e| format!("image archive: {e}"))
}

/// SHA-256 and length of a stream.
pub(crate) fn sha256_reader(mut from: impl std::io::Read) -> Result<(String, u64), String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let n = from.read(&mut buf).map_err(|e| format!("read: {e}"))?;
        if n == 0 {
            return Ok((hex(&hash.finalize()), total));
        }
        hash.update(&buf[..n]);
        total += n as u64;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Read as _;

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("farmd-{name}-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An archive with the one file `add` reads, and padding to download.
    pub(crate) fn archive(dir: &Path, name: &str, digest: &str) -> PathBuf {
        let index = json!({"schemaVersion": 2, "manifests": [{
            "digest": format!("sha256:{digest}"),
            "annotations": {"org.opencontainers.image.ref.name": name},
        }]});
        std::fs::write(dir.join("index.json"), index.to_string()).unwrap();
        std::fs::write(dir.join("layer"), vec![7u8; 3 << 20]).unwrap();
        let out = dir.join(format!("{}.tar", &digest[..8]));
        assert!(std::process::Command::new("tar")
            .arg("-cf")
            .arg(&out)
            .arg("-C")
            .arg(dir)
            .args(["index.json", "layer"])
            .status()
            .unwrap()
            .success());
        out
    }

    #[test]
    fn private_images_require_current_approval_for_each_owner() {
        let dir = scratch("image-audience");
        let state = dir.join("state");
        let digest = "a".repeat(64);
        let image = add(&state, &archive(&dir, "localhost/farm-image:x", &digest), 9)
            .unwrap()
            .offer
            .image;
        for id in ["ours", "guest", "second"] {
            server::mint(&state, id, "worker").unwrap();
        }
        assert!(offer(&state, "ours", &image).is_none());
        set_trusted(&state, "local", &BTreeSet::from(["ours".to_string()])).unwrap();
        assert!(offer(&state, "ours", &image).is_some());
        assert!(may_run(&state, "ours", &image));
        assert!(open_piece(&state, "ours", &digest, 0, 10).is_ok());
        assert!(offer(&state, "guest", &image).is_none());
        assert!(!may_run(&state, "guest", &image));
        let refused = open_piece(&state, "guest", &digest, 0, 10).unwrap_err();
        let absent = open_piece(&state, "guest", &"c".repeat(64), 0, 10).unwrap_err();
        assert_eq!(refused, absent);
        let invited = BTreeSet::from(["guest".to_owned(), "second".to_owned()]);
        set_trusted(&state, "invited", &invited).unwrap();
        assert!(offer(&state, "guest", &image).is_some());
        assert!(may_run(&state, "guest", &image));
        assert!(open_piece(&state, "guest", &digest, 0, 10).is_ok());
        assert!(set_trusted(&state, "different", &invited).is_err());
        std::fs::remove_file(state.join("tokens/guest.json")).unwrap();
        server::mint(&state, "guest", "worker").unwrap();
        assert!(!may_run(&state, "guest", &image));
        assert!(may_run(&state, "second", &image));
        set_trusted(&state, "invited", &BTreeSet::new()).unwrap();
        assert!(!may_run(&state, "second", &image));
        assert!(may_run(&state, "ours", &image));
        std::fs::write(shelf(&state).join(TRUSTED), "not json").unwrap();
        assert!(!may_run(&state, "ours", &image));
        std::fs::remove_file(shelf(&state).join(TRUSTED)).unwrap();
        set_trusted(&state, "local", &BTreeSet::from(["ours".to_string()])).unwrap();
        std::fs::write(record_path(&state, &digest), "not json").unwrap();
        assert!(!may_run(&state, "ours", &image));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_public_image_goes_to_every_registered_worker_and_no_other_image_does() {
        let dir = scratch("image-public");
        let state = dir.join("state");
        let (open, kept) = ("a".repeat(64), "b".repeat(64));
        let shelve = |digest: &str| {
            let tar = archive(&dir, "localhost/farm-image:x", digest);
            add(&state, &tar, 9).unwrap().offer.image
        };
        let (image, private) = (shelve(&open), shelve(&kept));
        server::mint(&state, "guest", "worker").unwrap();
        server::mint(&state, "asker", "submitter").unwrap();
        assert!(!may_run(&state, "guest", &image));
        set_public(&state, &open, true).unwrap();
        assert!(may_run(&state, "guest", &image) && offer(&state, "guest", &image).is_some());
        assert!(open_piece(&state, "guest", &open, 0, 10).is_ok());
        for w in ["asker", "nobody"] {
            assert!(!may_run(&state, w, &image), "{w}");
        }
        assert!(!may_run(&state, "guest", &private));
        assert!(open_piece(&state, "guest", &kept, 0, 10).is_err());
        assert!(set_public(&state, &"c".repeat(64), true).is_err());
        // An unreadable list opens nothing, and leaving the shelf ends the approval.
        let list = std::fs::read(shelf(&state).join(PUBLIC)).unwrap();
        std::fs::write(shelf(&state).join(PUBLIC), "not json").unwrap();
        assert!(!may_run(&state, "guest", &image));
        std::fs::write(shelf(&state).join(PUBLIC), list).unwrap();
        remove(&state, &open).unwrap();
        shelve(&open);
        assert!(!may_run(&state, "guest", &image));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_neutral_name_goes_on_the_shelf() {
        let dir = scratch("image-name");
        let state = dir.join("state");
        let digest = "d".repeat(64);
        for name in [
            "localhost/training:v4",
            "localhost/farm-image-training:v4",
            "",
        ] {
            let e = add(&state, &archive(&dir, name, &digest), 9).unwrap_err();
            assert!(e.starts_with("bad-image-name"), "{name}: {e}");
        }
        assert!(list(&state).unwrap().is_empty());
        let image = add(
            &state,
            &archive(&dir, "localhost/farm-image:v4", &digest),
            9,
        )
        .unwrap();
        assert_eq!(list(&state).unwrap(), std::slice::from_ref(&image));
        // Re-adding an archive cannot make it public.
        let again = archive(&dir, "localhost/farm-image:v4", &digest);
        assert_eq!(add(&state, &again, 9).unwrap(), image);
        server::mint(&state, "w", "worker").unwrap();
        let (mut f, len) = open_piece(&state, "w", &digest, 0, 10).err().map_or_else(
            || panic!("a machine that isn't ours was served"),
            |_| {
                set_trusted(&state, "local", &BTreeSet::from(["w".to_string()])).unwrap();
                open_piece(&state, "w", &digest, image.offer.bytes - 4, 10).unwrap()
            },
        );
        let mut tail = vec![];
        f.read_to_end(&mut tail).unwrap();
        assert_eq!((len, tail.len()), (4, 4));
        assert!(open_piece(&state, "w", &digest, image.offer.bytes, 1).is_err());
        assert!(open_piece(&state, "w", &digest, 0, IMAGE_CHUNK_MAX + 1).is_err());

        remove(&state, &digest).unwrap();
        assert!(!may_run(&state, "guest", &image.offer.image));
        assert!(list(&state).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
