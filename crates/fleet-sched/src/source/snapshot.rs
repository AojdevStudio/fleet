//! The client's side: a snapshot commit of the working tree and its bundle.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{GitError, RAW_ATTRIBUTES, git, nul_split, text};
use crate::core::{CommitHash, RepoUrl, TreeHash};

/// The submitter's tree cannot be sent as it is. Each text names the path and what to do.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The folder is not in a Git repository.
    #[error("{0} is not inside a Git repository.")]
    NotARepository(PathBuf),
    /// The repository has no commit.
    #[error("The repository has no commit yet. Commit once before you send work to Fleet.")]
    NoCommit,
    /// The named remote does not exist.
    #[error("The repository has no remote named {0}. Workers fetch the repository from that remote.")]
    NoRemote(String),
    /// The remote's address starts with a dash, so Git would read it as an option.
    #[error(
        "The repository address {0} starts with a dash, so Git would read it as an option. Change the remote's address."
    )]
    OptionLikeRemote(String),
    /// A submodule has uncommitted changes.
    #[error(
        "The submodule {0} has uncommitted changes. Fleet does not ship submodule changes. Commit and push them first."
    )]
    DirtySubmodule(String),
    /// A submodule has commits its remote lacks.
    #[error("The submodule {0} has commits that are not on its remote. Push them first.")]
    UnpushedSubmodule(String),
    /// A repository sits inside the working tree and is not a submodule.
    #[error(
        "{0} is a Git repository inside this one. Fleet does not ship nested repositories. Ignore it in .gitignore or make it a submodule."
    )]
    NestedRepository(String),
    /// A Git LFS file is new or changed.
    #[error("{0} is a Git LFS file with changes. Fleet does not ship Git LFS objects. Commit and push it first.")]
    ChangedLfsFile(String),
    /// An included path does not exist.
    #[error("The included path {0} does not exist.")]
    MissingInclude(PathBuf),
    /// An included path is outside the repository.
    #[error("The included path {0} is outside the repository.")]
    IncludeOutside(PathBuf),
    /// A path has a line break in its name, which Git's line-based tools cannot carry.
    #[error("The path {0} has a line break in its name. Rename it before you send work to Fleet.")]
    UnsafePath(String),
    /// A Git command failed.
    #[error("{0}")]
    Git(#[from] GitError),
    /// A file could not be read or written.
    #[error("Fleet could not prepare the snapshot: {0}.")]
    Io(#[from] std::io::Error),
}

/// Which commits the bundle carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleKind {
    /// Only the commits the remote does not have, as far as the submitter's remote refs know.
    Thin,
    /// Every commit the snapshot builds on.
    Complete,
}

/// A snapshot of a working tree and its bundle. The bundle file lives as long as this value.
#[derive(Debug)]
pub struct Snapshot {
    /// The repository's top folder.
    pub root: PathBuf,
    /// The remote workers fetch.
    pub remote: RepoUrl,
    /// The snapshot commit.
    pub commit: CommitHash,
    /// The snapshot's tree.
    pub tree: TreeHash,
    /// The bundle file.
    pub bundle: PathBuf,
    /// The bundle's size in bytes.
    pub bundle_size: u64,
    _scratch: tempfile::TempDir,
}

