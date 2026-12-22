//! Reads the machine's live state in the worker's own process, and finds tagged processes.
//!
//! No reading starts a program. CPU, load, memory and processes come from `sysinfo`, free disk
//! from `statvfs`, pressure from the kernel (`sysctl` on macOS, `/proc/pressure` on Linux).
//!
//! A process belongs to an attempt when any of these hold:
//!
//! - it carries `FLEET_ATTEMPT=<job>.<fence>` in its environment (readable on Linux),
//! - it holds the attempt's marker file open (read on macOS, see [`super::marker`]),
//! - macOS does not say what it holds open, and it was found before, a process of the attempt is its
//!   parent, or one leads its process group,
//! - its working folder is inside the attempt's job folder.
//!
//! All but the last show that Fleet started the process. A process found by its working folder
//! alone keeps the attempt's reservation, but Fleet never signals it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[cfg(target_os = "macos")]
use super::marker;
use crate::core::{AttemptId, LoadPerCore, Mib, MilliCores, Pressure, Usage, Volume};

/// The variable the worker sets on every job's command. Every process the job starts inherits it.
pub const TAG: &str = "FLEET_ATTEMPT";

const MIB: u64 = 1024 * 1024;

/// What a reading of the machine found, before the worker adds the attempts it tracks.
#[derive(Debug, Clone)]
pub struct Reading {
    /// The one-minute load average divided by the core count.
    pub load_per_core: LoadPerCore,
    /// Busy CPU since the last reading.
    pub busy: MilliCores,
    /// Total memory.
    pub memory_total: Mib,
    /// Memory available now.
    pub memory_available: Mib,
    /// Swap in use.
    pub swap_used: Mib,
    /// The kernel's memory pressure level.
    pub pressure: Pressure,
    /// Free space per volume that could be read.
    pub disk_free: BTreeMap<Volume, Mib>,
}

/// The processes that belong to one attempt.
#[derive(Debug, Clone, Default)]
pub struct Tagged {
    /// The ones that Fleet started, as the module's documentation says. Only these may be signalled.
    pub marked: Vec<Pid>,
    /// The summed CPU and resident memory of every process that belongs to the attempt.
    pub usage: Usage,
}

/// The worker's view of the machine. It keeps the CPU counters between readings.
#[derive(Debug)]
pub struct Readings {
    system: System,
    volumes: BTreeSet<Volume>,
    own_pid: Option<Pid>,
    /// The folder that holds one folder per attempt, with symbolic links resolved.
    jobs: PathBuf,
    /// The folder that holds one marker file per attempt, with symbolic links resolved.
    tags: PathBuf,
    /// The processes that Fleet started, as the last scan found them, with their start times. A
    /// start time that could not be read is 0.
    #[cfg(target_os = "macos")]
    known: Vec<(u32, u64, AttemptId)>,
}

impl Readings {
    /// Starts the CPU counters. The first busy reading covers the time from here. `jobs` and
    /// `tags` must exist.
    ///
    /// # Errors
    ///
    /// Fails when a folder's real path cannot be read.
    pub fn new(volumes: BTreeSet<Volume>, jobs: &Path, tags: &Path) -> std::io::Result<Readings> {
        let mut system = System::new();
        system.refresh_cpu_usage();
        Ok(Readings {
            system,
            volumes,
            own_pid: sysinfo::get_current_pid().ok(),
            jobs: jobs.canonicalize()?,
            tags: tags.canonicalize()?,
            #[cfg(target_os = "macos")]
            known: Vec::new(),
        })
    }

