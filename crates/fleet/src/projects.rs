//! Approved T3 projects: which machines may work on each one, whether each is ready for placed
//! work, and the steps that make it ready.
//!
//! The approval is a private file, read by [`Approved::parse`]. [`assess`] is pure: it turns one
//! machine's facts and the broker's board into steps or reasons. [`Fleet`] reads the machines and
//! runs steps. Placement itself stays with the broker and T3, so nothing here picks a machine.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use fleet_sched::core::threads::provider_of;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::broker::view::FleetBoard;
use crate::desired::model::SshTransport;
use crate::desired::process::SubprocessRunner;
use crate::desired::py::sh_quote;
use crate::desired::remote::{Connection, Programs, RemoteClient};

const SCRIPT: &str = include_str!("../scripts/projects.py");
const PROBE_TIMEOUT: Duration = Duration::from_secs(90);
/// Longer than the script's own limits for a clone, a fetch and an add together.
const SETUP_TIMEOUT: Duration = Duration::from_secs(960);
/// A clone needs room for the repository and for the worktree of each placed child.
const MIN_FREE_MB: u64 = 10_000;
const NOT_GITHUB: &str = "this is not a GitHub repository. Write github.com/owner/name.";

/// `github.com/owner/name` in lower case, as T3 and the broker name a repository.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetRepository", type = "string")]
#[serde(try_from = "String", into = "String")]
pub struct Repository(String);

impl Repository {
    /// Reads a key or any GitHub remote URL.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        let path = [
            "https://github.com/",
            "ssh://git@github.com/",
            "git@github.com:",
            "github.com/",
        ]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))?;
        let path = path.strip_suffix('/').unwrap_or(path);
        let (owner, name) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
        let plain = |part: &str| {
            !part.is_empty()
                && !part.starts_with(['.', '-'])
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        (plain(owner) && plain(name)).then(|| Self(format!("github.com/{owner}/{name}")))
    }

    fn clone_url(&self) -> String {
        format!("https://{}.git", self.0)
    }
}

impl TryFrom<String> for Repository {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        // The text can hold a sign-in, so the error does not repeat it.
        Self::parse(&text).ok_or_else(|| NOT_GITHUB.into())
    }
}

impl From<Repository> for String {
    fn from(repository: Repository) -> Self {
        repository.0
    }
}

