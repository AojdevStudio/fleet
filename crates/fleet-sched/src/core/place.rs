//! Placement: the eight admission checks and the choice rule.
//!
//! [`place`] is a pure function of a job, a [`FleetView`] and the time. Its [`Decision`] stores
//! those inputs, so replaying `place` on them gives the same decision.

use std::cmp::{Reverse, max, min};
use std::collections::{BTreeMap, BTreeSet};

use super::class::Needs;
use super::decision::{
    Decision, Exclusion, Fit, FleetView, HealthProblem, Incompatibility, JobRequest, MachineView, NotPermitted,
    PlaceInputs, Verdict,
};
use super::ids::{Capability, MachineId, Volume};
use super::job::JobSpec;
use super::machine::{Gpu, MachineSpec, Observation, PlacementMode, Pressure, Scope};
use super::units::{Demand, DurationMs, Mib, Timestamp};

impl Decision {
    /// Runs `place` again on the stored inputs.
    #[must_use]
    pub fn replay(&self) -> Decision {
        place(&self.inputs.job, &self.inputs.view, self.inputs.now)
    }
}

/// Decides where `job` runs: applies the eight admission checks to every machine in `view`, in
/// order, then the choice rule to the machines that pass.
///
/// The choice rule takes the machines whose estimate is within `policy.near_best` of the best,
/// then picks the one with the fewest capabilities the job does not need, then the most free
/// CPU, then the most free memory, then the first by id.
#[must_use]
pub fn place(job: &JobRequest, view: &FleetView, now: Timestamp) -> Decision {
    let demand = job.demand();
    let verdicts: BTreeMap<MachineId, Verdict> = view
        .machines
        .iter()
        .map(|(id, machine)| {
            let verdict = match admit(job, demand, machine, view, now) {
                Ok(fit) => Verdict::Eligible(fit),
                Err(exclusion) => Verdict::Excluded(exclusion),
            };
            (id.clone(), verdict)
        })
        .collect();

    let fits: Vec<(&MachineId, &Fit)> = verdicts
        .iter()
        .filter_map(|(id, verdict)| match verdict {
            Verdict::Eligible(fit) => Some((id, fit)),
            Verdict::Excluded(_) => None,
        })
        .collect();
    let choice = fits.iter().map(|(_, fit)| fit.estimate).min().and_then(|best| {
        let scale = u128::from(view.policy.near_best.0) + 1000;
        fits.iter()
            .filter(|(_, fit)| u128::from(fit.estimate.0) * 1000 <= u128::from(best.0) * scale)
            .min_by_key(|(id, fit)| {
                (
                    fit.unneeded_capabilities,
                    Reverse(fit.free_cpu),
                    Reverse(fit.free_memory),
                    *id,
                )
            })
            .map(|(id, _)| (*id).clone())
    });

    Decision {
        inputs: PlaceInputs {
            job: job.clone(),
            view: view.clone(),
            now,
        },
        verdicts,
        choice,
    }
}

/// Applies the eight admission checks to one machine of `view`.
pub(super) fn admit(
    job: &JobRequest,
    demand: Demand,
    machine: &MachineView,
    view: &FleetView,
    now: Timestamp,
) -> Result<Fit, Exclusion> {
    let spec = &machine.spec;
    compatible(&job.class.needs, spec).map_err(Exclusion::Incompatible)?;
    permitted(&job.spec, spec).map_err(Exclusion::NotPermitted)?;
    if let Some(quarantine) = machine.quarantines.first() {
        return Err(Exclusion::Quarantined {
            attempt: quarantine.attempt,
            reason: quarantine.reason.clone(),
        });
    }

    let Some(stamped) = &machine.observation else {
        return Err(Exclusion::NotObserved);
    };
    let age = now.since(stamped.at);
    if age >= view.policy.stale_after {
        return Err(Exclusion::Stale {
            age,
            limit: view.policy.stale_after,
        });
    }
    let observation = &stamped.value;
    healthy(spec, observation, machine, demand).map_err(Exclusion::Unhealthy)?;

    let claimed = machine.claimed();

    // Check 6. Outside load is busy CPU minus what Fleet's tagged processes use. The protected
    // share is a floor for it, so idle services are not counted twice.
    let outside = observation.busy - observation.fleet_usage.cpu;
    let cpu_floor = max(spec.protected.cpu, outside);
    let free_cpu = spec.cores - cpu_floor - claimed.cpu;
    if cpu_floor + claimed.cpu + demand.cpu > spec.cores {
        return Err(Exclusion::CpuShort {
            needed: demand.cpu,
            free: free_cpu,
        });
    }

    // Check 7. Memory available now must cover the reserved memory jobs have not taken yet,
    // this job and the protected share. Reservations also never exceed total memory minus the
    // protected share, which keeps that promise when a reading disagrees with the ledger.
    let unused = claimed.memory - observation.fleet_usage.memory;
    let free_memory = min(
        observation.memory_available - unused - spec.protected.memory,
        observation.memory_total - claimed.memory - spec.protected.memory,
    );
    if unused + demand.memory + spec.protected.memory > observation.memory_available
        || claimed.memory + demand.memory + spec.protected.memory > observation.memory_total
    {
        return Err(Exclusion::MemoryShort {
            needed: demand.memory,
            free: free_memory,
        });
    }

    if let Some(host) = &spec.physical_host {
        let Some(budget) = view.hosts.get(host) else {
            return Err(Exclusion::UnknownHost(host.clone()));
        };
        let used = view.host_claimed(host);
        if used.cpu + demand.cpu > budget.cpu {
            return Err(Exclusion::HostCpuShort {
                host: host.clone(),
                needed: demand.cpu,
                free: budget.cpu - used.cpu,
            });
        }
        if used.memory + demand.memory > budget.memory {
            return Err(Exclusion::HostMemoryShort {
                host: host.clone(),
                needed: demand.memory,
                free: budget.memory - used.memory,
            });
        }
    }

    Ok(Fit {
        estimate: estimate(job, spec),
        unneeded_capabilities: spec.capabilities.difference(&job.class.needs.capabilities).count(),
        free_cpu: free_cpu - demand.cpu,
        free_memory: free_memory - demand.memory,
    })
}

