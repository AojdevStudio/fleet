//! The service's configuration file and `classes.toml`, read once at the edge.
//!
//! [`ServiceConfig::load`] parses both files into the core's types and checks the policy values
//! against the design's timing rules. Nothing past this module reads TOML.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::auth::{Caller, Grant};
use crate::core::{
    Allowed, Arch, BytesPerSec, Capability, ClassName, ClassSpec, ClassTable, Config, Demand, DurationMs, Gpu, GpuKind,
    HealthLimits, HostBudget, HostId, Interval, LoadPerCore, MachineId, MachineSpec, Mib, MilliCores, Needs, Os,
    Permille, PlacementMode, Policy, Principal, ProbeCommand, ProjectName, RetryClass, Scope, SpeedFactor, Split,
    TrustClass, Volume,
};

/// The credential name assigned to the legacy top-level `token_file`, which grants `client` only.
pub const LEGACY_CLIENT_NAME: &str = "legacy-client";

/// A configuration file could not be used. The text is a sentence for the operator.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(String);

fn fail<T>(message: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError(message.into()))
}

/// How often the service and its workers act. These values live beside the core's [`Policy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cadence {
    /// The service places queued jobs and expires leases this often.
    pub tick: DurationMs,
    /// Each worker sends an observation this often.
    pub observe_every: DurationMs,
    /// Each worker renews a running attempt's lease this often.
    pub heartbeat_every: DurationMs,
}

/// One workload class with the commands that select it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassListing {
    /// The class.
    pub name: ClassName,
    /// What the core knows about it.
    pub spec: ClassSpec,
    /// Command prefixes that select this class, such as `cargo build`.
    pub matches: Vec<String>,
}

/// One configured credential: its caller identity and the path to its bearer token file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialSpec {
    /// The credential's name, role, and optional worker machine binding.
    pub caller: Caller,
    /// The file that holds this credential's bearer token.
    pub token_file: PathBuf,
}

/// Everything `fleet serve` needs, parsed and checked.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// The address the HTTP API listens on.
    pub listen: SocketAddr,
    /// The folder for the event log, bundles, logs and artifacts.
    pub data: PathBuf,
    /// Every configured role-scoped credential (including any legacy `token_file` as `client`).
    pub credentials: Vec<CredentialSpec>,
    /// The core's configuration.
    pub core: Config,
    /// How often things happen.
    pub cadence: Cadence,
    /// Every class with its command prefixes, in name order.
    pub classes: Vec<ClassListing>,
    /// Opt-in placement limits for T3 delegates.
    pub threads: Option<crate::core::threads::ThreadPolicy>,
}

impl ServiceConfig {
    /// Reads the service file and the classes file it names, and checks them.
    ///
    /// # Errors
    ///
    /// Returns a sentence that names the file and the problem.
    pub fn load(path: &Path) -> Result<ServiceConfig, ConfigError> {
        let text = std::fs::read_to_string(path)
            .or_else(|error| fail(format!("Fleet could not read {}: {error}.", path.display())))?;
        let file: ServiceFile =
            toml::from_str(&text).or_else(|error| fail(format!("{} is not valid: {error}", path.display())))?;
        let base = path.parent().unwrap_or(Path::new("."));
        let classes_path = base.join(&file.classes);
        let classes_text = std::fs::read_to_string(&classes_path)
            .or_else(|error| fail(format!("Fleet could not read {}: {error}.", classes_path.display())))?;
        let classes = parse_classes(&classes_text)
            .map_err(|ConfigError(message)| ConfigError(format!("{}: {message}", classes_path.display())))?;
        let mut config = build(file, classes)?;
        config.data = base.join(&config.data);
        for credential in &mut config.credentials {
            credential.token_file = base.join(&credential.token_file);
        }
        Ok(config)
    }
}

/// Parses `classes.toml` text.
///
/// # Errors
///
/// Returns a sentence that names the class and the problem.
pub fn parse_classes(text: &str) -> Result<Vec<ClassListing>, ConfigError> {
    let file: BTreeMap<String, ClassFile> =
        toml::from_str(text).or_else(|error| fail(format!("The classes file is not valid: {error}")))?;
    file.into_iter()
        .map(|(name, class)| {
            check_name(&name, "class")?;
            class.into_listing(ClassName(name))
        })
        .collect()
}