impl fmt::Display for Repository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The approval file. Nothing outside it is ever cloned or added.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approved {
    /// For the command. The app reads the Fleet service from its own setting.
    pub broker: Option<Broker>,
    pub machines: Vec<Worker>,
    pub projects: Vec<Project>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Broker {
    pub address: String,
    pub token_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub id: String,
    /// The SSH target. Left out for the machine this runs on.
    pub ssh: Option<String>,
    #[serde(default)]
    pub ssh_transport: SshTransport,
    pub t3_environment: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub repository: Repository,
    /// `provider/model` as T3 names them. A machine needs at least one.
    pub models: Vec<String>,
    /// The folder on each approved machine, by machine ID.
    pub checkouts: BTreeMap<String, String>,
}

impl Approved {
    /// # Errors
    ///
    /// The first rule the file breaks, as a sentence.
    pub fn parse(text: &str) -> Result<Self, String> {
        let approved: Self = toml::from_str(text).map_err(|e| {
            // The parser's own message quotes keys and values, which can hold a sign-in by mistake.
            let line = e.span().map_or(1, |s| 1 + text[..s.start].matches('\n').count());
            match e.message().trim() {
                NOT_GITHUB => format!("line {line}: {NOT_GITHUB}"),
                _ => format!("line {line} is not what this file can hold. Compare it with projects.example.toml."),
            }
        })?;
        let mut ids = BTreeSet::new();
        let mut environments = BTreeSet::new();
        for machine in &approved.machines {
            if machine
                .ssh
                .as_deref()
                .is_some_and(|s| s.is_empty() || s.starts_with('-'))
            {
                return Err(format!("{}: ssh is not a host name.", machine.id));
            }
            if !ids.insert(machine.id.as_str()) || !environments.insert(machine.t3_environment.as_str()) {
                return Err(format!("{}: this machine is listed twice.", machine.id));
            }
        }
        let mut repositories = BTreeSet::new();
        for project in &approved.projects {
            let name = &project.repository;
            if !repositories.insert(name) {
                return Err(format!("{name} is listed twice."));
            }
            if project.models.is_empty() {
                return Err(format!("{name} lists no model."));
            }
            for (machine, path) in &project.checkouts {
                if !ids.contains(machine.as_str()) {
                    return Err(format!("{name} names {machine}, which is not in machines."));
                }
                let inner = path.strip_prefix("~/").or_else(|| path.strip_prefix('/'));
                if !inner.is_some_and(|p| !p.is_empty() && p.split('/').all(|part| !matches!(part, "" | "." | ".."))) {
                    return Err(format!(
                        "{name} on {machine}: write a full path or one that starts with ~/."
                    ));
                }
            }
        }
        Ok(approved)
    }
}

/// What one machine answered.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Facts {
    pub environment: Option<String>,
    pub server: Option<Server>,
    /// Models by provider, for each provider T3 last saw ready. `None` when none could be read.
    pub providers: Option<BTreeMap<String, Vec<String>>>,
    /// Providers whose status could not be read.
    pub providers_unread: Vec<String>,
    /// `None` when T3's project list could not be read.
    pub projects: Option<Vec<T3Project>>,
    /// Why `projects` is `None`.
    pub error: Option<String>,
    pub checkouts: BTreeMap<Repository, Checkout>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Server {
    pub version: String,
    /// Whether this build takes placed work. `None` when the build could not be read.
    pub places: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct T3Project {
    pub root: String,
    /// It is a checkout, and Git could not read its remotes.
    pub unread: bool,
    pub archived: bool,
    /// The remote T3 names the repository by.
    pub canonical: Option<String>,
    pub origin: Option<String>,
    /// Providers someone turned on or off for this project.
    #[serde(default)]
    pub providers: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PathState {
    Absent,
    Repository,
    Other,
    Unread,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Checkout {
    pub path: String,
    pub state: PathState,
    pub canonical: Option<String>,
    pub origin: Option<String>,
    pub dirty: u32,
    /// The commit placed work needs: the one asked for, or the default branch's.
    pub commit: Option<String>,
    pub has_commit: bool,
    pub free_mb: u64,
    /// Why the checkout or its remote could not be read.
    pub error: Option<String>,
}

/// Whether these remotes are `repository`: by the name T3 gives it, or by `origin`, as on a fork.
fn names(repository: &Repository, canonical: Option<&str>, origin: Option<&str>) -> bool {
    [canonical, origin]
        .into_iter()
        .flatten()
        .any(|url| Repository::parse(url).as_ref() == Some(repository))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetProjectStep")]
#[serde(rename_all = "camelCase")]
pub enum Step {
    Clone,
    FetchCommit,
    AddToT3,
}

/// Why a machine gets no placed work for a project now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetProjectReason")]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Reason {
    Unreachable {
        error: String,
    },
    OtherMachine,
    MachineUnread,
    LowDisk {
        #[ts(type = "number")]
        free_mb: u64,
    },
    PathTaken {
        path: String,
    },
    OtherRepository {
        path: String,
    },
    CannotReadRepository {
        error: String,
    },
    CheckoutUnread {
        path: String,
        error: String,
    },
    ArchivedInT3,
    SeveralInT3,
    T3UsesOtherFolder {
        path: String,
    },
    T3Unread {
        error: String,
    },
    T3NotRunning,
    T3CannotPlace {
        version: String,
    },
    T3BuildUnread {
        version: String,
    },
    NoModel,
    ModelsUnread,
    BrokerUnread {
        error: String,
    },
    NotInBroker,
    BrokerLimitZero,
    BrokerClockAhead,
    NotApprovedInBroker,
    ProviderOff,
    Busy,
}

impl Reason {
    /// Setup would fail or could touch the wrong thing. The other reasons leave setup useful.
    fn stops_setup(&self) -> bool {
        match self {
            Self::Unreachable { .. }
            | Self::OtherMachine
            | Self::MachineUnread
            | Self::LowDisk { .. }
            | Self::PathTaken { .. }
            | Self::OtherRepository { .. }
            | Self::CannotReadRepository { .. }
            | Self::CheckoutUnread { .. }
            | Self::ArchivedInT3
            | Self::SeveralInT3
            | Self::T3UsesOtherFolder { .. }
            | Self::T3Unread { .. }
            | Self::T3NotRunning => true,
            Self::T3CannotPlace { .. }
            | Self::T3BuildUnread { .. }
            | Self::NoModel
            | Self::ModelsUnread
            | Self::BrokerUnread { .. }
            | Self::NotInBroker
            | Self::BrokerLimitZero
            | Self::BrokerClockAhead
            | Self::ProviderOff
            | Self::NotApprovedInBroker
            | Self::Busy => false,
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable { error } => write!(f, "This machine did not answer: {error}"),
            Self::MachineUnread => {
                f.write_str("T3's ID on this machine could not be read, so Fleet can't tell which one it is.")
            }
            Self::OtherMachine => f.write_str("Another T3 machine answered at this address."),
            Self::LowDisk { free_mb } => write!(f, "Only {} GB of disk space is free.", free_mb / 1000),
            Self::PathTaken { path } => write!(f, "{path} holds something that is not this repository."),
            Self::OtherRepository { path } => write!(f, "{path} is a checkout of another repository."),
            Self::CannotReadRepository { error } => {
                write!(f, "This machine can't read the repository without a sign-in: {error}")
            }
            Self::CheckoutUnread { path, error } => write!(f, "Git could not read {path}: {error}"),
            Self::SeveralInT3 => {
                f.write_str("T3 has several projects for this repository here, so it can't choose one.")
            }
            Self::ArchivedInT3 => f.write_str("The project is archived in T3 here. Unarchive it to use this machine."),
            Self::T3UsesOtherFolder { path } => {
                write!(
                    f,
                    "T3 already has this repository at {path}. Approve that folder instead."
                )
            }
            Self::T3Unread { error } => write!(f, "T3's own records could not be read: {error}"),
            Self::T3NotRunning => f.write_str("T3 is not running."),
            Self::T3CannotPlace { version } => write!(f, "T3 {version} does not take placed work."),
            Self::T3BuildUnread { version } => write!(f, "Could not tell if T3 {version} takes placed work."),
            Self::ModelsUnread => {
                f.write_str("T3's record of which models are ready could not be read, so none counts as ready.")
            }
            Self::NoModel => f.write_str("None of the project's models is ready to run here."),
            Self::BrokerUnread { error } => write!(f, "The Fleet service could not be read: {error}"),
            Self::NotInBroker => f.write_str("The Fleet service does not list this machine."),
            Self::BrokerLimitZero => f.write_str("The Fleet service gives this machine no work."),
            Self::BrokerClockAhead => f.write_str("The Fleet service's clock is wrong, so it gives no work."),
            Self::ProviderOff => f.write_str("The Fleet service gives no work to the models that are ready here."),
            Self::NotApprovedInBroker => f.write_str("The Fleet service does not allow this project here."),
            Self::Busy => f.write_str("Every place on this machine is in use now."),
        }
    }
}

/// One project on one machine. It is ready when there are no steps and no reasons. Ready means the
/// machine is prepared and the Fleet service would consider it. The service still reads the
/// machine's load when T3 asks it to place a task, and it can choose another machine then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetProjectReadiness")]
#[serde(rename_all = "camelCase")]
pub struct Readiness {
    pub repository: Repository,
    pub machine: String,
    pub ready: bool,
    /// A reason stops setup, so a person has to act first.
    pub blocked: bool,
    /// What setup would do. Empty when a reason stops setup.
    pub steps: Vec<Step>,
    pub reasons: Vec<Reason>,
    /// `reasons` as sentences.
    pub explanation: Vec<String>,
    pub commit: Option<String>,
    /// Changed files in the checkout. Setup leaves them alone, and they never exclude a machine.
    pub dirty: u32,
    /// The project's models that are ready here.
    pub models: Vec<String>,
}

/// Decides one machine's readiness for one project.
pub fn assess(
    project: &Project,
    machine: &Worker,
    facts: Result<&Facts, &str>,
    board: Result<&FleetBoard, &str>,
) -> Readiness {
    let mut reasons = Vec::new();
    let mut steps = Vec::new();
    let mut models = Vec::new();
    let checkout = facts.ok().and_then(|f| f.checkouts.get(&project.repository));
    match facts {
        Err(error) => reasons.push(Reason::Unreachable { error: error.into() }),
        Ok(facts) if facts.environment.is_none() => reasons.push(Reason::MachineUnread),
        Ok(facts) if facts.environment.as_deref() != Some(&machine.t3_environment) => {
            reasons.push(Reason::OtherMachine);
        }
        Ok(facts) => {
            check_checkout(project, checkout, &mut steps, &mut reasons);
            check_t3(project, facts, checkout, &mut steps, &mut reasons);
            models = usable_models(project, facts);
            if models.is_empty() {
                let unread = |m: &String| facts.providers_unread.iter().any(|p| p == provider_of(m));
                let known = facts.providers.is_some() && !project.models.iter().any(unread);
                reasons.push(if known { Reason::NoModel } else { Reason::ModelsUnread });
            }
        }
    }
    check_broker(project, machine, board, &models, &mut reasons);
    let blocked = reasons.iter().any(Reason::stops_setup);
    if blocked {
        steps.clear();
    }
    Readiness {
        repository: project.repository.clone(),
        machine: machine.id.clone(),
        ready: steps.is_empty() && reasons.is_empty(),
        blocked,
        steps,
        explanation: reasons.iter().map(Reason::to_string).collect(),
        reasons,
        commit: checkout.and_then(|c| c.commit.clone()),
        dirty: checkout.map_or(0, |c| c.dirty),
        models,
    }
}

fn check_checkout(project: &Project, checkout: Option<&Checkout>, steps: &mut Vec<Step>, reasons: &mut Vec<Reason>) {
    let Some(checkout) = checkout else {
        reasons.push(Reason::Unreachable {
            error: "it did not report this project.".into(),
        });
        return;
    };
    let path = checkout.path.clone();
    match checkout.state {
        PathState::Other => return reasons.push(Reason::PathTaken { path }),
        PathState::Unread => {
            let error = checkout.error.clone().unwrap_or_default();
            return reasons.push(Reason::CheckoutUnread { path, error });
        }
        PathState::Repository
            if !names(
                &project.repository,
                checkout.canonical.as_deref(),
                checkout.origin.as_deref(),
            ) =>
        {
            return reasons.push(Reason::OtherRepository { path });
        }
        PathState::Absent => steps.push(Step::Clone),
        PathState::Repository if !checkout.has_commit => steps.push(Step::FetchCommit),
        PathState::Repository => {}
    }
    if let Some(error) = &checkout.error {
        reasons.push(Reason::CannotReadRepository { error: error.clone() });
    }
    if checkout.free_mb < MIN_FREE_MB {
        reasons.push(Reason::LowDisk {
            free_mb: checkout.free_mb,
        });
    }
}

fn check_t3(
    project: &Project,
    facts: &Facts,
    checkout: Option<&Checkout>,
    steps: &mut Vec<Step>,
    reasons: &mut Vec<Reason>,
) {
    match &facts.server {
        None => reasons.push(Reason::T3NotRunning),
        Some(Server { version, places }) => match places {
            Some(true) => {}
            Some(false) => reasons.push(Reason::T3CannotPlace {
                version: version.clone(),
            }),
            None => reasons.push(Reason::T3BuildUnread {
                version: version.clone(),
            }),
        },
    }
    let Some(projects) = &facts.projects else {
        return reasons.push(Reason::T3Unread {
            error: facts.error.clone().unwrap_or_else(|| "no answer".into()),
        });
    };
    // It could be a second project for this repository, and then T3 could not choose one.
    if let Some(unread) = projects.iter().find(|p| p.unread) {
        return reasons.push(Reason::CheckoutUnread {
            path: unread.root.clone(),
            error: "T3 has a project there, and it could be this repository.".into(),
        });
    }
    let live: Vec<_> = projects.iter().filter(|p| !p.archived).collect();
    let path = checkout.map(|c| c.path.as_str());
    let ours = |p: &T3Project| {
        Some(p.root.as_str()) == path || names(&project.repository, p.canonical.as_deref(), p.origin.as_deref())
    };
    match t3_choice(&project.repository, &live) {
        Choice::Several => reasons.push(Reason::SeveralInT3),
        Choice::One(chosen) if Some(chosen.root.as_str()) != path => {
            // Placed work would use that folder, so preparing this one would help nothing.
            reasons.push(Reason::T3UsesOtherFolder {
                path: chosen.root.clone(),
            });
        }
        Choice::One(_) => {}
        // `t3 project add` would unarchive it, and archiving was someone's choice.
        Choice::None if projects.iter().any(|p| p.archived && ours(p)) => reasons.push(Reason::ArchivedInT3),
        Choice::None => steps.push(Step::AddToT3),
    }
}

enum Choice<'a> {
    None,
    One(&'a T3Project),
    Several,
}

/// The project a placed task would use, by T3's own rule (`resolveRemoteProject` in
/// `integrations/t3/automatic.patch`): the only one named by this repository, or, when none is, the
/// only one whose `origin` is it.
fn t3_choice<'a>(repository: &Repository, live: &[&'a T3Project]) -> Choice<'a> {
    let named = |url: fn(&T3Project) -> Option<&str>| -> Vec<&'a T3Project> {
        live.iter()
            .copied()
            .filter(|p| url(p).and_then(Repository::parse).as_ref() == Some(repository))
            .collect()
    };
    let canonical = named(|p| p.canonical.as_deref());
    if let [one] = canonical[..] {
        return Choice::One(one);
    }
    if !canonical.is_empty() {
        return Choice::Several;
    }
    match named(|p| p.origin.as_deref())[..] {
        [] => Choice::None,
        [one] => Choice::One(one),
        _ => Choice::Several,
    }
}

