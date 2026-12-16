//! T3 delegates reserve concurrent thread slots, separately from processes run by workers.
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadPolicy {
    pub cores_per_thread: NonZeroU32,
    pub mb_per_thread: NonZeroU32,
    pub hosts: BTreeMap<String, Host>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub limit: u32,
    pub environments: BTreeMap<String, Environment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub limit: u32,
    pub protect_cores: u32,
    pub protect_mb: u32,
    pub projects: BTreeSet<String>,
}

/// A successful, complete read by the trusted T3 caller. Omit failed reads entirely.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub at_ms: u64,
    pub active: u32,
    pub cpu_count: u32,
    pub cpu_used_percent: u32,
    pub available_mb: u32,
    pub healthy: bool,
    pub projects: BTreeMap<String, String>,
    pub models: BTreeSet<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Reserve {
        key: String,
        project: String,
        model: String,
        samples: BTreeMap<String, Sample>,
        /// The caller's own environment. With it the key never waits. When Fleet would pick
        /// this environment, or none, it leaves the work to the caller and ends the key. Only an
        /// absent field means none. An explicit `null` is refused like any other malformed name.
        #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
        local: Option<String>,
    },
    Finish {
        key: String,
        child: String,
    },
    /// The trusted caller has proof the launch was never sent or was refused before creation.
    NotStarted {
        key: String,
        environment: String,
    },
    Status {
        key: String,
    },
}

/// Reads a field that is there as a string. `#[serde(default)]` covers the absent field.
fn present<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<String>, D::Error> {
    String::deserialize(field).map(Some)
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub environment_id: String,
    pub project_id: String,
    pub provider_instance_id: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Disabled,
    Restricted,
    Missing,
    Stale,
    Pressure,
    NoProject,
    NoModel,
    HostFull,
    Busy,
    Cpu,
    Memory,
    Free(u32),
}

#[derive(Debug, Serialize)]
pub struct Decision {
    pub target: Option<Target>,
    pub verdicts: BTreeMap<String, Verdict>,
}

#[derive(Debug)]
pub struct Inputs<'a> {
    pub project: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub samples: &'a BTreeMap<String, Sample>,
    pub held: &'a BTreeMap<String, u32>,
    pub now: u64,
    pub stale_ms: u64,
}

impl ThreadPolicy {
    pub fn unique_environments(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.hosts.keys().all(|name| !name.trim().is_empty())
            && self.hosts.values().flat_map(|h| h.environments.iter()).all(|(id, e)| {
                !id.trim().is_empty() && seen.insert(id) && e.projects.iter().all(|p| !p.trim().is_empty())
            })
    }

    /// Count live T3 activity conservatively. A launch visible in both sources can
    /// cost two slots until completion. Neither a shrinking VM nor a lost reply frees a hold.
    pub fn decide(&self, input: &Inputs<'_>) -> Decision {
        let mut verdicts = BTreeMap::new();
        let mut best = 0;
        let mut target = None;
        for host in self.hosts.values() {
            let host_free = host.environments.keys().fold(host.limit, |free, id| {
                free.saturating_sub(input.held.get(id).copied().unwrap_or_default())
            });
            for (id, env) in &host.environments {
                let verdict = self.admit(input, id, env, host_free);
                if let Verdict::Free(slots) = verdict
                    && slots > best
                {
                    best = slots;
                    target = Some(Target {
                        environment_id: id.clone(),
                        project_id: input.samples[id].projects[input.project].clone(),
                        provider_instance_id: input.provider.to_owned(),
                        model: input.model.to_owned(),
                    });
                }
                verdicts.insert(id.clone(), verdict);
            }
        }
        Decision { target, verdicts }
    }

