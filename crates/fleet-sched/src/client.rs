//! The client commands: `run`, `submit`, `wait`, `status`, `logs`, `cancel`, `explain`,
//! `capacity`, `jobs`, `classes`, `artifacts`, `retry` and `resolve`.
//!
//! Each prints text for a person, or JSON with `--json`. `run` and `wait` end with the job's exit
//! code. Progress notes go to standard error, so standard output holds only the job's output or
//! the JSON.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Method;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::api::{
    self, ArtifactManifest, ArtifactsView, ClassList, Explanation, JobView, MachineCapacity, SubmitRequest,
    SubmitResponse,
};
use crate::config::ClassListing;
use crate::core::{
    AttemptId, ClassName, Demand, ExitStatus, IdempotencyKey, JobId, JobSpec, JobState, MachineId, Mib, MilliCores,
    Principal, Priority, ProjectName, RetryClass, SourceRef, Submitter, TrustClass,
};
use crate::http::Api;
use crate::source::{self, BundleKind, Snapshot};

/// How long one long poll waits before the client asks again.
const POLL: Duration = Duration::from_secs(20);

/// What to submit, from the `run` and `submit` flags.
#[derive(Debug, Clone)]
pub struct SubmitOptions {
    /// The program and its arguments.
    pub command: Vec<String>,
    /// The class. Inferred from the command when absent.
    pub class: Option<String>,
    /// The trust class of machine this job requires.
    pub trust: TrustClass,
    /// The retry class. The class's default when absent.
    pub retry: Option<RetryClass>,
    /// The priority.
    pub priority: u8,
    /// The project.
    pub project: Option<String>,
    /// Paths to bring back, relative to the repository's top folder.
    pub artifacts: Vec<String>,
    /// Ignored files to send anyway.
    pub includes: Vec<PathBuf>,
    /// The remote workers fetch.
    pub remote: String,
    /// Send no source. The job runs in an empty folder.
    pub no_source: bool,
    /// The idempotency key. A new one when absent.
    pub key: Option<String>,
    /// CPU in cores, in place of the class's default.
    pub cpu: Option<f64>,
    /// Memory in MiB, in place of the class's default.
    pub memory_mib: Option<u64>,
}

/// The `fleet` client for one service.
#[derive(Debug, Clone)]
pub struct Client {
    api: Api,
    json: bool,
}

/// What `run --json` prints.
#[derive(Debug, Serialize)]
struct RunReport {
    job: JobView,
    artifacts: Option<ArtifactManifest>,
    saved_to: Option<PathBuf>,
}

impl Client {
    /// A client that prints text, or JSON when `json` is set.
    #[must_use]
    pub fn new(api: Api, json: bool) -> Client {
        Client { api, json }
    }

    fn print_json(&self, value: &impl Serialize) -> anyhow::Result<()> {
        println!("{}", serde_json::to_string_pretty(value)?);
        Ok(())
    }

    /// `fleet submit`: sends the job and prints its id.
    ///
    /// # Errors
    ///
    /// Fails when the source cannot be sent or the service refuses the job.
    pub async fn submit(&self, options: &SubmitOptions) -> anyhow::Result<i32> {
        let (submitted, _) = self.send(options, BundleKind::Thin, None).await?;
        if self.json {
            self.print_json(&submitted)?;
        } else {
            println!("{}", submitted.job);
        }
        Ok(0)
    }