/// The project's models that a ready provider has here and that no one turned off for it.
fn usable_models(project: &Project, facts: &Facts) -> Vec<String> {
    let live: Vec<_> = facts.projects.iter().flatten().filter(|p| !p.archived).collect();
    let turned = match t3_choice(&project.repository, &live) {
        Choice::One(chosen) => Some(&chosen.providers),
        Choice::None | Choice::Several => None,
    };
    let usable = |model: &&String| {
        model.split_once('/').is_some_and(|(provider, slug)| {
            let off = turned.and_then(|t| t.get(provider)) == Some(&false);
            let ready = facts.providers.as_ref().and_then(|p| p.get(provider));
            !off && ready.is_some_and(|models| models.iter().any(|m| m == slug))
        })
    };
    project.models.iter().filter(usable).cloned().collect()
}

fn check_broker(
    project: &Project,
    machine: &Worker,
    board: Result<&FleetBoard, &str>,
    models: &[String],
    reasons: &mut Vec<Reason>,
) {
    let board = match board {
        Ok(board) => board,
        Err(error) => return reasons.push(Reason::BrokerUnread { error: error.into() }),
    };
    let listed = board
        .policy
        .hosts
        .values()
        .find_map(|host| Some((host, host.environments.get(&machine.t3_environment)?)));
    let Some((host, environment)) = listed else {
        return reasons.push(Reason::NotInBroker);
    };
    if board.clock_skew_ms > board.policy.max_clock_skew_ms {
        reasons.push(Reason::BrokerClockAhead);
    }
    if !environment.projects.contains(&project.repository.0) {
        reasons.push(Reason::NotApprovedInBroker);
    }
    let held = |id: &str| board.holds.values().filter(|e| *e == id).count();
    let on_host: usize = host.environments.keys().map(|id| held(id)).sum();
    let full = |limit: u32, holds: usize| holds >= usize::try_from(limit).unwrap_or(usize::MAX);
    // A provider the service does not cap has no limit on the board.
    let caps: Vec<_> = models
        .iter()
        .map(|model| {
            let provider = provider_of(model);
            let entry = board.providers.iter().find(|p| p.provider == provider);
            entry.and_then(|p| Some((p.limit?, p.holds)))
        })
        .collect();
    let every_model = |stopped: fn(u32, u32) -> bool| {
        !caps.is_empty()
            && caps
                .iter()
                .all(|cap| cap.is_some_and(|(limit, holds)| stopped(limit, holds)))
    };
    if environment.limit == 0 || host.limit == 0 {
        reasons.push(Reason::BrokerLimitZero);
    } else if every_model(|limit, _| limit == 0) {
        reasons.push(Reason::ProviderOff);
    } else if full(environment.limit, held(&machine.t3_environment))
        || full(host.limit, on_host)
        || every_model(|limit, holds| holds >= limit)
    {
        reasons.push(Reason::Busy);
    }
}