    fn admit(&self, i: &Inputs<'_>, id: &str, e: &Environment, host_free: u32) -> Verdict {
        if e.limit == 0 {
            return Verdict::Disabled;
        }
        if !e.projects.contains(i.project) {
            return Verdict::Restricted;
        }
        let Some(s) = i.samples.get(id) else {
            return Verdict::Missing;
        };
        if s.at_ms > i.now || i.now - s.at_ms >= i.stale_ms {
            return Verdict::Stale;
        }
        if !s.healthy || s.cpu_used_percent > 100 {
            return Verdict::Pressure;
        }
        if s.projects.get(i.project).is_none_or(|p| p.trim().is_empty()) {
            return Verdict::NoProject;
        }
        if !s.models.contains(&format!("{}/{}", i.provider, i.model)) {
            return Verdict::NoModel;
        }
        if host_free == 0 {
            return Verdict::HostFull;
        }
        let held = i.held.get(id).copied().unwrap_or_default();
        let room = e.limit.saturating_sub(s.active).saturating_sub(held);
        if room == 0 {
            return Verdict::Busy;
        }
        let idle = u64::from(s.cpu_count) * u64::from(100 - s.cpu_used_percent) / 100;
        let cpu = (u32::try_from(idle).unwrap_or_default().saturating_sub(e.protect_cores) / self.cores_per_thread)
            .saturating_sub(held);
        if cpu == 0 {
            return Verdict::Cpu;
        }
        let mem = (s.available_mb.saturating_sub(e.protect_mb) / self.mb_per_thread).saturating_sub(held);
        if mem == 0 {
            return Verdict::Memory;
        }
        Verdict::Free(room.min(host_free).min(cpu).min(mem))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Record {
    pub project: String,
    pub model: String,
    pub environment: Option<String>,
    pub child: Option<String>,
    pub withdrawn: bool,
    /// The caller's own environment, when Fleet left the request to it. Such a key holds nothing.
    pub ran_locally: Option<String>,
}

/// Where a stored key stands. `status` and the board both classify a record through
/// [`Record::state`], so a new state fails to compile in each until it is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredState<'a> {
    Waiting,
    Held {
        environment: &'a str,
    },
    Finished {
        environment: &'a str,
        child: &'a str,
    },
    Withdrawn,
    /// Fleet left the request to the caller's own machine and holds nothing for it. Fleet does
    /// not know whether a child started there. The key is terminal.
    RanLocally {
        environment: &'a str,
    },
}

impl Record {
    pub(crate) fn state(&self) -> StoredState<'_> {
        if self.withdrawn {
            return StoredState::Withdrawn;
        }
        if let Some(environment) = self.ran_locally.as_deref() {
            return StoredState::RanLocally { environment };
        }
        match (self.environment.as_deref(), self.child.as_deref()) {
            (Some(environment), Some(child)) => StoredState::Finished { environment, child },
            (Some(environment), None) => StoredState::Held { environment },
            (None, Some(_) | None) => StoredState::Waiting,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Reply {
    Withdrawn,
    Waiting {
        verdicts: BTreeMap<String, Verdict>,
    },
    Launch {
        target: Target,
        verdicts: BTreeMap<String, Verdict>,
    },
    Held {
        environment: String,
    },
    Finished {
        environment: String,
        child: String,
    },
    #[serde(rename = "waiting")]
    Pending,
    RanLocally {
        environment: String,
    },
}

#[derive(Debug)]
pub(crate) enum Transition<'a> {
    Withdraw,
    Save {
        project: &'a str,
        model: &'a str,
        decision: Decision,
    },
    /// Records the decision and ends the key in [`StoredState::RanLocally`], holding nothing.
    Local {
        project: &'a str,
        model: &'a str,
        environment: &'a str,
        decision: Decision,
    },
    Release {
        environment: String,
        child: &'a str,
    },
    Read(Reply),
}

impl Request {
    pub(crate) fn key(&self) -> &str {
        match self {
            Self::Reserve { key, .. }
            | Self::Finish { key, .. }
            | Self::Status { key }
            | Self::NotStarted { key, .. } => key,
        }
    }
}

impl ThreadPolicy {
    pub(crate) fn transition<'a>(
        &self,
        request: &'a Request,
        record: Option<Record>,
        child_owner: Option<&str>,
        held: &BTreeMap<String, u32>,
        now: u64,
        stale_ms: u64,
    ) -> Result<Transition<'a>, &'static str> {
        let key = request.key();
        if key.is_empty() || key.trim() != key || key.len() > 200 {
            return Err("Supply a stable request key of 1 to 200 bytes without surrounding whitespace.");
        }
        if let Request::Reserve { local: Some(local), .. } = request
            && (local.is_empty() || local.trim() != local || local.len() > 200)
        {
            return Err("Name the local environment in 1 to 200 bytes without surrounding whitespace.");
        }
        if let Some(saved) = record {
            if let Request::Reserve { project, model, .. } = request
                && (project != &saved.project || model != &saved.model)
            {
                return Err("This key belongs to a different project or model.");
            }
            if let Request::NotStarted { environment, .. } = request {
                if let StoredState::RanLocally { .. } = saved.state() {
                    return Err(LEFT_LOCAL);
                }
                if saved.environment.as_ref() != Some(environment) || saved.child.is_some() {
                    return Err("Only the assigned machine can return an unused permit.");
                }
                return Ok(if saved.withdrawn {
                    Transition::Read(Reply::Withdrawn)
                } else {
                    Transition::Withdraw
                });
            }
            let state = saved.state();
            if let Request::Finish { child, .. } = request {
                let (environment, prior) = match state {
                    StoredState::Withdrawn => return Err("A withdrawn permit has no child."),
                    StoredState::RanLocally { .. } => return Err(LEFT_LOCAL),
                    StoredState::Waiting => return Err("A waiting request has no child to finish."),
                    StoredState::Held { environment } => (environment, None),
                    StoredState::Finished { environment, child } => (environment, Some(child)),
                };
                if child.trim() != child
                    || child.is_empty()
                    || child_owner.is_some_and(|owner| owner != key)
                    || prior.is_some_and(|prior| prior != child)
                {
                    return Err("Supply a unique terminal child ID without surrounding whitespace.");
                }
                return Ok(Transition::Release {
                    environment: environment.to_owned(),
                    child,
                });
            }
            match state {
                StoredState::Withdrawn => return Ok(Transition::Read(Reply::Withdrawn)),
                StoredState::RanLocally { environment } => {
                    return Ok(Transition::Read(Reply::RanLocally {
                        environment: environment.to_owned(),
                    }));
                }
                StoredState::Held { environment } => {
                    return Ok(Transition::Read(Reply::Held {
                        environment: environment.to_owned(),
                    }));
                }
                StoredState::Finished { environment, child } => {
                    return Ok(Transition::Read(Reply::Finished {
                        environment: environment.to_owned(),
                        child: child.to_owned(),
                    }));
                }
                StoredState::Waiting if matches!(request, Request::Status { .. }) => {
                    return Ok(Transition::Read(Reply::Pending));
                }
                // A reserve for a waiting key decides again below.
                StoredState::Waiting => {}
            }
        }
        let Request::Reserve {
            project,
            model,
            samples,
            local,
            ..
        } = request
        else {
            return Err("Unknown thread key.");
        };
        let (provider, slug) = model
            .split_once('/')
            .filter(|(p, s)| !p.is_empty() && !s.is_empty())
            .ok_or("Name the provider and model as provider/model.")?;
        let decision = self.decide(&Inputs {
            project,
            provider,
            model: slug,
            samples,
            held,
            now,
            stale_ms,
        });
        Ok(match local {
            Some(environment)
                if decision
                    .target
                    .as_ref()
                    .is_none_or(|t| &t.environment_id == environment) =>
            {
                Transition::Local {
                    project,
                    model,
                    environment,
                    decision,
                }
            }
            _ => Transition::Save {
                project,
                model,
                decision,
            },
        })
    }
}

const LEFT_LOCAL: &str = "This key was left to its own machine and holds no permit.";

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn guest_changes_never_grant_more_than_current_headroom(
            cores in 1u32..65, percent in 0u32..102, mb in 1u32..65536,
            active in 0u32..6, reserved in 0u32..6, observed in 80u64..105,
            healthy in prop::bool::ANY, linked in prop::bool::ANY,
        ) {
            let policy: ThreadPolicy = toml::from_str(r#"
                cores_per_thread=2
                mb_per_thread=2000
                [hosts.example]
                limit=6
                [hosts.example.environments.vm]
                limit=8
                protect_cores=1
                protect_mb=1000
                projects=["repo"]
            "#).expect("valid policy");
            let sample = Sample {at_ms:observed, active,cpu_count:cores,cpu_used_percent:percent,
                available_mb:mb,healthy,projects:BTreeMap::from([("repo".into(),"p".into())]),
                models:BTreeSet::from(["provider/model".into()])};
            let mut samples = BTreeMap::new();
            if linked {samples.insert("vm".into(),sample);}
            let held = BTreeMap::from([("vm".into(),reserved)]);
            let inputs = Inputs{project:"repo",provider:"provider",model:"model",samples:&samples,held:&held,now:100,stale_ms:15};
            let result=policy.decide(&inputs);
            let needed=reserved+1;
            let fits=linked && healthy && (86..=100).contains(&observed)
                && needed<=6 && needed+active<=8 && mb>=1000+2000*needed
                && cores*100>=cores*percent+100*(1+2*needed);
            prop_assert_eq!(result.target.is_some(), fits);
            prop_assert!(policy.decide(&Inputs{project:"other",..inputs}).target.is_none(), "incompatible request");
            prop_assert!(policy.decide(&Inputs{model:"absent",..inputs}).target.is_none(), "incompatible request");
        }
    }
}

#[cfg(test)]
#[path = "threads_props.rs"]
mod props;