    /// `fleet run`: sends the job, streams its output, waits, fetches and checks its artifacts,
    /// and returns the job's exit code. A job whose worker lacked the source's base commit is
    /// sent once more with a complete bundle.
    ///
    /// # Errors
    ///
    /// Fails when the job cannot be sent or followed, or an artifact's hash does not match.
    pub async fn run(&self, options: &SubmitOptions, out: &Path) -> anyhow::Result<i32> {
        let (submitted, snapshot) = self.send(options, BundleKind::Thin, None).await?;
        note(&format!("Fleet job {} submitted.", submitted.job));
        let mut view = self.follow(submitted.job).await?;
        if matches!(
            view.state,
            JobState::Failed {
                exit: ExitStatus::SourceUnavailable,
                ..
            }
        ) && snapshot.is_some()
        {
            note("The worker lacked a commit the bundle builds on. Fleet sends the job again with a complete bundle.");
            let key = format!("{}.complete", view.spec.key);
            let (again, _) = self.send(options, BundleKind::Complete, Some(key)).await?;
            note(&format!("Fleet job {} submitted.", again.job));
            view = self.follow(again.job).await?;
        }
        // A job that waits for a person to confirm whether it ran has no artifacts to wait for.
        let ready = if view.done {
            self.artifacts_ready(&view).await?
        } else {
            None
        };
        let (manifest, saved_to) = match ready {
            Some(manifest) => {
                let folder = out.join(view.id.to_string());
                self.save_artifacts(view.id, &manifest, &folder).await?;
                (Some(manifest), Some(folder))
            }
            None => (None, None),
        };
        let code = view.exit_code.unwrap_or(api::EXIT_CLIENT_ERROR);
        if self.json {
            self.print_json(&RunReport {
                job: view,
                artifacts: manifest,
                saved_to,
            })?;
        } else {
            note(&format!("Job {}: {}", view.id, view.summary));
            if let (Some(manifest), Some(folder)) = (&manifest, &saved_to) {
                note(&format!(
                    "{} artifacts saved in {} with matching SHA-256.",
                    manifest.files.len(),
                    folder.display()
                ));
                for missing in &manifest.missing {
                    note(missing);
                }
            }
        }
        Ok(code)
    }

    /// Builds the spec, sends the bundle and submits. Returns the answer and the snapshot.
    async fn send(
        &self,
        options: &SubmitOptions,
        kind: BundleKind,
        key: Option<String>,
    ) -> anyhow::Result<(SubmitResponse, Option<Snapshot>)> {
        let classes: ClassList = self.api.get("/classes").await?;
        let class = pick_class(&classes, options.class.as_deref(), &options.command)?;
        let snapshot = if options.no_source {
            None
        } else {
            let start = std::env::current_dir()?;
            let remote = options.remote.clone();
            let includes = options.includes.clone();
            let taken = tokio::task::spawn_blocking(move || source::snapshot(&start, &remote, &includes, kind)).await?;
            match taken {
                Ok(snapshot) => Some(snapshot),
                Err(source::SnapshotError::NotARepository(_)) => {
                    note("This folder is not in a Git repository, so the job runs in an empty folder.");
                    None
                }
                Err(error) => return Err(error.into()),
            }
        };
        let mut command = options.command.clone();
        if let Some(snapshot) = &snapshot {
            let path = format!("/bundles/{}?complete={}", snapshot.commit, kind == BundleKind::Complete);
            self.api.put_file(&path, &snapshot.bundle).await?;
            let here = std::env::current_dir()?.canonicalize()?;
            let inside = here
                .strip_prefix(snapshot.root.canonicalize()?)
                .unwrap_or(Path::new(""));
            if !inside.as_os_str().is_empty() {
                // The job runs from the same folder inside the repository as the submitter.
                let mut wrapped = vec![
                    "sh".to_owned(),
                    "-c".to_owned(),
                    "cd \"$1\" && shift && exec \"$@\"".to_owned(),
                    "fleet-cd".to_owned(),
                    inside.display().to_string(),
                ];
                wrapped.extend(command);
                command = wrapped;
            }
        }
        let demand_override = match (options.cpu, options.memory_mib) {
            (None, None) => None,
            (cpu, memory) => Some(Demand {
                cpu: cpu.map_or(class.spec.demand.cpu, cores),
                memory: memory.map_or(class.spec.demand.memory, Mib),
                disk: class.spec.demand.disk,
            }),
        };
        let spec = JobSpec {
            key: IdempotencyKey(
                key.or_else(|| options.key.clone())
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            ),
            class: class.name.clone(),
            trust: options.trust,
            command,
            source: snapshot.as_ref().map(|snapshot| SourceRef {
                repo: snapshot.remote.clone(),
                commit: snapshot.commit.clone(),
                tree: snapshot.tree.clone(),
                bundle: crate::core::Bytes(snapshot.bundle_size),
            }),
            project: options.project.clone().map(ProjectName),
            submitter: Submitter {
                who: Principal(
                    std::env::var("FLEET_WHO")
                        .or_else(|_| std::env::var("USER"))
                        .unwrap_or_else(|_| "unknown".to_owned()),
                ),
                machine: MachineId(
                    sysinfo::System::host_name()
                        .map(|name| name.split('.').next().unwrap_or_default().to_owned())
                        .unwrap_or_default(),
                ),
            },
            retry: options.retry.unwrap_or(class.spec.retry),
            priority: Priority(options.priority),
            demand_override,
            artifacts: options.artifacts.clone(),
        };
        let submitted: SubmitResponse = self.api.post("/jobs", &SubmitRequest { spec }).await?;
        Ok((submitted, snapshot))
    }