/// What setup did on one machine for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub repository: Repository,
    pub machine: String,
    pub done: Vec<Step>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct SetupReply {
    done: Vec<Step>,
    failed: Option<Step>,
    error: Option<String>,
}

/// Runs the script on the machines. A fake [`RemoteClient`] runner stands in for them in tests.
#[derive(Debug)]
pub struct Fleet {
    pub remote: RemoteClient,
    pub local: RemoteClient,
}

impl Fleet {
    /// The real programs on this machine.
    pub fn installed() -> Self {
        let (runner, limit) = (std::sync::Arc::new(SubprocessRunner), Duration::from_secs(20));
        Self {
            remote: RemoteClient::new(runner.clone(), limit, Programs::installed()),
            local: RemoteClient::local(runner, limit),
        }
    }

    fn run<T: serde::de::DeserializeOwned>(
        &self,
        machine: &Worker,
        request: &serde_json::Value,
        timeout: Duration,
    ) -> Result<T, String> {
        let client = if machine.ssh.is_some() {
            &self.remote
        } else {
            &self.local
        };
        let connection = Connection {
            id: &machine.id,
            target: machine.ssh.as_deref(),
            setting: "ssh",
            transport: machine.ssh_transport,
            windows: false,
        };
        let script = format!(
            "exec python3 -I - {} <<'FLEET_PROJECTS_PY'\n{SCRIPT}\nFLEET_PROJECTS_PY\n",
            sh_quote(&request.to_string())
        );
        let reply = client.run_script(connection, &script, Some(timeout)).map_err(|e| e.0)?;
        serde_json::from_str(reply.trim()).map_err(|_| "it gave an answer that Fleet can't read.".into())
    }

