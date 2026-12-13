//! The exact source a job runs on, from the submitter's working tree to the worker's folder.
//!
//! The steps follow the design's section "Source state and artifacts":
//!
//! 1. [`snapshot`] builds a commit of the working tree with a temporary index and a temporary
//!    object folder, so the submitter's repository is not changed. It refuses, naming the path,
//!    a submodule with changes or unpushed commits, a nested repository, and a changed Git LFS
//!    file. `--include` adds a named ignored file.
//! 2. It writes a bundle of the commits the remote lacks.
//! 3. [`checkout`] keeps one bare cache per repository on the worker, fetches the remote,
//!    applies the bundle and checks the snapshot out into a fresh worktree.
//! 4. It rebuilds the tree hash from the files on disk and compares it with the snapshot's.
//!
//! Both sides turn Git's content filters off, so the bytes the job sees are the bytes the
//! submitter had.

mod checkout;
mod snapshot;
pub mod tree;

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};

pub use checkout::{CheckoutError, checkout, remove_worktree};
pub use snapshot::{BundleKind, Snapshot, SnapshotError, snapshot};

/// Attributes that turn off every content filter, written to `info/attributes`, which outranks
/// the repository's own `.gitattributes`.
const RAW_ATTRIBUTES: &str = "* -text -eol -filter -ident -working-tree-encoding\n";

/// The variables that point Git at another repository, index or object store, as
/// `git rev-parse --local-env-vars` lists them. A Git hook sets some of them for the real
/// repository, so every command here starts without them.
const REPOSITORY_VARIABLES: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// A Git command failed.
#[derive(Debug, Clone, thiserror::Error)]
#[error("git {command} failed: {message}")]
pub struct GitError {
    command: String,
    message: String,
}

/// Runs `git` in `folder` with `args` and optional standard input. Returns standard output.
fn git<I, S>(folder: &Path, args: I, input: Option<&[u8]>, envs: &[(&str, &OsStr)]) -> Result<Vec<u8>, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<std::ffi::OsString> = args.into_iter().map(|arg| arg.as_ref().to_owned()).collect();
    let describe = || {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut command = Command::new("git");
    for variable in REPOSITORY_VARIABLES {
        command.env_remove(variable);
    }
    command
        .current_dir(folder)
        .args(["-c", "core.hooksPath=/dev/null", "--no-optional-locks"])
        .args(&args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|error| GitError {
        command: describe(),
        message: format!("Git could not start: {error}"),
    })?;
    if let Some(input) = input
        && let Some(mut stdin) = child.stdin.take()
    {
        use std::io::Write;
        let bytes = input.to_vec();
        // A writer thread keeps a large input from blocking while Git fills its output pipe.
        std::thread::spawn(move || stdin.write_all(&bytes));
    }
    let output = child.wait_with_output().map_err(|error| GitError {
        command: describe(),
        message: error.to_string(),
    })?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(GitError {
            command: describe(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// Git output as one trimmed line of text.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

/// Splits `-z` output into its parts, dropping the empty end.
fn nul_split(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|byte| *byte == 0).filter(|part| !part.is_empty())
}