    /// Streams the job's output until it ends, following each new attempt. Returns the final
    /// view, or the view of a job that waits for a person to confirm.
    async fn follow(&self, job: JobId) -> anyhow::Result<JobView> {
        let mut current: Option<AttemptId> = None;
        let mut offset = 0_u64;
        loop {
            let mut request = self
                .api
                .request(Method::GET, &format!("/jobs/{job}/logs"), POLL)
                .query(&[
                    ("offset", offset.to_string()),
                    ("wait_ms", POLL.as_millis().to_string()),
                ]);
            if let Some(attempt) = current {
                request = request.query(&[("attempt", attempt.to_string())]);
            }
            let response = self.api.send(request).await?;
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned)
                    .unwrap_or_default()
            };
            let answered: Option<AttemptId> = header("x-fleet-attempt").parse().ok();
            let next: u64 = header("x-fleet-next-offset").parse().unwrap_or(offset);
            let done = header("x-fleet-done") == "true";
            let bytes = response.bytes().await?;
            if current.is_none() && answered.is_some() {
                current = answered;
            }
            self.echo(&bytes)?;
            offset = next;
            if bytes.is_empty() || done {
                let view: JobView = self.api.get(&format!("/jobs/{job}")).await?;
                if let Some(newest) = view.attempt
                    && current != Some(newest)
                {
                    // A new attempt replaced the one being followed.
                    current = Some(newest);
                    offset = 0;
                    let machine = view
                        .machine
                        .as_ref()
                        .map_or_else(String::new, |machine| format!(" on {machine}"));
                    note(&format!("Attempt {newest} runs{machine}."));
                    continue;
                }
                if done && view.done {
                    return Ok(view);
                }
                if matches!(view.state, JobState::NeedsConfirmation { .. }) {
                    note(&view.summary);
                    return Ok(view);
                }
            }
        }
    }

    /// Writes job output: to standard output for a person, to standard error with `--json`.
    fn echo(&self, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.json {
            let mut err = std::io::stderr().lock();
            err.write_all(bytes)?;
            err.flush()
        } else {
            let mut out = std::io::stdout().lock();
            out.write_all(bytes)?;
            out.flush()
        }
    }

    /// Waits for the artifacts of a job that ended with a result.
    async fn artifacts_ready(&self, view: &JobView) -> anyhow::Result<Option<ArtifactManifest>> {
        if view.spec.artifacts.is_empty() {
            return Ok(None);
        }
        loop {
            let request = self
                .api
                .request(Method::GET, &format!("/jobs/{}/artifacts", view.id), POLL)
                .query(&[("wait_ms", POLL.as_millis().to_string())]);
            match self.api.json::<ArtifactsView>(request).await? {
                ArtifactsView::None => return Ok(None),
                ArtifactsView::Ready { manifest, .. } => return Ok(Some(manifest)),
                ArtifactsView::Pending => {}
            }
        }
    }

    /// Downloads each artifact into `folder` and checks its SHA-256.
    async fn save_artifacts(&self, job: JobId, manifest: &ArtifactManifest, folder: &Path) -> anyhow::Result<()> {
        for (index, file) in manifest.files.iter().enumerate() {
            if !api::is_relative_path(&file.path) {
                anyhow::bail!("The service named an artifact path outside the folder: {}.", file.path);
            }
            let target = folder.join(&file.path);
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let partial = target.with_extension("fleet-part");
            self.api
                .download(&format!("/jobs/{job}/artifacts/{index}"), &partial)
                .await?;
            let digest = hex::encode(Sha256::digest(tokio::fs::read(&partial).await?));
            if digest != file.sha256 {
                tokio::fs::remove_file(&partial).await?;
                anyhow::bail!(
                    "The artifact {} arrived with SHA-256 {digest}, and the worker recorded {}. Fleet removed the copy.",
                    file.path,
                    file.sha256
                );
            }
            if file.executable {
                tokio::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755)).await?;
            }
            tokio::fs::rename(&partial, &target).await?;
        }
        Ok(())
    }

    /// `fleet wait`: waits until the job ends or `timeout` passes, and returns its exit code.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot be reached or the timeout passes first.
    pub async fn wait(&self, job: JobId, timeout: Option<Duration>) -> anyhow::Result<i32> {
        let deadline = timeout.map(|timeout| tokio::time::Instant::now() + timeout);
        loop {
            let wait = deadline.map_or(POLL, |deadline| {
                deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .min(POLL)
            });
            let request = self
                .api
                .request(Method::GET, &format!("/jobs/{job}/wait"), wait)
                .query(&[("wait_ms", wait.as_millis().to_string())]);
            let view: JobView = self.api.json(request).await?;
            let settled = view.done || matches!(view.state, JobState::NeedsConfirmation { .. });
            if settled {
                let code = view.exit_code.unwrap_or(api::EXIT_CLIENT_ERROR);
                self.show_job(&view)?;
                return Ok(code);
            }
            if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
                self.show_job(&view)?;
                anyhow::bail!("Job {job} did not end before the timeout.");
            }
        }
    }

    fn show_job(&self, view: &JobView) -> anyhow::Result<()> {
        if self.json {
            return self.print_json(view);
        }
        println!("Job {}: {}", view.id, view.summary);
        println!("  class    {}", view.spec.class);
        println!("  trust    {}", view.spec.trust);
        println!("  command  {}", view.spec.command.join(" "));
        println!("  retry    {}", retry_name(view.spec.retry));
        println!("  key      {}", view.spec.key);
        println!(
            "  from     {} on {}",
            view.spec.submitter.who, view.spec.submitter.machine
        );
        if let Some(source) = &view.spec.source {
            println!("  source   {} at {}", source.repo, source.commit);
        }
        if !view.spec.artifacts.is_empty() {
            println!("  returns  {}", view.spec.artifacts.join(", "));
        }
        Ok(())
    }

    /// `fleet status`: one job, with why it waits when it is queued.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot be reached or has no such job.
    pub async fn status(&self, job: JobId) -> anyhow::Result<i32> {
        let view: JobView = self.api.get(&format!("/jobs/{job}")).await?;
        self.show_job(&view)?;
        Ok(0)
    }

    /// `fleet logs`: the job's output, once or until it ends.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot be reached.
    pub async fn logs(&self, job: JobId, follow: bool, attempt: Option<AttemptId>) -> anyhow::Result<i32> {
        if follow {
            self.follow(job).await?;
            return Ok(0);
        }
        let mut offset = 0_u64;
        loop {
            let mut request = self
                .api
                .request(Method::GET, &format!("/jobs/{job}/logs"), Duration::ZERO)
                .query(&[("offset", offset.to_string())]);
            if let Some(attempt) = attempt {
                request = request.query(&[("attempt", attempt.to_string())]);
            }
            let response = self.api.send(request).await?;
            let next: u64 = response
                .headers()
                .get("x-fleet-next-offset")
                .and_then(|value| value.to_str().ok()?.parse().ok())
                .unwrap_or(offset);
            let bytes = response.bytes().await?;
            let mut out = std::io::stdout().lock();
            out.write_all(&bytes)?;
            out.flush()?;
            if bytes.is_empty() || next == offset {
                return Ok(0);
            }
            offset = next;
        }
    }

    /// `fleet cancel`.
    ///
    /// # Errors
    ///
    /// Fails when the job has ended or does not exist.
    pub async fn cancel(&self, job: JobId) -> anyhow::Result<i32> {
        let view: JobView = self.api.post(&format!("/jobs/{job}/cancel"), &()).await?;
        self.show_job(&view)?;
        Ok(0)
    }

    /// `fleet resolve`: a person's statement about whether an attempt that lost its lease ran.
    ///
    /// # Errors
    ///
    /// Fails when the job does not need confirmation.
    pub async fn resolve(&self, job: JobId, ran: bool) -> anyhow::Result<i32> {
        let view: JobView = self
            .api
            .post(&format!("/jobs/{job}/resolve"), &serde_json::json!({ "ran": ran }))
            .await?;
        self.show_job(&view)?;
        Ok(0)
    }

    /// `fleet clear-quarantine`: an operator clears an open quarantine on a machine.
    ///
    /// # Errors
    ///
    /// Fails when the machine has no open quarantine for the attempt or the caller is not an operator.
    pub async fn clear_quarantine(&self, machine: &MachineId, attempt: AttemptId) -> anyhow::Result<i32> {
        let updated: MachineCapacity = self
            .api
            .post(&format!("/machines/{machine}/quarantines/{attempt}/clear"), &())
            .await?;
        if self.json {
            self.print_json(&updated)?;
        } else {
            println!(
                "Cleared quarantine for attempt {attempt} on {machine}. Open quarantines remaining: {}.",
                updated.quarantines.len()
            );
        }
        Ok(0)
    }

    /// `fleet retry`: submits an ended job's spec again with a new key.
    ///
    /// # Errors
    ///
    /// Fails when the job has not ended.
    pub async fn retry(&self, job: JobId) -> anyhow::Result<i32> {
        let view: JobView = self.api.get(&format!("/jobs/{job}")).await?;
        if !view.done {
            anyhow::bail!("Job {job} has not ended. Cancel it first, or wait for it.");
        }
        let mut spec = view.spec;
        spec.key = IdempotencyKey(format!("{}.retry.{}", spec.key, uuid::Uuid::new_v4()));
        let submitted: SubmitResponse = self.api.post("/jobs", &SubmitRequest { spec }).await?;
        if self.json {
            self.print_json(&submitted)?;
        } else {
            println!("{}", submitted.job);
        }
        Ok(0)
    }

    /// `fleet explain`: the newest decision, one line per machine.
    ///
    /// # Errors
    ///
    /// Fails when the job does not exist.
    pub async fn explain(&self, job: JobId) -> anyhow::Result<i32> {
        let explanation: Explanation = self.api.get(&format!("/jobs/{job}/explain")).await?;
        if self.json {
            self.print_json(&explanation)?;
            return Ok(0);
        }
        for line in &explanation.lines {
            println!("{line}");
        }
        match explanation.replay_matches {
            Some(true) => println!("Replaying the decision on its stored inputs gives the same answer."),
            Some(false) => println!("Replaying the decision on its stored inputs gives a different answer."),
            None => {}
        }
        Ok(0)
    }

    /// `fleet capacity`: each machine's free CPU and memory, and why it cannot take work.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot be reached.
    pub async fn capacity(&self) -> anyhow::Result<i32> {
        let machines: Vec<MachineCapacity> = self.api.get("/capacity").await?;
        if self.json {
            self.print_json(&machines)?;
            return Ok(0);
        }
        println!(
            "{:<20} {:<10} {:<6} {:<6} {:>12} {:>12} {:>9}  WHY NOT",
            "MACHINE", "TRUST", "READY", "FRESH", "FREE CPU", "FREE MEMORY", "ATTEMPTS"
        );
        for machine in machines {
            let why = match machine.problem {
                Some(problem) => problem,
                None if !machine.quarantines.is_empty() => {
                    let first = &machine.quarantines[0];
                    format!(
                        "The machine is quarantined after failed cleanup of attempt {}: {}",
                        first.attempt, first.reason
                    )
                }
                None => String::new(),
            };
            println!(
                "{:<20} {:<10} {:<6} {:<6} {:>12} {:>12} {:>9}  {}",
                machine.machine.to_string(),
                machine
                    .trust
                    .map_or_else(|| "unknown".to_owned(), |trust| trust.to_string()),
                yes_no(machine.ready),
                yes_no(machine.fresh),
                machine.free_cpu.map_or_else(|| "-".to_owned(), |cpu| cpu.to_string()),
                machine
                    .free_memory
                    .map_or_else(|| "-".to_owned(), |memory| memory.to_string()),
                machine.reservations.len(),
                why
            );
        }
        Ok(0)
    }

    /// `fleet jobs`: jobs that have not ended and the newest ended ones, or every job.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot be reached.
    pub async fn jobs(&self, all: bool) -> anyhow::Result<i32> {
        let request = self
            .api
            .request(Method::GET, "/jobs", Duration::ZERO)
            .query(&[("all", all.to_string())]);
        let jobs: Vec<JobView> = self.api.json(request).await?;
        if self.json {
            self.print_json(&jobs)?;
            return Ok(0);
        }
        println!(
            "{:>6}  {:<19} {:<20} {:<16} COMMAND",
            "JOB", "STATE", "MACHINE", "CLASS"
        );
        for job in jobs {
            let mut command = job.spec.command.join(" ");
            if command.len() > 60 {
                let cut = (0..=57)
                    .rev()
                    .find(|index| command.is_char_boundary(*index))
                    .unwrap_or(0);
                command.truncate(cut);
                command.push_str("...");
            }
            println!(
                "{:>6}  {:<19} {:<20} {:<16} {command}",
                job.id.to_string(),
                state_name(&job.state),
                job.machine.map(|machine| machine.to_string()).unwrap_or_default(),
                job.spec.class.to_string()
            );
        }
        Ok(0)
    }

    /// `fleet classes`: the workload classes and the commands that select them.
    ///
    /// # Errors
    ///
    /// Fails when the service cannot be reached.
    pub async fn classes(&self) -> anyhow::Result<i32> {
        let classes: ClassList = self.api.get("/classes").await?;
        if self.json {
            self.print_json(&classes)?;
            return Ok(0);
        }
        println!("{:<20} {:>12} {:>10} {:<13} MATCHES", "CLASS", "CPU", "MEMORY", "RETRY");
        for class in classes {
            println!(
                "{:<20} {:>12} {:>10} {:<13} {}",
                class.name.to_string(),
                class.spec.demand.cpu.to_string(),
                class.spec.demand.memory.to_string(),
                retry_name(class.spec.retry),
                class.matches.join(", ")
            );
        }
        Ok(0)
    }

    /// `fleet artifacts`: downloads a job's artifacts into `out/<job>` and checks their hashes.
    ///
    /// # Errors
    ///
    /// Fails when a download fails or a hash does not match.
    pub async fn artifacts(&self, job: JobId, out: &Path) -> anyhow::Result<i32> {
        let view: JobView = self.api.get(&format!("/jobs/{job}")).await?;
        let Some(manifest) = self.artifacts_ready(&view).await? else {
            anyhow::bail!("Job {job} has no artifacts.");
        };
        let folder = out.join(job.to_string());
        self.save_artifacts(job, &manifest, &folder).await?;
        if self.json {
            self.print_json(&manifest)?;
        } else {
            for file in &manifest.files {
                println!("{}  {}", file.sha256, folder.join(&file.path).display());
            }
            for missing in &manifest.missing {
                note(missing);
            }
        }
        Ok(0)
    }
}

