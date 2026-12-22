//! The worker's side: the bare cache, the bundle, the worktree and the round-trip check.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::tree::{self, Listing, Mode};
use super::{RAW_ATTRIBUTES, git, nul_split, text};
use crate::core::{AttemptId, SourceRef};

/// Why the worker could not check the source out. Each text is a sentence for the job's log.
#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    /// The cache lacks a commit the bundle builds on, or the bundle is missing. A complete
    /// bundle would help.
    #[error("{0}")]
    Unavailable(String),
    /// The files on disk do not match the snapshot. Sending the source again would not help.
    #[error("The files on disk do not match the snapshot's tree:\n{}", .0.join("\n"))]
    Mismatch(Vec<String>),
    /// Something else went wrong on this machine.
    #[error("{0}")]
    Failed(String),
}

/// The bare cache for one repository URL, under `caches`.
fn cache_for(caches: &Path, remote: &str) -> PathBuf {
    let digest = hex::encode(Sha256::digest(remote.as_bytes()));
    caches.join(format!("{}.git", &digest[..16]))
}

/// Checks the snapshot out into `folder`, which must not exist yet, and checks the files on
/// disk against the snapshot's tree.
///
/// # Errors
///
/// [`CheckoutError::Unavailable`] when the bundle cannot be applied, [`CheckoutError::Mismatch`]
/// with the differing paths when the files do not match, and [`CheckoutError::Failed`] for
/// anything else.
pub fn checkout(
    caches: &Path,
    source: &SourceRef,
    bundle: &Path,
    folder: &Path,
    attempt: AttemptId,
) -> Result<(), CheckoutError> {
    let failed = |error: super::GitError| CheckoutError::Failed(error.to_string());
    for (what, value) in [
        ("repository address", &source.repo.0),
        ("commit", &source.commit.0),
        ("tree", &source.tree.0),
    ] {
        if value.starts_with('-') {
            return Err(CheckoutError::Failed(format!(
                "The {what} {value} starts with a dash, so Git would read it as an option. The worker refuses it."
            )));
        }
    }
    let cache = cache_for(caches, &source.repo.0);
    if !cache.join("HEAD").exists() {
        std::fs::create_dir_all(caches).map_err(|error| CheckoutError::Failed(error.to_string()))?;
        git(
            caches,
            [
                OsStr::new("init"),
                OsStr::new("--bare"),
                OsStr::new("-q"),
                OsStr::new("--"),
                cache.as_os_str(),
            ],
            None,
            &[],
        )
        .map_err(failed)?;
    }
    std::fs::write(cache.join("info/attributes"), RAW_ATTRIBUTES)
        .map_err(|error| CheckoutError::Failed(error.to_string()))?;
    let in_cache = |args: &[&OsStr]| {
        let mut full: Vec<&OsStr> = vec![OsStr::new("--git-dir"), cache.as_os_str()];
        full.extend_from_slice(args);
        git(caches, full, None, &[])
    };
    if let Err(error) = in_cache(&[
        "fetch".as_ref(),
        "--quiet".as_ref(),
        "--no-tags".as_ref(),
        "--".as_ref(),
        source.repo.0.as_ref(),
        "+refs/heads/*:refs/remotes/origin/*".as_ref(),
    ]) {
        // The bundle may carry everything, so a failed fetch is not the end. Verify decides.
        tracing::warn!(%error, "could not fetch the remote into the cache");
    }
    in_cache(&["bundle".as_ref(), "verify".as_ref(), "--".as_ref(), bundle.as_os_str()]).map_err(|error| {
        CheckoutError::Unavailable(format!(
            "The worker's cache lacks a commit the bundle builds on. {error}"
        ))
    })?;
    let attempt_ref = format!("refs/fleet/attempts/{attempt}");
    in_cache(&[
        "fetch".as_ref(),
        "--quiet".as_ref(),
        "--no-tags".as_ref(),
        "--".as_ref(),
        bundle.as_os_str(),
        format!("+refs/fleet/snapshot:{attempt_ref}").as_ref(),
    ])
    .map_err(failed)?;
    let fetched = text(&in_cache(&["rev-parse".as_ref(), attempt_ref.as_ref()]).map_err(failed)?);
    if fetched != source.commit.0 {
        return Err(CheckoutError::Unavailable(format!(
            "The bundle holds commit {fetched}, and the job names {}.",
            source.commit
        )));
    }
    // The round-trip check reads the job's tree, so that tree must be the commit's own.
    let committed = text(
        &in_cache(&[
            "rev-parse".as_ref(),
            "--verify".as_ref(),
            "--end-of-options".as_ref(),
            format!("{}^{{tree}}", source.commit.0).as_ref(),
        ])
        .map_err(failed)?,
    );
    if committed != source.tree.0 {
        return Err(CheckoutError::Mismatch(vec![format!(
            "The commit {} holds tree {committed}, and the job names tree {}.",
            source.commit.0, source.tree.0
        )]));
    }
    in_cache(&[
        "worktree".as_ref(),
        "add".as_ref(),
        "--quiet".as_ref(),
        "--detach".as_ref(),
        "--".as_ref(),
        folder.as_os_str(),
        source.commit.0.as_ref(),
    ])
    .map_err(failed)?;

    let listed = in_cache(&[
        "ls-tree".as_ref(),
        "-r".as_ref(),
        "-z".as_ref(),
        "--full-tree".as_ref(),
        "--end-of-options".as_ref(),
        source.tree.0.as_ref(),
    ])
    .map_err(failed)?;
    let expected = parse_listing(&listed);
    let gitlinks: Listing = expected
        .iter()
        .filter(|(_, (mode, _))| *mode == Mode::Gitlink)
        .map(|(path, entry)| (path.clone(), *entry))
        .collect();
    let on_disk = tree::read_disk(folder, &gitlinks).map_err(|error| CheckoutError::Failed(error.to_string()))?;
    if hex::encode(tree::tree_id(&on_disk)) == source.tree.0 {
        Ok(())
    } else {
        Err(CheckoutError::Mismatch(tree::differences(&expected, &on_disk, 20)))
    }
}