fn build(file: ServiceFile, classes: Vec<ClassListing>) -> Result<ServiceConfig, ConfigError> {
    let (policy, cadence) = file.policy.parse()?;
    let class_names: BTreeSet<&ClassName> = classes.iter().map(|class| &class.name).collect();
    let hosts: BTreeMap<HostId, HostBudget> = file
        .hosts
        .into_iter()
        .map(|host| {
            check_name(&host.id, "physical host")?;
            let budget = HostBudget {
                cpu: cores(host.cpu, &format!("The CPU budget of host {}", host.id))?,
                memory: Mib(host.memory_mib),
            };
            Ok((HostId(host.id), budget))
        })
        .collect::<Result<_, ConfigError>>()?;
    let mut machines = BTreeMap::new();
    for machine in file.machines {
        let spec = machine.parse(&class_names, &hosts)?;
        if machines.insert(spec.id.clone(), spec).is_some() {
            return fail("Two machines in the configuration have the same id.");
        }
    }
    let mut credentials = Vec::new();
    let mut credential_names = BTreeSet::new();
    if let Some(token_file) = file.token_file {
        let name = Principal::from(LEGACY_CLIENT_NAME);
        credential_names.insert(name.clone());
        credentials.push(CredentialSpec {
            caller: Caller {
                name,
                grant: Grant::Client,
            },
            token_file,
        });
    }
    for entry in file.credentials {
        let spec = entry.parse(&machines)?;
        if !credential_names.insert(spec.caller.name.clone()) {
            return fail(format!(
                "Two credentials in the configuration share the name {}.",
                spec.caller.name
            ));
        }
        credentials.push(spec);
    }
    if credentials.is_empty() {
        return fail("Configure at least one [[credentials]] entry or a legacy token_file.");
    }
    let table = ClassTable(
        classes
            .iter()
            .map(|class| (class.name.clone(), class.spec.clone()))
            .collect(),
    );
    if file.threads.as_ref().is_some_and(|t| !t.unique_environments()) {
        return fail("Supply unique T3 environment ids and nonempty host, environment and project names.");
    }
    if file.threads.as_ref().is_some_and(|t| !t.valid_providers()) {
        return fail("Supply nonempty T3 provider names without surrounding whitespace or slashes.");
    }
    if file.threads.as_ref().is_some_and(|t| !t.valid_hold_ttl()) {
        return fail(format!(
            "The T3 hold_ttl_ms must be between 1 ms and {} ms.",
            crate::core::threads::MAX_HOLD_TTL_MS
        ));
    }
    if file.threads.as_ref().is_some_and(|t| !t.valid_max_clock_skew()) {
        return fail(format!(
            "The T3 max_clock_skew_ms must be between 1 ms and {} ms.",
            crate::core::threads::MAX_MAX_CLOCK_SKEW_MS
        ));
    }
    Ok(ServiceConfig {
        threads: file.threads,
        listen: file.listen,
        data: file.data,
        credentials,
        core: Config {
            policy,
            classes: table,
            machines,
            hosts,
        },
        cadence,
        classes,
    })
}

