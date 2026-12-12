//! Git object hashes computed in the worker's own process, for the round-trip check.
//!
//! [`read_disk`] lists the files of a checked-out folder with the hash Git would give each one,
//! from the raw bytes on disk. [`tree_id`] turns such a listing into a tree hash. When the hash
//! differs from the snapshot's, [`differences`] names the paths.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use sha1::{Digest, Sha1};

/// A Git object id.
pub type ObjectId = [u8; 20];

/// The kind of a tree entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A regular file.
    File,
    /// A regular file with the owner's execute bit.
    Executable,
    /// A symbolic link. Its content is the target.
    Symlink,
    /// A submodule commit.
    Gitlink,
}

impl Mode {
    fn octal(self) -> &'static str {
        match self {
            Mode::File => "100644",
            Mode::Executable => "100755",
            Mode::Symlink => "120000",
            Mode::Gitlink => "160000",
        }
    }

    /// Reads a mode as `git ls-tree` prints it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Mode> {
        match text {
            "100644" => Some(Mode::File),
            "100755" => Some(Mode::Executable),
            "120000" => Some(Mode::Symlink),
            "160000" => Some(Mode::Gitlink),
            _ => None,
        }
    }
}

/// Every file of a tree: path with `/` separators, to mode and object id.
pub type Listing = BTreeMap<Vec<u8>, (Mode, ObjectId)>;

/// The object id of a blob with this content.
#[must_use]
pub fn blob_id(content: &[u8]) -> ObjectId {
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", content.len()).as_bytes());
    hasher.update(content);
    hasher.finalize().into()
}

/// The tree hash of a listing, as `git write-tree` computes it.
#[must_use]
pub fn tree_id(listing: &Listing) -> ObjectId {
    let entries: Vec<(&[u8], Mode, ObjectId)> = listing
        .iter()
        .map(|(path, (mode, id))| (path.as_slice(), *mode, *id))
        .collect();
    tree_of(&entries)
}

/// Hashes one tree level. `entries` are sorted by path, and all paths under one folder are next
/// to each other, because they share the prefix `folder/`.
fn tree_of(entries: &[(&[u8], Mode, ObjectId)]) -> ObjectId {
    let mut items: Vec<(Vec<u8>, &'static str, ObjectId)> = Vec::new();
    let mut index = 0;
    while let Some(&(path, mode, id)) = entries.get(index) {
        match path.iter().position(|byte| *byte == b'/') {
            None => {
                items.push((path.to_vec(), mode.octal(), id));
                index += 1;
            }
            Some(slash) => {
                let folder = &path[..=slash];
                let end = entries[index..]
                    .iter()
                    .position(|(other, _, _)| !other.starts_with(folder))
                    .map_or(entries.len(), |offset| index + offset);
                let inner: Vec<(&[u8], Mode, ObjectId)> = entries[index..end]
                    .iter()
                    .map(|(other, mode, id)| (&other[folder.len()..], *mode, *id))
                    .collect();
                items.push((path[..slash].to_vec(), "40000", tree_of(&inner)));
                index = end;
            }
        }
    }
    // Git sorts a folder as if its name ended with a slash.
    items.sort_by(|(a, a_mode, _), (b, b_mode, _)| {
        let key = |name: &[u8], mode: &str| {
            let mut key = name.to_vec();
            if mode == "40000" {
                key.push(b'/');
            }
            key
        };
        key(a, a_mode).cmp(&key(b, b_mode))
    });
    let mut content = Vec::new();
    for (name, mode, id) in &items {
        content.extend_from_slice(mode.as_bytes());
        content.push(b' ');
        content.extend_from_slice(name);
        content.push(0);
        content.extend_from_slice(id);
    }
    let mut hasher = Sha1::new();
    hasher.update(format!("tree {}\0", content.len()).as_bytes());
    hasher.update(&content);
    hasher.finalize().into()
}

/// Lists the files under `root` from their raw bytes. The `.git` entry at the top is skipped.
/// Submodule folders cannot be read from disk, so the entries in `gitlinks` are copied in as
/// they are and their folders are skipped.
///
/// # Errors
///
/// Fails when a folder or file cannot be read.
pub fn read_disk(root: &Path, gitlinks: &Listing) -> std::io::Result<Listing> {
    let mut listing = gitlinks.clone();
    walk(root, &[], gitlinks, &mut listing)?;
    Ok(listing)
}

fn walk(folder: &Path, prefix: &[u8], gitlinks: &Listing, listing: &mut Listing) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        if prefix.is_empty() && name == ".git" {
            continue;
        }
        let mut path = prefix.to_vec();
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(name.as_bytes());
        let metadata = entry.path().symlink_metadata()?;
        let kind = metadata.file_type();
        if kind.is_dir() {
            if !gitlinks.contains_key(&path) {
                walk(&entry.path(), &path, gitlinks, listing)?;
            }
        } else if kind.is_symlink() {
            let target = std::fs::read_link(entry.path())?;
            listing.insert(path, (Mode::Symlink, blob_id(target.as_os_str().as_bytes())));
        } else if kind.is_file() {
            let mode = if metadata.permissions().mode() & 0o100 == 0 {
                Mode::File
            } else {
                Mode::Executable
            };
            listing.insert(path, (mode, file_id(&entry.path(), metadata.len())?));
        }
    }
    Ok(())
}

/// Hashes a file as a blob without reading it all into memory.
fn file_id(path: &Path, length: u64) -> std::io::Result<ObjectId> {
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {length}\0").as_bytes());
    let mut file = std::fs::File::open(path)?.take(length);
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut read_total = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        read_total += u64::try_from(read).unwrap_or(u64::MAX);
        hasher.update(&buffer[..read]);
    }
    if read_total != length {
        return Err(std::io::Error::other(format!(
            "{} changed while it was read",
            path.display()
        )));
    }
    Ok(hasher.finalize().into())
}

/// The paths where two listings differ, as sentences, at most `limit` of them.
#[must_use]
pub fn differences(expected: &Listing, actual: &Listing, limit: usize) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (path, entry) in expected {
        let name = String::from_utf8_lossy(path);
        match actual.get(path) {
            None => found.push(format!("{name} is in the snapshot and missing on disk.")),
            Some(other) if other != entry => found.push(format!("{name} differs from the snapshot.")),
            Some(_) => {}
        }
    }
    for path in actual.keys().filter(|path| !expected.contains_key(*path)) {
        found.push(format!(
            "{} is on disk and not in the snapshot.",
            String::from_utf8_lossy(path)
        ));
    }
    let total = found.len();
    found.truncate(limit);
    if total > limit {
        found.push(format!("{} more paths differ.", total - limit));
    }
    found
}