/// Picks the class: the named one, or the class whose `match` prefix fits the most words of the
/// command.
fn pick_class<'a>(
    classes: &'a [ClassListing],
    named: Option<&str>,
    command: &[String],
) -> anyhow::Result<&'a ClassListing> {
    if let Some(named) = named {
        let wanted = ClassName::from(named);
        return classes
            .iter()
            .find(|class| class.name == wanted)
            .ok_or_else(|| anyhow::anyhow!("The service has no class {named}. Known classes: {}.", names(classes)));
    }
    let best = classes
        .iter()
        .flat_map(|class| class.matches.iter().map(move |prefix| (class, prefix)))
        .filter_map(|(class, prefix)| {
            let words: Vec<&str> = prefix.split_whitespace().collect();
            let fits = !words.is_empty()
                && words.len() <= command.len()
                && words.iter().zip(command).all(|(word, part)| word == part);
            fits.then_some((words.len(), class))
        })
        .max_by_key(|(length, _)| *length);
    best.map(|(_, class)| class).ok_or_else(|| {
        anyhow::anyhow!(
            "Fleet cannot tell the class of \"{}\". Pass --class. Known classes: {}.",
            command.join(" "),
            names(classes)
        )
    })
}

fn names(classes: &[ClassListing]) -> String {
    classes
        .iter()
        .map(|class| class.name.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn cores(value: f64) -> MilliCores {
    let scaled = (value * 1000.0).round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the value is clamped to zero and up, and the cast saturates"
    )]
    let whole = scaled.max(0.0) as u64;
    MilliCores(whole)
}

fn retry_name(retry: RetryClass) -> &'static str {
    match retry {
        RetryClass::Idempotent => "idempotent",
        RetryClass::AtMostOnce => "at-most-once",
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn state_name(state: &JobState) -> &'static str {
    match state {
        JobState::Queued { .. } => "queued",
        JobState::Leased { .. } => "assigned",
        JobState::Running { .. } => "running",
        JobState::Succeeded { .. } => "succeeded",
        JobState::Failed { .. } => "failed",
        JobState::RanNoResult { .. } => "ran, no result",
        JobState::Cancelled => "cancelled",
        JobState::NeedsConfirmation { .. } => "needs confirmation",
    }
}

/// A progress note for a person, on standard error.
fn note(text: &str) {
    eprintln!("{text}");
}