/// Refuses policy values that break the design's "Timing rules" section, and values the
/// service cannot work with.
///
/// # Errors
///
/// Returns a sentence that names the values and the rule they break.
pub fn check_timing(policy: &Policy, cadence: &Cadence) -> Result<(), ConfigError> {
    if policy.stale_after >= policy.lease {
        return fail(format!(
            "The stale limit ({}) must be shorter than the lease period ({}). Otherwise a cut-off machine still looks fresh when its lease runs out, and a retry can go back to it.",
            policy.stale_after, policy.lease
        ));
    }
    if cadence.heartbeat_every >= policy.lease {
        return fail(format!(
            "Workers renew leases every {}, which is not shorter than the lease period ({}). A worker could never renew a lease in time.",
            cadence.heartbeat_every, policy.lease
        ));
    }
    if cadence.observe_every >= policy.stale_after {
        return fail(format!(
            "Workers report every {}, which is not shorter than the stale limit ({}). Every machine would look stale between reports.",
            cadence.observe_every, policy.stale_after
        ));
    }
    for (name, value) in [
        ("tick_ms", cadence.tick),
        ("observe_every_ms", cadence.observe_every),
        ("heartbeat_every_ms", cadence.heartbeat_every),
        ("start_within_ms", policy.start_within),
    ] {
        if value.0 == 0 {
            return fail(format!("The policy value {name} must be more than zero."));
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceFile {
    listen: SocketAddr,
    data: PathBuf,
    token_file: Option<PathBuf>,
    #[serde(default)]
    credentials: Vec<CredentialFile>,
    classes: PathBuf,
    policy: PolicyFile,
    threads: Option<crate::core::threads::ThreadPolicy>,
    #[serde(default)]
    machines: Vec<MachineFile>,
    #[serde(default)]
    hosts: Vec<HostFile>,
}

/// Internally tagged so a worker without a machine and a non-worker with a machine cannot parse.
#[derive(Debug, Deserialize)]
#[serde(tag = "role", rename_all = "kebab-case", deny_unknown_fields)]
enum CredentialFile {
    Client {
        name: String,
        token_file: PathBuf,
    },
    Worker {
        name: String,
        machine: String,
        token_file: PathBuf,
    },
    Operator {
        name: String,
        token_file: PathBuf,
    },
}

impl CredentialFile {
    fn parse(self, machines: &BTreeMap<MachineId, MachineSpec>) -> Result<CredentialSpec, ConfigError> {
        let (name, grant, token_file) = match self {
            CredentialFile::Client { name, token_file } => {
                check_name(&name, "credential")?;
                (name, Grant::Client, token_file)
            }
            CredentialFile::Worker {
                name,
                machine,
                token_file,
            } => {
                check_name(&name, "credential")?;
                check_name(&machine, "machine")?;
                let machine_id = MachineId(machine);
                if !machines.contains_key(&machine_id) {
                    return fail(format!(
                        "Worker credential {name} names machine {machine_id}, which has no [[machines]] entry."
                    ));
                }
                (name, Grant::Worker { machine: machine_id }, token_file)
            }
            CredentialFile::Operator { name, token_file } => {
                check_name(&name, "credential")?;
                (name, Grant::Operator, token_file)
            }
        };
        Ok(CredentialSpec {
            caller: Caller {
                name: Principal(name),
                grant,
            },
            token_file,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    stale_after_ms: u64,
    lease_ms: u64,
    requeue_margin_ms: u64,
    start_within_ms: u64,
    aging_interval_ms: NonZeroU64,
    hold_after_ms: u64,
    near_best_percent: u32,
    tick_ms: u64,
    observe_every_ms: u64,
    heartbeat_every_ms: u64,
}

impl PolicyFile {
    fn parse(self) -> Result<(Policy, Cadence), ConfigError> {
        let Some(near_best) = self.near_best_percent.checked_mul(10) else {
            return fail("The policy value near_best_percent is too large.");
        };
        let policy = Policy {
            stale_after: DurationMs(self.stale_after_ms),
            lease: DurationMs(self.lease_ms),
            requeue_margin: DurationMs(self.requeue_margin_ms),
            start_within: DurationMs(self.start_within_ms),
            aging_interval: Interval(self.aging_interval_ms),
            hold_after: DurationMs(self.hold_after_ms),
            near_best: Permille(near_best),
        };
        let cadence = Cadence {
            tick: DurationMs(self.tick_ms),
            observe_every: DurationMs(self.observe_every_ms),
            heartbeat_every: DurationMs(self.heartbeat_every_ms),
        };
        check_timing(&policy, &cadence)?;
        Ok((policy, cadence))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostFile {
    id: String,
    cpu: f64,
    memory_mib: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum GpuFile {
    Metal,
    MetalUnified,
    Cuda { vram_mib: u64 },
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtectedFile {
    #[serde(default)]
    cpu: f64,
    #[serde(default)]
    memory_mib: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineFile {
    id: String,
    os: Os,
    arch: Arch,
    trust: Option<TrustClass>,
    #[serde(default)]
    placement: PlacementMode,
    cores: f64,
    #[serde(default)]
    protected: ProtectedFile,
    load_knee: f64,
    swap_limit_mib: u64,
    #[serde(default)]
    disk_floors_mib: BTreeMap<String, u64>,
    work_volume: String,
    gpu: Option<GpuFile>,
    #[serde(default)]
    capabilities: BTreeSet<String>,
    classes: Option<BTreeSet<String>>,
    projects: Option<BTreeSet<String>>,
    physical_host: Option<String>,
    speed: f64,
    link_mib_per_s: f64,
}

impl MachineFile {
    fn parse(
        self,
        classes: &BTreeSet<&ClassName>,
        hosts: &BTreeMap<HostId, HostBudget>,
    ) -> Result<MachineSpec, ConfigError> {
        check_name(&self.id, "machine")?;
        let id = self.id;
        let Some(trust) = self.trust else {
            return fail(format!("Machine {id} must set trust = \"trusted\" or \"disposable\"."));
        };
        let allowed_classes = match self.classes {
            None => Scope::Any,
            Some(names) => {
                let names: BTreeSet<ClassName> = names.into_iter().map(ClassName).collect();
                if let Some(unknown) = names.iter().find(|name| !classes.contains(name)) {
                    return fail(format!(
                        "Machine {id} allows the class {unknown}, which classes.toml does not define."
                    ));
                }
                Scope::Only(names)
            }
        };
        let physical_host = self.physical_host.map(HostId);
        if let Some(host) = &physical_host
            && !hosts.contains_key(host)
        {
            return fail(format!(
                "Machine {id} names the physical host {host}, which has no [[hosts]] entry."
            ));
        }
        let speed = to_thousandths(self.speed, &format!("The speed of machine {id}"))?;
        let Some(speed) = u32::try_from(speed).ok().and_then(NonZeroU32::new) else {
            return fail(format!(
                "The speed of machine {id} must be more than zero and less than four million."
            ));
        };
        let link = to_thousandths(self.link_mib_per_s, &format!("The link speed of machine {id}"))?;
        let Some(link) = NonZeroU64::new(link.saturating_mul(1024 * 1024) / 1000) else {
            return fail(format!("The link speed of machine {id} must be more than zero."));
        };
        let load_knee = to_thousandths(self.load_knee, &format!("The load knee of machine {id}"))?;
        let Ok(load_knee) = u32::try_from(load_knee) else {
            return fail(format!("The load knee of machine {id} is too large."));
        };
        Ok(MachineSpec {
            os: self.os,
            arch: self.arch,
            trust,
            placement: self.placement,
            cores: cores(self.cores, &format!("The core count of machine {id}"))?,
            protected: Demand {
                cpu: cores(self.protected.cpu, &format!("The protected CPU of machine {id}"))?,
                memory: Mib(self.protected.memory_mib),
                disk: Mib(0),
            },
            limits: HealthLimits {
                load_knee: LoadPerCore(load_knee),
                swap_limit: Mib(self.swap_limit_mib),
                disk_floors: self
                    .disk_floors_mib
                    .into_iter()
                    .map(|(volume, floor)| (Volume(volume), Mib(floor)))
                    .collect(),
            },
            gpu: self.gpu.map(|gpu| match gpu {
                GpuFile::Metal => Gpu::Metal { unified_memory: false },
                GpuFile::MetalUnified => Gpu::Metal { unified_memory: true },
                GpuFile::Cuda { vram_mib } => Gpu::Cuda { vram: Mib(vram_mib) },
            }),
            capabilities: self.capabilities.into_iter().map(Capability).collect(),
            allowed: Allowed {
                classes: allowed_classes,
                projects: self.projects.map_or(Scope::Any, |names| {
                    Scope::Only(names.into_iter().map(ProjectName).collect())
                }),
            },
            physical_host,
            speed: SpeedFactor(speed),
            link: BytesPerSec(link),
            work_volume: Volume(self.work_volume),
            id: MachineId(id),
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassFile {
    cpu: f64,
    memory_mib: u64,
    #[serde(default)]
    disk_mib: u64,
    os: Option<BTreeSet<Os>>,
    arch: Option<BTreeSet<Arch>>,
    gpu: Option<GpuKind>,
    #[serde(default)]
    capabilities: BTreeSet<String>,
    retry: RetryClass,
    probe: Option<Vec<String>>,
    #[serde(default = "whole")]
    split: Split,
    baseline_s: f64,
    #[serde(default, rename = "match")]
    matches: Vec<String>,
}

fn whole() -> Split {
    Split::Whole
}

impl ClassFile {
    fn into_listing(self, name: ClassName) -> Result<ClassListing, ConfigError> {
        if self.probe.as_ref().is_some_and(Vec::is_empty) {
            return fail(format!(
                "The probe of class {name} is empty. Leave it out or name a program."
            ));
        }
        let spec = ClassSpec {
            demand: Demand {
                cpu: cores(self.cpu, &format!("The CPU of class {name}"))?,
                memory: Mib(self.memory_mib),
                disk: Mib(self.disk_mib),
            },
            needs: Needs {
                os: self.os.map_or(Scope::Any, Scope::Only),
                arch: self.arch.map_or(Scope::Any, Scope::Only),
                gpu: self.gpu,
                capabilities: self.capabilities.into_iter().map(Capability).collect(),
            },
            retry: self.retry,
            probe: self.probe.map(ProbeCommand),
            split: self.split,
            baseline: DurationMs(to_thousandths(
                self.baseline_s,
                &format!("The baseline of class {name}"),
            )?),
        };
        Ok(ClassListing {
            name,
            spec,
            matches: self.matches,
        })
    }
}

fn cores(value: f64, what: &str) -> Result<MilliCores, ConfigError> {
    to_thousandths(value, what).map(MilliCores)
}

/// Turns a decimal such as 2.5 into whole thousandths, 2500.
fn to_thousandths(value: f64, what: &str) -> Result<u64, ConfigError> {
    if !value.is_finite() || !(0.0..=1.0e12).contains(&value) {
        return fail(format!("{what} must be a number from 0 to one trillion."));
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value was checked to be finite and within 0 to 1e15 after scaling"
    )]
    let scaled = (value * 1000.0).round() as u64;
    Ok(scaled)
}

/// Names travel in URLs, file names and the `FLEET_ATTEMPT` variable, so they keep to a safe set.
fn check_name(name: &str, what: &str) -> Result<(), ConfigError> {
    let safe = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if safe {
        Ok(())
    } else {
        fail(format!(
            "The {what} name \"{name}\" is not allowed. Use 1 to 64 letters, digits, dots, dashes or underscores."
        ))
    }
}
