//! Finds the attempt marker files a process holds open, on macOS.
//!
//! From macOS 27 a normal user can no longer read another process's environment, so the
//! `FLEET_ATTEMPT` variable cannot be found there. Each command also inherits an open file
//! `<data>/tags/<job>.<fence>`. A child keeps it through `fork`, `setsid` and `exec` unless it
//! closes the file. `libproc` lists the open files of the user's own processes without starting
//! a program.
//!
//! It does not list them for a process that runs a setuid program, such as `sudo` or `top`, also
//! when a job started it. [`link`] ties such a process to its attempt by what the kernel does tell
//! about it: its parent and its process group.

use std::ffi::{CStr, c_int, c_void};
use std::path::Path;

use crate::core::AttemptId;

const PROC_PIDFDVNODEPATHINFO: c_int = 2;

/// `struct proc_fileinfo` from `<sys/proc_info.h>`.
#[repr(C)]
struct ProcFileInfo {
    fi_openflags: u32,
    fi_status: u32,
    fi_offset: i64,
    fi_type: i32,
    fi_guardflags: u32,
}

/// `struct vnode_fdinfowithpath` from `<sys/proc_info.h>`.
#[repr(C)]
struct VnodeFdInfoWithPath {
    pfi: ProcFileInfo,
    pvip: libc::vnode_info_path,
}

/// What the kernel says about the marker files that a process holds open.
#[derive(Debug, PartialEq, Eq)]
pub enum Held {
    /// The attempts whose marker files it holds open. Most processes hold none.
    Attempts(Vec<AttemptId>),
    /// The process has ended.
    Gone,
    /// The process is there, and the kernel does not say what it holds open.
    Unreadable,
}

/// The attempts whose marker files in `tags` the process `pid` holds open.
pub fn held(pid: i32, tags: &Path) -> Held {
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(64);
    let entry = size_of::<libc::proc_fdinfo>();
    loop {
        let capacity = fds.capacity();
        let Ok(bytes) = c_int::try_from(capacity * entry) else {
            return Held::Unreadable;
        };
        clear_error();
        // SAFETY: the buffer has room for `capacity` entries and `bytes` says so. The call
        // writes at most `bytes` bytes and returns how many it wrote.
        let written =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast::<c_void>(), bytes) };
        // `libproc` returns 0 for an error, and also for a process with no open file.
        let written = match (usize::try_from(written), last_error()) {
            (Ok(0), 0) => return Held::Attempts(Vec::new()),
            (Ok(written @ 1..), _) => written,
            (_, libc::ESRCH) => return Held::Gone,
            _ => return Held::Unreadable,
        };
        if written < capacity * entry {
            // SAFETY: the kernel initialized `written / entry` whole entries.
            unsafe { fds.set_len(written / entry) };
            break;
        }
        fds.reserve(capacity * 2);
    }
    let tags = tags.as_os_str().as_encoded_bytes();
    let Ok(size) = c_int::try_from(size_of::<VnodeFdInfoWithPath>()) else {
        return Held::Unreadable;
    };
    let mut attempts = Vec::new();
    let mut unreadable = false;
    for fd in fds {
        if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        let mut info = std::mem::MaybeUninit::<VnodeFdInfoWithPath>::zeroed();
        clear_error();
        // SAFETY: `info` is writable for `size` bytes, and the call writes at most that many.
        let written = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDVNODEPATHINFO,
                info.as_mut_ptr().cast::<c_void>(),
                size,
            )
        };
        if written != size {
            match last_error() {
                // The process closed the file since the list was made.
                libc::EBADF => {}
                libc::ESRCH => return Held::Gone,
                _ => unreadable = true,
            }
            continue;
        }
        // SAFETY: the kernel filled the whole struct, and a zeroed struct is valid anyway.
        let info = unsafe { info.assume_init() };
        // SAFETY: `vip_path` is 1024 bytes that the kernel ends with a zero byte, and the
        // struct was zeroed first, so a zero byte exists within it.
        let path = unsafe { CStr::from_ptr(info.pvip.vip_path.as_ptr().cast()) }.to_bytes();
        let name = path.strip_prefix(tags).and_then(|name| name.strip_prefix(b"/"));
        attempts.extend(name.and_then(|name| std::str::from_utf8(name).ok()?.parse::<AttemptId>().ok()));
    }
    if attempts.is_empty() && unreadable {
        Held::Unreadable
    } else {
        Held::Attempts(attempts)
    }
}

/// A process that cannot be read, with what the kernel tells about any process.
#[derive(Debug, Clone, Copy)]
pub struct Kin {
    pub pid: u32,
    parent: u32,
    group: u32,
}

/// What the kernel tells about a process whose files cannot be read.
#[derive(Debug)]
pub enum Relation {
    /// Its parent and its process group.
    Kin(Kin),
    /// The process has ended.
    Gone,
    /// The process may be there, and the kernel tells nothing about it.
    Unreadable,
}

