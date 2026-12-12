//! Each invariant, stated once as a checker. A checker returns `Err` with a sentence that says
//! what broke.
//!
//! The checkers restate the rules from `docs/SCHEDULER.md` on their own. They do not call the
//! library's admission code, so a bug there cannot hide from them.

use fleet_sched::core::{
    Claim, Decision, Demand, FleetView, HostId, JobRequest, MachineId, MachineSpec, MachineView, Scope, Verdict,
};

pub type Checked = Result<(), String>;

fn claimed(machine: &MachineView) -> Demand {
    machine
        .claims
        .iter()
        .map(Claim::demand)
        .fold(Demand::default(), |sum, demand| sum + demand)
}

/// Invariants 1 and 4 on one machine: its claims plus its protected share fit its capacity.
pub fn machine_within_capacity(view: &FleetView, id: &MachineId) -> Checked {
    let machine = &view.machines[id];
    let spec = &machine.spec;
    let held = claimed(machine);
    if spec.protected.cpu.0 + held.cpu.0 > spec.cores.0 {
        return Err(format!(
            "{id} is overcommitted on CPU: {} protected plus {} claimed is more than {} cores.",
            spec.protected.cpu.0, held.cpu.0, spec.cores.0
        ));
    }
    if let Some(observation) = &machine.observation
        && spec.protected.memory.0 + held.memory.0 > observation.value.memory_total.0
    {
        return Err(format!(
            "{id} is overcommitted on memory: {} MiB protected plus {} MiB claimed is more than {} MiB.",
            spec.protected.memory.0, held.memory.0, observation.value.memory_total.0
        ));
    }
    Ok(())
}

/// Invariant 1 on one physical host: its guests' claims fit its budget.
pub fn host_within_budget(view: &FleetView, host: &HostId) -> Checked {
    let Some(budget) = view.hosts.get(host) else {
        return Ok(());
    };
    let held = view
        .machines
        .values()
        .filter(|machine| machine.spec.physical_host.as_ref() == Some(host))
        .map(claimed)
        .fold(Demand::default(), |sum, demand| sum + demand);
    if held.cpu > budget.cpu || held.memory > budget.memory {
        return Err(format!(
            "The guests of {host} claim more than its budget: {held:?} against {budget:?}."
        ));
    }
    Ok(())
}

/// Invariants 1 and 4 over a whole view: no machine and no physical host is overcommitted.
pub fn no_overcommit(view: &FleetView) -> Checked {
    for id in view.machines.keys() {
        machine_within_capacity(view, id)?;
    }
    for host in view.hosts.keys() {
        host_within_budget(view, host)?;
    }
    Ok(())
}

/// Invariant 1 for one decision: the chosen machine and its host still fit after the job's claim.
pub fn chosen_has_room(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    let mut view = decision.inputs.view.clone();
    let machine = view.machines.get_mut(chosen).ok_or("The choice is not in the view.")?;
    machine.claims.push(Claim::Hold {
        job: decision.inputs.job.id,
        demand: decision.inputs.job.demand(),
    });
    let host = machine.spec.physical_host.clone();
    machine_within_capacity(&view, chosen)?;
    if let Some(host) = host {
        if !view.hosts.contains_key(&host) {
            return Err(format!("{chosen} runs on {host}, which has no budget."));
        }
        host_within_budget(&view, &host)?;
    }
    Ok(())
}

/// Invariant 2: the chosen machine has an observation younger than the stale limit.
pub fn chosen_is_fresh(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    let view = &decision.inputs.view;
    let Some(observation) = &view.machines[chosen].observation else {
        return Err(format!("{chosen} was chosen with no observation."));
    };
    let age = decision.inputs.now.0.saturating_sub(observation.at.0);
    if age >= view.policy.stale_after.0 {
        return Err(format!("{chosen} was chosen with an observation {age} ms old."));
    }
    Ok(())
}

fn compatible(job: &JobRequest, spec: &MachineSpec) -> bool {
    let needs = &job.class.needs;
    let os = match &needs.os {
        Scope::Any => true,
        Scope::Only(set) => set.contains(&spec.os),
    };
    let arch = match &needs.arch {
        Scope::Any => true,
        Scope::Only(set) => set.contains(&spec.arch),
    };
    let gpu = needs
        .gpu
        .is_none_or(|kind| spec.gpu.is_some_and(|gpu| gpu.kind() == kind));
    os && arch && gpu && needs.capabilities.is_subset(&spec.capabilities)
}

fn permitted(job: &JobRequest, spec: &MachineSpec) -> bool {
    let class = match &spec.allowed.classes {
        Scope::Any => true,
        Scope::Only(set) => set.contains(&job.spec.class),
    };
    let project = match (&spec.allowed.projects, &job.spec.project) {
        (Scope::Any, _) => true,
        (Scope::Only(set), Some(project)) => set.contains(project),
        (Scope::Only(_), None) => false,
    };
    class && project
}

/// Invariant 3: the chosen machine is compatible with the class and permitted for the job.
pub fn chosen_is_compatible_and_permitted(decision: &Decision) -> Checked {
    let Some(chosen) = &decision.choice else {
        return Ok(());
    };
    let spec = &decision.inputs.view.machines[chosen].spec;
    if !compatible(&decision.inputs.job, spec) {
        return Err(format!("{chosen} was chosen but is not compatible with the class."));
    }
    if !permitted(&decision.inputs.job, spec) {
        return Err(format!("{chosen} was chosen but does not permit the class or project."));
    }
    Ok(())
}

/// The choice rule: a job with an eligible machine gets one, and the choice is eligible and
/// within the tolerance of the best estimate.
pub fn choice_follows_rule(decision: &Decision) -> Checked {
    let estimates: Vec<(&MachineId, u64)> = decision
        .verdicts
        .iter()
        .filter_map(|(id, verdict)| match verdict {
            Verdict::Eligible(fit) => Some((id, fit.estimate.0)),
            Verdict::Excluded(_) => None,
        })
        .collect();
    let best = estimates.iter().map(|(_, estimate)| *estimate).min();
    match (&decision.choice, best) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err("A machine was eligible, and the decision chose none.".to_owned()),
        (Some(chosen), None) => Err(format!("{chosen} was chosen, and no machine was eligible.")),
        (Some(chosen), Some(best)) => {
            let (_, estimate) = estimates
                .iter()
                .find(|(id, _)| *id == chosen)
                .ok_or(format!("{chosen} was chosen but is not eligible."))?;
            let tolerance = u128::from(decision.inputs.view.policy.near_best.0) + 1000;
            if u128::from(*estimate) * 1000 > u128::from(best) * tolerance {
                return Err(format!(
                    "{chosen} was chosen at {estimate} ms, beyond the tolerance of {best} ms."
                ));
            }
            Ok(())
        }
    }
}

/// Invariant 10: replaying `place` on the stored inputs gives the stored decision.
pub fn replays(decision: &Decision) -> Checked {
    if decision.replay() != *decision {
        return Err(format!(
            "Replaying the decision for job {} gave a different answer.",
            decision.inputs.job.id
        ));
    }
    Ok(())
}

/// Every checker that applies to one decision.
pub fn decision(decision: &Decision) -> Checked {
    chosen_is_fresh(decision)?;
    chosen_is_compatible_and_permitted(decision)?;
    chosen_has_room(decision)?;
    choice_follows_rule(decision)?;
    replays(decision)
}