/// Parses `git ls-tree -r -z` output into a listing.
fn parse_listing(bytes: &[u8]) -> Listing {
    let mut listing = BTreeMap::new();
    for entry in nul_split(bytes) {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let mut fields = std::str::from_utf8(&entry[..tab]).unwrap_or_default().split(' ');
        let (Some(mode), Some(_kind), Some(id)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let (Some(mode), Ok(id)) = (Mode::parse(mode), hex::decode(id)) else {
            continue;
        };
        let Ok(id) = <[u8; 20]>::try_from(id.as_slice()) else {
            continue;
        };
        listing.insert(entry[tab + 1..].to_vec(), (mode, id));
    }
    listing
}

/// Removes the attempt's worktree and its ref from the cache. The folder is removed too. Without a
/// cache there was never a worktree, so there is nothing to remove.
///
/// # Errors
///
/// Fails when Git cannot remove the worktree.
pub fn remove_worktree(caches: &Path, source: &SourceRef, folder: &Path, attempt: AttemptId) -> anyhow::Result<()> {
    let cache = cache_for(caches, &source.repo.0);
    if !cache.try_exists()? {
        return Ok(());
    }
    let in_cache = |args: &[&OsStr]| {
        let mut full: Vec<&OsStr> = vec![OsStr::new("--git-dir"), cache.as_os_str()];
        full.extend_from_slice(args);
        git(caches, full, None, &[])
    };
    if folder.exists() {
        in_cache(&[
            "worktree".as_ref(),
            "remove".as_ref(),
            "--force".as_ref(),
            "--".as_ref(),
            folder.as_os_str(),
        ])?;
    }
    in_cache(&["worktree".as_ref(), "prune".as_ref()])?;
    let attempt_ref = format!("refs/fleet/attempts/{attempt}");
    if in_cache(&[
        "rev-parse".as_ref(),
        "--verify".as_ref(),
        "--quiet".as_ref(),
        attempt_ref.as_ref(),
    ])
    .is_ok()
    {
        in_cache(&[
            "update-ref".as_ref(),
            "-d".as_ref(),
            OsStr::from_bytes(attempt_ref.as_bytes()),
        ])?;
    }
    Ok(())
}