/// The parent and the process group of `pid`.
pub fn relation(pid: i32) -> Relation {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
    let Ok(size) = c_int::try_from(size_of::<libc::proc_bsdshortinfo>()) else {
        return Relation::Unreadable;
    };
    clear_error();
    // SAFETY: `info` is writable for `size` bytes, and the call writes at most that many.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            info.as_mut_ptr().cast::<c_void>(),
            size,
        )
    };
    if written != size {
        return if last_error() == libc::ESRCH {
            Relation::Gone
        } else {
            Relation::Unreadable
        };
    }
    // SAFETY: the kernel filled the whole struct.
    let info = unsafe { info.assume_init() };
    Relation::Kin(Kin {
        pid: info.pbsi_pid,
        parent: info.pbsi_ppid,
        group: info.pbsi_pgid,
    })
}

/// The command of each attempt, which leads its process group. The command writes its number into
/// the marker file before it runs, so a later run of the worker can read it too.
pub fn commands(tags: &Path) -> Vec<(u32, AttemptId)> {
    let files = std::fs::read_dir(tags).into_iter().flatten().flatten();
    files
        .filter_map(|file| {
            let attempt = file.file_name().to_str()?.parse().ok()?;
            let pid = std::fs::read(file.path()).ok()?.try_into().ok()?;
            Some((u32::from_ne_bytes(pid), attempt))
        })
        .collect()
}

/// Which of the `unreadable` processes belong to an attempt. `known` holds the processes that do.
/// One is tied to an attempt when it was known itself, when its parent is, or when a known process
/// leads its group. Any other is somebody else's.
pub fn link(mut unreadable: Vec<Kin>, mut known: Vec<(u32, AttemptId)>) -> Vec<(u32, AttemptId)> {
    let mut linked = Vec::new();
    loop {
        let before = linked.len();
        unreadable.retain(|kin| {
            let ties = [kin.pid, kin.parent, kin.group];
            let tied = known.iter().find(|(pid, _)| ties.contains(pid));
            let Some(&(_, attempt)) = tied else {
                return true;
            };
            linked.push((kin.pid, attempt));
            known.push((kin.pid, attempt));
            false
        });
        if linked.len() == before {
            return linked;
        }
    }
}

fn clear_error() {
    // SAFETY: `__error` returns the address of this thread's `errno`, which is always valid.
    unsafe { *libc::__error() = 0 };
}

fn last_error() -> c_int {
    // SAFETY: as in `clear_error`.
    unsafe { *libc::__error() }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::core::{Fence, JobId};

    fn attempt(job: u64) -> AttemptId {
        AttemptId {
            job: JobId(job),
            fence: Fence(1),
        }
    }

    #[test]
    fn a_process_that_is_gone_and_one_that_cannot_be_read_are_different_answers() {
        let tags = tempfile::tempdir().expect("a folder");
        let tags = tags.path().canonicalize().expect("a real path");
        assert_eq!(held(1, &tags), Held::Unreadable, "launchd belongs to root");

        let marker = std::fs::File::create(tags.join("7.1")).expect("a marker file");
        let mut child = Command::new("cat")
            .stdin(marker)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("cat starts");
        let pid = i32::try_from(child.id()).expect("a process number");
        // It reads an empty file, so it ends at once and stays a zombie until the wait.
        let start = std::time::Instant::now();
        while held(pid, &tags) != Held::Gone {
            assert!(start.elapsed().as_secs() < 60, "a zombie was not gone");
        }
        child.wait().expect("cat ended");
        assert_eq!(held(pid, &tags), Held::Gone);
        assert!(matches!(relation(pid), Relation::Gone));
        assert!(matches!(relation(1), Relation::Kin(_)), "anyone may ask about launchd");

        let marker = std::fs::File::open(tags.join("7.1")).expect("a marker file");
        for (stdin, attempts) in [(marker.into(), vec![attempt(7)]), (std::process::Stdio::null(), vec![])] {
            let mut child = Command::new("sleep")
                .arg("600")
                .stdin(stdin)
                .spawn()
                .expect("sleep starts");
            let pid = i32::try_from(child.id()).expect("a process number");
            let answer = held(pid, &tags);
            child.kill().expect("sleep runs");
            child.wait().expect("sleep ended");
            assert_eq!(answer, Held::Attempts(attempts));
        }
    }

    #[test]
    fn an_unreadable_process_is_linked_by_itself_its_parent_or_its_group() {
        let kin = |pid, parent, group| Kin { pid, parent, group };
        let known = vec![(100, attempt(1)), (200, attempt(2))];
        let unreadable = vec![
            // Its parent is linked only by the next one.
            kin(12, 11, 12),
            // An orphan in the group of a command that may have ended.
            kin(11, 1, 100),
            kin(21, 200, 21),
            // Known from an earlier scan, and an orphan in its own group since.
            kin(200, 1, 200),
            // Somebody else's.
            kin(31, 1, 31),
            kin(32, 31, 31),
        ];
        let mut linked = link(unreadable, known);
        linked.sort_unstable();
        assert_eq!(
            linked,
            [(11, attempt(1)), (12, attempt(1)), (21, attempt(2)), (200, attempt(2))]
        );
        assert_eq!(link(vec![kin(31, 1, 31)], Vec::new()), []);
    }
}