    /// Reads every approved machine once, all at the same time. Changes nothing.
    pub fn read(
        &self,
        approved: &Approved,
        commits: &BTreeMap<Repository, String>,
    ) -> BTreeMap<String, Result<Facts, String>> {
        std::thread::scope(|scope| {
            let reads: Vec<_> = approved
                .machines
                .iter()
                .map(|machine| {
                    let wanted: Vec<_> = approved
                        .projects
                        .iter()
                        .filter_map(|p| Some(want(p, p.checkouts.get(&machine.id)?, commits.get(&p.repository))))
                        .collect();
                    let request = serde_json::json!({"op": "probe", "projects": wanted});
                    (machine, scope.spawn(move || self.run(machine, &request, PROBE_TIMEOUT)))
                })
                .collect();
            reads
                .into_iter()
                .map(|(machine, read)| {
                    let facts = read.join().unwrap_or_else(|_| Err("the read stopped.".into()));
                    (machine.id.clone(), facts)
                })
                .collect()
        })
    }

    /// Runs the steps of each row, one row at a time. A row with no steps is left alone.
    pub fn set_up(&self, approved: &Approved, rows: &[Readiness]) -> Vec<Outcome> {
        rows.iter()
            .filter(|row| !row.steps.is_empty())
            .filter_map(|row| {
                let machine = approved.machines.iter().find(|m| m.id == row.machine)?;
                let project = approved.projects.iter().find(|p| p.repository == row.repository)?;
                let project = want(project, project.checkouts.get(&machine.id)?, row.commit.as_ref());
                let request = serde_json::json!({"op": "setup", "project": project, "steps": row.steps});
                let (done, error) = match self.run::<SetupReply>(machine, &request, SETUP_TIMEOUT) {
                    Ok(reply) => (
                        reply.done,
                        reply
                            .failed
                            .map(|step| format!("{step:?}: {}", reply.error.unwrap_or_default())),
                    ),
                    Err(error) => (Vec::new(), Some(error)),
                };
                Some(Outcome {
                    repository: row.repository.clone(),
                    machine: row.machine.clone(),
                    done,
                    error,
                })
            })
            .collect()
    }
}

