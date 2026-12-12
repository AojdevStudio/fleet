//! Finds the attempt marker files a process holds open, on macOS.
//!
//! From macOS 27 a normal user can no longer read another process's environment, so the
//! `FLEET_ATTEMPT` variable cannot be found there. Each command also inherits an open file
//! `<data>/tags/<job>.<fence>`. A child keeps it through `fork`, `setsid` and `exec` unless it
//! closes the file. `libproc` lists the open files of the user's own processes without starting
//! a program.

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

/// The attempts whose marker files in `tags` the process `pid` holds open.
pub fn held(pid: i32, tags: &Path) -> Vec<AttemptId> {
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(64);
    let entry = size_of::<libc::proc_fdinfo>();
    loop {
        let capacity = fds.capacity();
        let Ok(bytes) = c_int::try_from(capacity * entry) else {
            return Vec::new();
        };
        // SAFETY: the buffer has room for `capacity` entries and `bytes` says so. The call
        // writes at most `bytes` bytes and returns how many it wrote.
        let written =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast::<c_void>(), bytes) };
        let Ok(written) = usize::try_from(written) else {
            return Vec::new();
        };
        if written == 0 {
            return Vec::new();
        }
        if written < capacity * entry {
            // SAFETY: the kernel initialized `written / entry` whole entries.
            unsafe { fds.set_len(written / entry) };
            break;
        }
        fds.reserve(capacity * 2);
    }
    let tags = tags.as_os_str().as_encoded_bytes();
    fds.iter()
        .filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
        .filter_map(|fd| {
            let mut info = std::mem::MaybeUninit::<VnodeFdInfoWithPath>::zeroed();
            let size = c_int::try_from(size_of::<VnodeFdInfoWithPath>()).ok()?;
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
                return None;
            }
            // SAFETY: the kernel filled the whole struct, and a zeroed struct is valid anyway.
            let info = unsafe { info.assume_init() };
            // SAFETY: `vip_path` is 1024 bytes that the kernel ends with a zero byte, and the
            // struct was zeroed first, so a zero byte exists within it.
            let path = unsafe { CStr::from_ptr(info.pvip.vip_path.as_ptr().cast()) }.to_bytes();
            let name = path.strip_prefix(tags)?.strip_prefix(b"/")?;
            std::str::from_utf8(name).ok()?.parse().ok()
        })
        .collect()
}