fn compatible(needs: &Needs, spec: &MachineSpec) -> Result<(), Incompatibility> {
    if !needs.os.includes(&spec.os) {
        return Err(Incompatibility::Os(spec.os));
    }
    if !needs.arch.includes(&spec.arch) {
        return Err(Incompatibility::Arch(spec.arch));
    }
    if let Some(kind) = needs.gpu
        && spec.gpu.map(Gpu::kind) != Some(kind)
    {
        return Err(Incompatibility::Gpu(kind));
    }
    let missing: BTreeSet<Capability> = needs.capabilities.difference(&spec.capabilities).cloned().collect();
    if !missing.is_empty() {
        return Err(Incompatibility::Capabilities(missing));
    }
    Ok(())
}

fn permitted(job: &JobSpec, spec: &MachineSpec) -> Result<(), NotPermitted> {
    if spec.trust != job.trust {
        return Err(NotPermitted::Trust {
            machine: spec.trust,
            job: job.trust,
        });
    }
    if spec.placement == PlacementMode::Manual {
        return Err(NotPermitted::ManualOnly);
    }
    if !spec.allowed.classes.includes(&job.class) {
        return Err(NotPermitted::Class(job.class.clone()));
    }
    let project_allowed = match &job.project {
        Some(project) => spec.allowed.projects.includes(project),
        None => spec.allowed.projects == Scope::Any,
    };
    if !project_allowed {
        return Err(NotPermitted::Project(job.project.clone()));
    }
    Ok(())
}

fn healthy(
    spec: &MachineSpec,
    observation: &Observation,
    machine: &MachineView,
    demand: Demand,
) -> Result<(), HealthProblem> {
    let limits = &spec.limits;
    if observation.load_per_core >= limits.load_knee {
        return Err(HealthProblem::Load {
            load: observation.load_per_core,
            knee: limits.load_knee,
        });
    }
    if observation.swap_used >= limits.swap_limit {
        return Err(HealthProblem::Swap {
            used: observation.swap_used,
            limit: limits.swap_limit,
        });
    }
    if observation.pressure == Pressure::Critical {
        return Err(HealthProblem::PressureCritical);
    }

    // Disk written by pending attempts and holds does not show in free space yet.
    let unwritten = machine
        .claims
        .iter()
        .filter(|claim| claim.disk_unwritten())
        .fold(Mib::default(), |sum, claim| sum + claim.demand().disk);
    let mut volumes: BTreeMap<&Volume, Mib> = limits
        .disk_floors
        .iter()
        .map(|(volume, floor)| (volume, *floor))
        .collect();
    let work = volumes.entry(&spec.work_volume).or_default();
    *work = *work + unwritten + demand.disk;
    for (volume, needed) in volumes {
        let Some(free) = observation.disk_free.get(volume) else {
            return Err(HealthProblem::DiskUnread(volume.clone()));
        };
        if *free < needed {
            return Err(HealthProblem::Disk {
                volume: volume.clone(),
                needed,
                free: *free,
            });
        }
    }
    Ok(())
}

/// Source transfer time plus run time on this machine, rounded up to whole milliseconds.
fn estimate(job: &JobRequest, spec: &MachineSpec) -> DurationMs {
    let transfer = job.spec.source.as_ref().map_or(0, |source| {
        (u128::from(source.bundle.0) * 1000).div_ceil(u128::from(spec.link.0.get()))
    });
    let run = (u128::from(job.class.baseline.0) * 1000).div_ceil(u128::from(spec.speed.0.get()));
    DurationMs(u64::try_from(transfer + run).unwrap_or(u64::MAX))
}