fn want(project: &Project, path: &str, commit: Option<&String>) -> serde_json::Value {
    serde_json::json!({
        "repository": project.repository,
        "path": path,
        "clone_url": project.repository.clone_url(),
        "commit": commit,
    })
}

/// Every approved project on every machine it is approved for.
pub fn assess_all(
    approved: &Approved,
    facts: &BTreeMap<String, Result<Facts, String>>,
    board: Result<&FleetBoard, &str>,
) -> Vec<Readiness> {
    approved
        .projects
        .iter()
        .flat_map(|project| {
            approved
                .machines
                .iter()
                .filter(|machine| project.checkouts.contains_key(&machine.id))
                .map(move |machine| {
                    let read = match facts.get(&machine.id) {
                        Some(Ok(facts)) => Ok(facts),
                        Some(Err(error)) => Err(error.as_str()),
                        None => Err("it was not read."),
                    };
                    assess(project, machine, read, board)
                })
        })
        .collect()
}

/// One answer for the app's Projects page, and the settings it was read under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetProjectsRead")]
#[serde(rename_all = "camelCase")]
pub struct ProjectsRead {
    /// [`crate::model::FleetView::settings_revision`] at the read.
    pub settings_revision: u32,
    pub view: ProjectsView,
}

/// What the app's Projects page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "FleetProjects")]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProjectsView {
    /// There is no approval file at `path`.
    NotSetUp { path: String },
    /// Every row comes from one read of the machines that ended at `read_at`.
    Read {
        /// The approval file the rows come from.
        path: String,
        read_at: DateTime<Utc>,
        rows: Vec<Readiness>,
    },
}

/// Reads every approved machine and project. Changes nothing, and can take as long as the slowest
/// machine's limit. `board` is asked after the machines answer, so the rows use what the service
/// allows by then.
///
/// # Errors
///
/// A sentence when the approval file can't be read or breaks a rule.
pub fn read_view(
    path: &std::path::Path,
    fleet: &Fleet,
    board: impl FnOnce() -> Result<FleetBoard, String>,
) -> Result<ProjectsView, String> {
    // The page shows a command that names this file, and it can run from any folder.
    let path = &std::path::absolute(path).map_err(|e| format!("{} is not a usable path: {e}", path.display()))?;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProjectsView::NotSetUp {
                path: path.display().to_string(),
            });
        }
        Err(error) => return Err(format!("{} could not be read: {error}", path.display())),
    };
    let approved = Approved::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let facts = fleet.read(&approved, &BTreeMap::new());
    let board = board();
    Ok(ProjectsView::Read {
        path: path.display().to_string(),
        read_at: Utc::now(),
        rows: assess_all(&approved, &facts, board.as_ref().map_err(String::as_str)),
    })
}

#[cfg(test)]
#[path = "projects_tests.rs"]
mod tests;