    /// Reads load, CPU, memory, swap, pressure and free disk.
    pub fn read(&mut self) -> Reading {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        let cores = self.system.cpus().len().max(1);
        #[expect(clippy::cast_precision_loss, reason = "a core count is far below 2^52")]
        let core_count = cores as f64;
        let load = System::load_average().one / core_count;
        let busy = f64::from(self.system.global_cpu_usage()) / 100.0 * core_count;
        let memory_total = self.system.total_memory();
        Reading {
            load_per_core: LoadPerCore(u32::try_from(thousandths(load)).unwrap_or(u32::MAX)),
            busy: MilliCores(thousandths(busy)),
            memory_total: Mib(memory_total / MIB),
            memory_available: Mib(available_memory(&self.system) / MIB),
            swap_used: Mib(self.system.used_swap() / MIB),
            pressure: pressure(),
            disk_free: self
                .volumes
                .iter()
                .filter_map(|volume| {
                    let stat = rustix::fs::statvfs(volume.0.as_str()).ok()?;
                    Some((volume.clone(), Mib(stat.f_bavail.saturating_mul(stat.f_frsize) / MIB)))
                })
                .collect(),
        }
    }

    /// Finds every process that belongs to an attempt, by attempt. The marker check, the costly
    /// one, looks only at processes that started at or after `since` (seconds since the Unix
    /// epoch), or whose start time cannot be read.
    ///
    /// # Errors
    ///
    /// Fails when the processes cannot be listed.
    pub fn scan(&mut self, since: u64) -> Result<BTreeMap<AttemptId, Tagged>, String> {
        let kind = ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_cwd(UpdateKind::Always);
        // macOS hides other processes' environments, so reading them there costs time for nothing.
        let kind = if cfg!(target_os = "macos") {
            kind
        } else {
            kind.with_environ(UpdateKind::Always)
        };
        let listed = self
            .system
            .refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        // The worker itself is a process, so none at all means that the list could not be read.
        if listed == 0 {
            return Err("The worker could not list the processes.".to_owned());
        }
        let prefix = format!("{TAG}=");
        let mut found: BTreeMap<AttemptId, Tagged> = BTreeMap::new();
        #[cfg(target_os = "macos")]
        let (mut unreadable, mut lost) = (Vec::new(), Vec::new());
        for (pid, process) in self.system.processes() {
            if Some(*pid) == self.own_pid {
                continue;
            }
            let marked: BTreeSet<AttemptId> = process
                .environ()
                .iter()
                .filter_map(|entry| entry.to_str()?.strip_prefix(&prefix)?.parse().ok())
                .collect();
            #[cfg(target_os = "macos")]
            let mut marked = marked;
            #[cfg(target_os = "macos")]
            if (process.start_time() >= since || process.start_time() == 0)
                && let Ok(raw) = i32::try_from(pid.as_u32())
            {
                match marker::held(raw, &self.tags) {
                    marker::Held::Attempts(attempts) => marked.extend(attempts),
                    marker::Held::Unreadable => match marker::relation(raw) {
                        marker::Relation::Kin(kin) => unreadable.push(kin),
                        marker::Relation::Unreadable => lost.push(pid.as_u32()),
                        marker::Relation::Gone => {}
                    },
                    marker::Held::Gone => {}
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (since, &self.tags);
            let inside: Option<AttemptId> = process
                .cwd()
                .and_then(|cwd| cwd.strip_prefix(&self.jobs).ok())
                .and_then(|inside| inside.components().next())
                .and_then(|folder| folder.as_os_str().to_str()?.parse().ok());
            let belongs: BTreeSet<AttemptId> = marked.iter().copied().chain(inside).collect();
            for attempt in belongs {
                let entry = found.entry(attempt).or_default();
                if marked.contains(&attempt) {
                    entry.marked.push(*pid);
                }
                entry.usage.cpu = entry.usage.cpu + MilliCores(thousandths(f64::from(process.cpu_usage()) / 100.0));
                entry.usage.memory = entry.usage.memory + Mib(process.memory() / MIB);
            }
        }
        #[cfg(target_os = "macos")]
        self.link(&mut found, unreadable, &lost);
        Ok(found)
    }

    /// Adds the processes that cannot be read to the attempts that they belong to. The kernel tells
    /// nothing at all about the `lost` ones.
    ///
    /// A process that an earlier scan knew is the same one when its start time is. Another start
    /// time means that another process has its number, which ties it to nothing. When a start time
    /// cannot be compared, or the process is `lost`, it counts as something left, and is not
    /// signalled.
    #[cfg(target_os = "macos")]
    fn link(&mut self, found: &mut BTreeMap<AttemptId, Tagged>, unreadable: Vec<marker::Kin>, lost: &[u32]) {
        let started = |system: &System, pid: u32| system.process(Pid::from_u32(pid)).map(sysinfo::Process::start_time);
        let mut remembered = std::mem::take(&mut self.known);
        remembered.retain(|(pid, then, _)| {
            started(&self.system, *pid).is_some_and(|now| now == *then || now == 0 || *then == 0)
        });
        let same = |(pid, then, _): &&(u32, u64, AttemptId)| *then != 0 && started(&self.system, *pid) == Some(*then);
        let silent: BTreeSet<u32> = unreadable
            .iter()
            .map(|kin| kin.pid)
            .chain(lost.iter().copied())
            .collect();
        let mut marked: Vec<(u32, AttemptId)> = found
            .iter()
            .flat_map(|(attempt, tagged)| tagged.marked.iter().map(|pid| (pid.as_u32(), *attempt)))
            .collect();
        let mut known = marker::commands(&self.tags);
        known.extend(remembered.iter().filter(same).map(|(pid, _, attempt)| (*pid, *attempt)));
        known.extend(&marked);
        for (pid, attempt) in marker::link(unreadable, known) {
            found.entry(attempt).or_default().marked.push(Pid::from_u32(pid));
            marked.push((pid, attempt));
        }
        remembered.retain(|(pid, _, _)| silent.contains(pid) && !marked.iter().any(|(found, _)| found == pid));
        for (_, _, attempt) in &remembered {
            found.entry(*attempt).or_default();
        }
        self.known = marked
            .into_iter()
            .filter_map(|(pid, attempt)| Some((pid, started(&self.system, pid)?, attempt)))
            .chain(remembered)
            .collect();
    }
}

/// Turns a decimal such as 2.5 into whole thousandths, 2500. Negative and odd values become 0.
fn thousandths(value: f64) -> u64 {
    let scaled = (value * 1000.0).round();
    if scaled.is_finite() && scaled > 0.0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the value is finite and positive, and the cast saturates at u64::MAX"
        )]
        let whole = scaled as u64;
        whole
    } else {
        0
    }
}