/// Builds a snapshot commit of the working tree that holds `start`, and a bundle of it.
///
/// Tracked files are taken as they are on disk, untracked files that Git does not ignore are
/// added, and each path in `includes` is added even when ignored. The objects go into a
/// temporary repository that borrows the real one's objects, so the real index, branch and
/// object store do not change.
///
/// # Errors
///
/// Fails with a sentence that names the path when the tree cannot be sent as it is.
pub fn snapshot(
    start: &Path,
    remote_name: &str,
    includes: &[PathBuf],
    kind: BundleKind,
) -> Result<Snapshot, SnapshotError> {
    let root = PathBuf::from(text(
        &git(start, ["rev-parse", "--show-toplevel"], None, &[])
            .map_err(|_| SnapshotError::NotARepository(start.to_owned()))?,
    ));
    let git_dir = PathBuf::from(text(&git(&root, ["rev-parse", "--absolute-git-dir"], None, &[])?));
    let common = {
        let common = PathBuf::from(text(&git(&root, ["rev-parse", "--git-common-dir"], None, &[])?));
        if common.is_absolute() {
            common
        } else {
            root.join(common)
        }
    };
    let head = text(
        &git(&root, ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"], None, &[])
            .map_err(|_| SnapshotError::NoCommit)?,
    );
    let remote = text(
        &git(&root, ["remote", "get-url", "--", remote_name], None, &[])
            .map_err(|_| SnapshotError::NoRemote(remote_name.to_owned()))?,
    );
    if remote.starts_with('-') {
        return Err(SnapshotError::OptionLikeRemote(remote));
    }
    // A remote given as a relative folder means a folder next to this repository. The worker
    // fetches from its own folder, so it gets the absolute path.
    let is_local_relative = !remote.contains("://") && !remote.contains(':') && Path::new(&remote).is_relative();
    let remote = if is_local_relative {
        root.join(&remote).canonicalize()?.display().to_string()
    } else {
        remote
    };

    let staged = git(&root, ["ls-files", "-z", "--stage"], None, &[])?;
    let mut tracked: Vec<(String, String, Vec<u8>)> = Vec::new();
    for entry in nul_split(&staged) {
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let mut fields = std::str::from_utf8(&entry[..tab]).unwrap_or_default().split(' ');
        let (Some(mode), Some(id)) = (fields.next(), fields.next()) else {
            continue;
        };
        tracked.push((mode.to_owned(), id.to_owned(), entry[tab + 1..].to_vec()));
    }
    let untracked: Vec<Vec<u8>> = nul_split(&git(
        &root,
        ["ls-files", "-z", "--others", "--exclude-standard"],
        None,
        &[],
    )?)
    .map(<[u8]>::to_vec)
    .collect();

    for path in tracked.iter().map(|(_, _, path)| path).chain(&untracked) {
        if path.contains(&b'\n') {
            return Err(SnapshotError::UnsafePath(String::from_utf8_lossy(path).into_owned()));
        }
    }
    if let Some(nested) = untracked.iter().find(|path| path.ends_with(b"/")) {
        let name = String::from_utf8_lossy(&nested[..nested.len() - 1]).into_owned();
        return Err(SnapshotError::NestedRepository(name));
    }
    for (mode, _, path) in &tracked {
        if mode == "160000" {
            check_submodule(&root, &String::from_utf8_lossy(path))?;
        }
    }
    let kept_pointers = check_lfs(&root, remote_name, &tracked, &untracked)?;

    let include_paths: Vec<PathBuf> = includes
        .iter()
        .map(|include| {
            let absolute = if include.is_absolute() {
                include.clone()
            } else {
                start.join(include)
            };
            if !absolute.exists() {
                return Err(SnapshotError::MissingInclude(include.clone()));
            }
            let real = absolute.canonicalize()?;
            real.strip_prefix(root.canonicalize()?)
                .map(Path::to_path_buf)
                .map_err(|_| SnapshotError::IncludeOutside(include.clone()))
        })
        .collect::<Result<_, _>>()?;

    let scratch = tempfile::Builder::new().prefix("fleet-snapshot-").tempdir()?;
    let temporary = scratch.path().join("snapshot.git");
    git(
        scratch.path(),
        [
            OsStr::new("init"),
            OsStr::new("--bare"),
            OsStr::new("-q"),
            OsStr::new("--"),
            temporary.as_os_str(),
        ],
        None,
        &[],
    )?;
    std::fs::write(
        temporary.join("objects/info/alternates"),
        format!("{}\n", common.join("objects").display()),
    )?;
    std::fs::write(temporary.join("info/attributes"), RAW_ATTRIBUTES)?;
    if let Ok(exclude) = std::fs::read(common.join("info/exclude")) {
        std::fs::write(temporary.join("info/exclude"), exclude)?;
    }
    if let Ok(index) = std::fs::read(git_dir.join("index")) {
        std::fs::write(temporary.join("index"), index)?;
    }
    let ignore_case = git(&root, ["config", "--bool", "core.ignorecase"], None, &[])
        .map(|value| text(&value))
        .unwrap_or_else(|_| "false".to_owned());
    let in_temporary = |args: &[&OsStr], input: Option<&[u8]>, envs: &[(&str, &OsStr)]| {
        let mut full: Vec<&OsStr> = vec![
            OsStr::new("--git-dir"),
            temporary.as_os_str(),
            OsStr::new("--work-tree"),
            root.as_os_str(),
        ];
        full.extend_from_slice(args);
        git(&root, full, input, envs)
    };
    in_temporary(&["config".as_ref(), "core.bare".as_ref(), "false".as_ref()], None, &[])?;
    in_temporary(
        &["config".as_ref(), "core.ignorecase".as_ref(), ignore_case.as_ref()],
        None,
        &[],
    )?;
    in_temporary(&["add".as_ref(), "-A".as_ref()], None, &[])?;
    // The copied index trusts its stat cache, which holds the filtered blob of a file under a
    // content filter. This hashes every tracked file again from its bytes on disk.
    in_temporary(
        &["add".as_ref(), "--renormalize".as_ref(), "--".as_ref(), ".".as_ref()],
        None,
        &[],
    )?;
    for include in &include_paths {
        in_temporary(
            &["add".as_ref(), "-f".as_ref(), "--".as_ref(), include.as_os_str()],
            None,
            &[],
        )?;
    }
    if !kept_pointers.is_empty() {
        let mut lines = Vec::new();
        for (mode, id, path) in &kept_pointers {
            lines.extend_from_slice(format!("{mode} {id}\t").as_bytes());
            lines.extend_from_slice(path);
            lines.push(b'\n');
        }
        in_temporary(&["update-index".as_ref(), "--index-info".as_ref()], Some(&lines), &[])?;
    }
    let tree = text(&in_temporary(&["write-tree".as_ref()], None, &[])?);
    let identity: [(&str, &OsStr); 6] = [
        ("GIT_AUTHOR_NAME", "Fleet snapshot".as_ref()),
        ("GIT_AUTHOR_EMAIL", "fleet@localhost".as_ref()),
        ("GIT_AUTHOR_DATE", "@0 +0000".as_ref()),
        ("GIT_COMMITTER_NAME", "Fleet snapshot".as_ref()),
        ("GIT_COMMITTER_EMAIL", "fleet@localhost".as_ref()),
        ("GIT_COMMITTER_DATE", "@0 +0000".as_ref()),
    ];
    let commit = text(&in_temporary(
        &[
            "commit-tree".as_ref(),
            tree.as_ref(),
            "-p".as_ref(),
            head.as_ref(),
            "-m".as_ref(),
            "Fleet snapshot".as_ref(),
        ],
        None,
        &identity,
    )?);
    in_temporary(
        &["update-ref".as_ref(), "refs/fleet/snapshot".as_ref(), commit.as_ref()],
        None,
        &[],
    )?;

    let bundle = scratch.path().join("snapshot.bundle");
    let mut bundle_args: Vec<std::ffi::OsString> = vec![
        "bundle".into(),
        "create".into(),
        "-q".into(),
        bundle.clone().into_os_string(),
        "refs/fleet/snapshot".into(),
    ];
    if kind == BundleKind::Thin {
        let known = git(
            &root,
            [
                "for-each-ref",
                "--format=%(objectname)",
                &format!("refs/remotes/{remote_name}/"),
            ],
            None,
            &[],
        )?;
        let known: BTreeSet<String> = text(&known).lines().map(str::to_owned).collect();
        bundle_args.extend(known.into_iter().map(|id| format!("^{id}").into()));
    }
    let bundle_refs: Vec<&OsStr> = bundle_args.iter().map(std::ffi::OsString::as_os_str).collect();
    in_temporary(&bundle_refs, None, &[])?;
    let bundle_size = std::fs::metadata(&bundle)?.len();
    Ok(Snapshot {
        root,
        remote: RepoUrl(remote),
        commit: CommitHash(commit),
        tree: TreeHash(tree),
        bundle,
        bundle_size,
        _scratch: scratch,
    })
}

/// Refuses a submodule with uncommitted changes or commits its remotes lack.
fn check_submodule(root: &Path, path: &str) -> Result<(), SnapshotError> {
    let folder = root.join(path);
    if !folder.join(".git").exists() {
        // The submodule is not checked out, so the snapshot keeps its recorded commit.
        return Ok(());
    }
    let changes = git(
        &folder,
        ["status", "--porcelain", "-z", "--ignore-submodules=none"],
        None,
        &[],
    )?;
    if !changes.is_empty() {
        return Err(SnapshotError::DirtySubmodule(path.to_owned()));
    }
    let unpushed = git(
        &folder,
        ["rev-list", "-n", "1", "HEAD", "--not", "--remotes"],
        None,
        &[],
    )?;
    if !unpushed.is_empty() {
        return Err(SnapshotError::UnpushedSubmodule(path.to_owned()));
    }
    Ok(())
}

/// Refuses a Git LFS file whose pointer the remote does not have, so a new file, a changed
/// file, and a staged or committed change that is not pushed are all refused. Returns the
/// others, whose pointer files stay in the snapshot in place of their content.
fn check_lfs(
    root: &Path,
    remote_name: &str,
    tracked: &[(String, String, Vec<u8>)],
    untracked: &[Vec<u8>],
) -> Result<Vec<(String, String, Vec<u8>)>, SnapshotError> {
    let mut paths = Vec::new();
    for path in tracked.iter().map(|(_, _, path)| path).chain(untracked) {
        paths.extend_from_slice(path);
        paths.push(0);
    }
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let attributes = git(root, ["check-attr", "-z", "--stdin", "filter"], Some(&paths), &[])?;
    let parts: Vec<&[u8]> = attributes.split(|byte| *byte == 0).collect();
    let lfs: BTreeSet<&[u8]> = parts
        .chunks(3)
        .filter(|chunk| chunk.len() == 3 && chunk[2] == b"lfs")
        .map(|chunk| chunk[0])
        .collect();
    if lfs.is_empty() {
        return Ok(Vec::new());
    }
    // The newest commits the remote has under HEAD: HEAD itself when the remote has it, else
    // the edge of the commits the remote lacks.
    let lacking = text(&git(
        root,
        [
            "rev-list",
            "--boundary",
            "HEAD",
            "--not",
            &format!("--remotes={remote_name}"),
        ],
        None,
        &[],
    )?);
    let bases: Vec<&str> = if lacking.is_empty() {
        vec!["HEAD"]
    } else {
        lacking.lines().filter_map(|line| line.strip_prefix('-')).collect()
    };
    let mut kept = Vec::new();
    for path in &lfs {
        let name = String::from_utf8_lossy(path).into_owned();
        let Some((mode, _, _)) = tracked.iter().find(|(_, _, tracked)| tracked.as_slice() == *path) else {
            return Err(SnapshotError::ChangedLfsFile(name));
        };
        let Ok(on_disk) = std::fs::read(root.join(OsStr::from_bytes(path))) else {
            return Err(SnapshotError::ChangedLfsFile(name));
        };
        let digest = format!("oid sha256:{}", hex::encode(Sha256::digest(&on_disk)));
        let mut query = Vec::new();
        for base in &bases {
            query.extend_from_slice(base.as_bytes());
            query.push(b':');
            query.extend_from_slice(path);
            query.push(b'\n');
        }
        let found = git(
            root,
            ["cat-file", "--batch-check=%(objectname) %(objecttype)"],
            Some(&query),
            &[],
        )?;
        let mut pushed = None;
        for id in text(&found).lines().filter_map(|line| line.strip_suffix(" blob")) {
            let pointer = git(root, ["cat-file", "blob", id], None, &[])?;
            if on_disk == pointer || String::from_utf8_lossy(&pointer).lines().any(|line| line == digest) {
                pushed = Some(id.to_owned());
                break;
            }
        }
        let Some(id) = pushed else {
            return Err(SnapshotError::ChangedLfsFile(name));
        };
        kept.push((mode.clone(), id, path.to_vec()));
    }
    Ok(kept)
}