/// Memory available now, in bytes. On macOS this is the kernel's available percentage times the
/// installed memory, the same reading `crates/fleet/scripts/machine-health.sh` uses.
#[cfg(target_os = "macos")]
fn available_memory(_system: &System) -> u64 {
    let level = sysctl_number(c"kern.memorystatus_level").unwrap_or(0).min(100);
    let total = sysctl_number(c"hw.memsize").unwrap_or(0);
    total / 100 * level
}

#[cfg(not(target_os = "macos"))]
fn available_memory(system: &System) -> u64 {
    system.available_memory()
}

/// The kernel's memory pressure level. On macOS it is `kern.memorystatus_vm_pressure_level`
/// (1 normal, 2 warning, 4 critical).
#[cfg(target_os = "macos")]
fn pressure() -> Pressure {
    match sysctl_number(c"kern.memorystatus_vm_pressure_level") {
        Some(4) => Pressure::Critical,
        Some(2) => Pressure::Warning,
        _ => Pressure::Normal,
    }
}

/// The memory pressure level from `/proc/pressure/memory`. Linux reports stall time, not a
/// level, so the levels are starting guesses: 10 percent of the last ten seconds with every task
/// stalled is critical, and 10 percent with some task stalled is a warning.
#[cfg(not(target_os = "macos"))]
fn pressure() -> Pressure {
    let Ok(text) = std::fs::read_to_string("/proc/pressure/memory") else {
        return Pressure::Normal;
    };
    let average = |kind: &str| -> f64 {
        text.lines()
            .find(|line| line.starts_with(kind))
            .and_then(|line| line.split_whitespace().find_map(|field| field.strip_prefix("avg10=")))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0.0)
    };
    if average("full") >= 10.0 {
        Pressure::Critical
    } else if average("some") >= 10.0 {
        Pressure::Warning
    } else {
        Pressure::Normal
    }
}

/// Reads a numeric `sysctl` value of 4 or 8 bytes.
#[cfg(target_os = "macos")]
fn sysctl_number(name: &std::ffi::CStr) -> Option<u64> {
    let mut buffer = [0_u8; 8];
    let mut size = buffer.len();
    // SAFETY: `name` is a valid C string. `buffer` is writable for `size` bytes, and the kernel
    // writes at most `size` bytes and stores the real length back in `size`. No new value is set.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    match (status, size) {
        (0, 4) => Some(u64::from(u32::from_ne_bytes([
            buffer[0], buffer[1], buffer[2], buffer[3],
        ]))),
        (0, 8) => Some(u64::from_ne_bytes(buffer)),
        _ => None,
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    /// A `sleep` that ends with the test, also when the test fails.
    struct Sleeper(std::process::Child);

    impl Sleeper {
        fn start(stdin: Stdio) -> Sleeper {
            let mut sleep = Command::new("sleep");
            sleep
                .arg("600")
                .stdin(stdin)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            Sleeper(sleep.spawn().expect("sleep starts"))
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The kernel may stop telling anything about a child that an earlier scan knew. The child
    /// counts as something left, and is not signalled, until it is gone or can be read again.
    #[test]
    fn a_known_process_that_nothing_can_be_told_about_still_counts() {
        let folder = tempfile::tempdir().expect("a folder");
        let (jobs, tags) = (folder.path().join("jobs"), folder.path().join("tags"));
        for path in [&jobs, &tags] {
            std::fs::create_dir(path).expect("a folder");
        }
        let marker = std::fs::File::create(tags.join("7.1")).expect("a marker file");
        let attempt: AttemptId = "7.1".parse().expect("an attempt");
        let (child, stranger) = (Sleeper::start(marker.into()), Sleeper::start(Stdio::null()));

        let mut readings = Readings::new(BTreeSet::new(), &jobs, &tags).expect("the readings");
        let marked = |found: &BTreeMap<AttemptId, Tagged>| {
            found
                .get(&attempt)
                .map(|tagged| tagged.marked.iter().map(|pid| pid.as_u32()).collect::<Vec<_>>())
        };
        assert_eq!(marked(&readings.scan(0).expect("a scan")), Some(vec![child.0.id()]));

        let id = child.0.id();
        let lost = [id, stranger.0.id()];
        for _ in 0..2 {
            let mut found = BTreeMap::new();
            readings.link(&mut found, Vec::new(), &lost);
            assert_eq!(marked(&found), Some(vec![]), "it is left, and it gets no signal");
            assert_eq!(found.len(), 1, "a stranger belongs to nobody");
        }

        // The scan that knew the child could not read its start time. That is no other process.
        let known = readings.known.clone();
        for (_, start, _) in &mut readings.known {
            *start = 0;
        }
        for _ in 0..2 {
            let mut found = BTreeMap::new();
            readings.link(&mut found, Vec::new(), &lost);
            assert_eq!(marked(&found), Some(vec![]));
        }
        // Its relations can be read again, and its files cannot. Nothing shows yet that it is the
        // same process, so it still gets no signal.
        let raw = i32::try_from(id).expect("a process number");
        let marker::Relation::Kin(kin) = marker::relation(raw) else {
            panic!("anyone may ask about their own child");
        };
        let mut found = BTreeMap::new();
        readings.link(&mut found, vec![kin], &[]);
        assert_eq!(marked(&found), Some(vec![]));

        // Its number now belongs to a process that started at another time.
        readings.known.clone_from(&known);
        for (_, start, _) in &mut readings.known {
            *start += 1;
        }
        let mut found = BTreeMap::new();
        readings.link(&mut found, Vec::new(), &lost);
        assert_eq!(marked(&found), None);

        readings.known = known;
        assert_eq!(
            marked(&readings.scan(0).expect("a scan")),
            Some(vec![child.0.id()]),
            "it can be read again"
        );
        drop(child);
        assert_eq!(marked(&readings.scan(0).expect("a scan")), None);
    }
}
