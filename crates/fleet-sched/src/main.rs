//! The `fleet` command: the scheduler service, the worker and the client commands.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use fleet_sched::api::EXIT_CLIENT_ERROR;
use fleet_sched::client::{Client, SubmitOptions};
use fleet_sched::config::ServiceConfig;
use fleet_sched::core::{AttemptId, JobId, MachineId, RetryClass};
use fleet_sched::http::{Api, Connection};
use fleet_sched::worker::WorkerOptions;

/// Fleet runs work on the best machine in the fleet.
#[derive(Debug, Parser)]
#[command(name = "fleet", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    #[command(flatten)]
    connection: ConnectionArgs,
}

/// Where the service is. Flags first, then FLEET_SERVER and FLEET_TOKEN_FILE or FLEET_TOKEN,
/// then fleet/client.toml in the user's config folder.
#[derive(Debug, Args)]
struct ConnectionArgs {
    /// The service's address, such as http://build-01:7480.
    #[arg(long, global = true)]
    server: Option<String>,
    /// A file that holds the service's bearer token.
    #[arg(long, global = true)]
    token_file: Option<PathBuf>,
}

impl ConnectionArgs {
    fn api(&self) -> anyhow::Result<Api> {
        Ok(Connection::resolve(self.server.clone(), self.token_file.clone())?.api())
    }
}

#[derive(Debug, Args)]
struct Output {
    /// Print JSON for a program in place of text.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct JobArgs {
    /// The job's number.
    job: u64,
    #[command(flatten)]
    output: Output,
}

#[derive(Debug, Args)]
struct SubmitArgs {
    /// The workload class. Fleet infers it from the command when you leave it out.
    #[arg(long)]
    class: Option<String>,
    /// The job is safe to run twice. A lost attempt is queued again.
    #[arg(long, conflicts_with = "at_most_once")]
    idempotent: bool,
    /// Running the job twice could repeat consequential work. A lost attempt waits for a person.
    #[arg(long)]
    at_most_once: bool,
    /// The priority. Higher runs first.
    #[arg(long, default_value_t = 0)]
    priority: u8,
    /// The project the job belongs to.
    #[arg(long)]
    project: Option<String>,
    /// A path to bring back, relative to the repository's top folder. Repeat for more.
    #[arg(long = "artifact")]
    artifacts: Vec<String>,
    /// An ignored file to send anyway. Repeat for more.
    #[arg(long = "include")]
    includes: Vec<PathBuf>,
    /// The remote that workers fetch.
    #[arg(long, default_value = "origin")]
    remote: String,
    /// Send no source. The job runs in an empty folder.
    #[arg(long)]
    no_source: bool,
    /// The idempotency key. The same key twice gives one job.
    #[arg(long)]
    key: Option<String>,
    /// CPU to reserve in cores, in place of the class's default.
    #[arg(long)]
    cpu: Option<f64>,
    /// Memory to reserve in MiB, in place of the class's default.
    #[arg(long)]
    memory_mib: Option<u64>,
    #[command(flatten)]
    output: Output,
    /// The command to run, after `--`.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

impl SubmitArgs {
    fn options(&self) -> SubmitOptions {
        SubmitOptions {
            command: self.command.clone(),
            class: self.class.clone(),
            retry: match (self.idempotent, self.at_most_once) {
                (true, _) => Some(RetryClass::Idempotent),
                (false, true) => Some(RetryClass::AtMostOnce),
                (false, false) => None,
            },
            priority: self.priority,
            project: self.project.clone(),
            artifacts: self.artifacts.clone(),
            includes: self.includes.clone(),
            remote: self.remote.clone(),
            no_source: self.no_source,
            key: self.key.clone(),
            cpu: self.cpu,
            memory_mib: self.memory_mib,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Reserve, inspect or finish a T3 delegate. Reads a JSON request from stdin.
    Thread,
    /// Offline maintenance for the thread broker store (requires `fleet serve` to be stopped).
    ThreadStore {
        /// The service's configuration file.
        #[arg(long, short)]
        config: PathBuf,
        #[command(subcommand)]
        action: ThreadStoreAction,
    },
    /// Run the scheduler service.
    Serve {
        /// The service's configuration file.
        #[arg(long, short)]
        config: PathBuf,
    },
    /// Run jobs on this machine for the service.
    Worker {
        /// The machine id this worker registers as. It must match a [[machines]] entry.
        #[arg(long, env = "FLEET_MACHINE")]
        machine: Option<String>,
        /// The folder for job folders and the source cache.
        #[arg(long, env = "FLEET_WORKER_DATA")]
        data: Option<PathBuf>,
    },
    /// Submit a job, stream its output, wait, fetch its artifacts, and exit with its exit code.
    Run {
        #[command(flatten)]
        submit: SubmitArgs,
        /// The folder that receives artifacts, in a folder named for the job. The default is
        /// `fleet-artifacts` in the system's temporary folder, outside the repository, so the
        /// next source snapshot does not pick the files up.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Submit a job and print its number.
    Submit(SubmitArgs),
    /// Wait for a job to end and exit with its exit code.
    Wait {
        #[command(flatten)]
        job: JobArgs,
        /// Give up after this many seconds.
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Show a job, and why it waits when it is queued.
    Status(JobArgs),
    /// Print a job's output.
    Logs {
        /// The job's number.
        job: u64,
        /// Keep printing until the job ends.
        #[arg(long, short)]
        follow: bool,
        /// The attempt, such as 12.2. The newest when left out.
        #[arg(long)]
        attempt: Option<AttemptId>,
    },
    /// Cancel a job.
    Cancel(JobArgs),
    /// Show where a job went and why, one line per machine.
    Explain(JobArgs),
    /// Show each machine's free CPU and memory, and why it cannot take work.
    Capacity(Output),
    /// List jobs.
    Jobs {
        /// Every job, not only those that have not ended and the newest that have.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        output: Output,
    },
    /// List the workload classes and the commands that select them.
    Classes(Output),
    /// Download a job's artifacts and check their SHA-256.
    Artifacts {
        #[command(flatten)]
        job: JobArgs,
        /// The folder that receives them, in a folder named for the job. The default is
        /// `fleet-artifacts` in the system's temporary folder.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Submit an ended job again with a new key.
    Retry(JobArgs),
    /// State whether an attempt that lost its lease ran.
    Resolve {
        #[command(flatten)]
        job: JobArgs,
        /// The attempt ran.
        #[arg(long, conflicts_with = "did_not_run", required_unless_present = "did_not_run")]
        ran: bool,
        /// The attempt did not run, so the job may run again.
        #[arg(long)]
        did_not_run: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ThreadStoreAction {
    /// Inspect or reconcile unmigrated intermediate holds. Dry run unless --apply is passed.
    Reconcile {
        /// Apply the reconciliation changes to threads.sqlite3 (dry run when omitted).
        #[arg(long)]
        apply: bool,
        /// Mark the named hold key expired (repeatable).
        #[arg(long = "expire")]
        expire: Vec<String>,
        /// Leave the named hold key live (repeatable).
        #[arg(long = "keep-live")]
        keep_live: Vec<String>,
        #[command(flatten)]
        output: Output,
    },
    /// Record stamped expired holds as withdrawn before downgrading to a pre-lease broker. Dry run unless --apply is passed.
    PrepareDowngrade {
        /// Record stamped expired holds in the `withdrawn` table (dry run when omitted).
        #[arg(long)]
        apply: bool,
        #[command(flatten)]
        output: Output,
    },
    /// Inspect or reset a forward-skewed `broker_clock.high_water_ms` back to wall time. Dry run unless --apply is passed.
    ResetClock {
        /// Reset `broker_clock.high_water_ms` to the host wall clock (dry run when omitted).
        #[arg(long)]
        apply: bool,
        #[command(flatten)]
        output: Output,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // The service and the worker report what they do. The client commands stay quiet.
    let level = match cli.command {
        Command::Serve { .. } | Command::Worker { .. } => "info",
        _ => "warn",
    };
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("FLEET_LOG").unwrap_or_else(|_| level.into()))
        .with_writer(std::io::stderr)
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Fleet could not start its runtime: {error}.");
            return ExitCode::from(70);
        }
    };
    match runtime.block_on(dispatch(cli)) {
        Ok(code) => ExitCode::from(u8::try_from(code.clamp(0, 255)).unwrap_or(1)),
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(u8::try_from(EXIT_CLIENT_ERROR).unwrap_or(1))
        }
    }
}

async fn dispatch(cli: Cli) -> anyhow::Result<i32> {
    let connection = cli.connection;
    let client = |json: bool| -> anyhow::Result<Client> { Ok(Client::new(connection.api()?, json)) };
    match cli.command {
        Command::Thread => {
            let request: fleet_sched::core::threads::Request = serde_json::from_reader(std::io::stdin().lock())?;
            let reply: serde_json::Value = connection.api()?.post("/threads", &request).await?;
            println!("{reply}");
            Ok(0)
        }
        Command::ThreadStore { config, action } => {
            let cfg = ServiceConfig::load(&config)?;
            let policy = cfg
                .threads
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Thread routing is not configured in {}.", config.display()))?;
            let wall_now = fleet_sched::service::threads_admin::current_wall_ms()?;
            match action {
                ThreadStoreAction::Reconcile {
                    apply,
                    expire,
                    keep_live,
                    output,
                } => {
                    let report = fleet_sched::service::threads_admin::reconcile_store(
                        &cfg.data,
                        policy,
                        &fleet_sched::service::threads_admin::ReconcileOptions {
                            apply,
                            expire: expire.into_iter().collect(),
                            keep_live: keep_live.into_iter().collect(),
                        },
                        wall_now,
                    )?;
                    if output.json {
                        println!("{}", serde_json::to_string_pretty(&report)?);
                    } else {
                        print!(
                            "{}",
                            fleet_sched::service::threads_admin::format_reconcile_report(&report)
                        );
                    }
                    Ok(0)
                }
                ThreadStoreAction::PrepareDowngrade { apply, output } => {
                    let report = fleet_sched::service::threads_admin::prepare_downgrade(&cfg.data, apply)?;
                    if output.json {
                        println!("{}", serde_json::to_string_pretty(&report)?);
                    } else {
                        print!(
                            "{}",
                            fleet_sched::service::threads_admin::format_prepare_downgrade_report(&report)
                        );
                    }
                    Ok(0)
                }
                ThreadStoreAction::ResetClock { apply, output } => {
                    let report = fleet_sched::service::threads_admin::reset_clock(&cfg.data, policy, apply, wall_now)?;
                    if output.json {
                        println!("{}", serde_json::to_string_pretty(&report)?);
                    } else {
                        print!(
                            "{}",
                            fleet_sched::service::threads_admin::format_reset_clock_report(&report)
                        );
                    }
                    Ok(0)
                }
            }
        }
        Command::Serve { config } => {
            let config = ServiceConfig::load(&config)?;
            fleet_sched::service::serve(config).await?;
            Ok(0)
        }
        Command::Worker { machine, data } => {
            let machine = match machine {
                Some(machine) => machine,
                None => short_host_name()?,
            };
            let data = match data {
                Some(data) => data,
                None => default_worker_data()?,
            };
            fleet_sched::worker::run(WorkerOptions {
                api: connection.api()?,
                machine: MachineId(machine),
                data,
            })
            .await?;
            Ok(0)
        }
        Command::Run { submit, out } => {
            client(submit.output.json)?
                .run(&submit.options(), &artifact_folder(out))
                .await
        }
        Command::Submit(submit) => client(submit.output.json)?.submit(&submit.options()).await,
        Command::Wait { job, timeout } => {
            client(job.output.json)?
                .wait(JobId(job.job), timeout.map(Duration::from_secs))
                .await
        }
        Command::Status(job) => client(job.output.json)?.status(JobId(job.job)).await,
        Command::Logs { job, follow, attempt } => client(false)?.logs(JobId(job), follow, attempt).await,
        Command::Cancel(job) => client(job.output.json)?.cancel(JobId(job.job)).await,
        Command::Explain(job) => client(job.output.json)?.explain(JobId(job.job)).await,
        Command::Capacity(output) => client(output.json)?.capacity().await,
        Command::Jobs { all, output } => client(output.json)?.jobs(all).await,
        Command::Classes(output) => client(output.json)?.classes().await,
        Command::Artifacts { job, out } => {
            client(job.output.json)?
                .artifacts(JobId(job.job), &artifact_folder(out))
                .await
        }
        Command::Retry(job) => client(job.output.json)?.retry(JobId(job.job)).await,
        Command::Resolve { job, ran, .. } => client(job.output.json)?.resolve(JobId(job.job), ran).await,
    }
}

/// The host name up to its first dot.
fn short_host_name() -> anyhow::Result<String> {
    let name = sysinfo::System::host_name()
        .ok_or_else(|| anyhow::anyhow!("Fleet could not read the host name. Pass --machine."))?;
    Ok(name.split('.').next().unwrap_or(&name).to_owned())
}

/// `fleet-worker` in `$XDG_DATA_HOME`, or in `~/.local/share` when that is not set.
fn default_worker_data() -> anyhow::Result<PathBuf> {
    let folder = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share")))
        .ok_or_else(|| anyhow::anyhow!("Fleet could not find a data folder. Pass --data."))?;
    Ok(folder.join("fleet-worker"))
}

/// Where artifacts go when `--out` is left out: outside any repository.
fn artifact_folder(out: Option<PathBuf>) -> PathBuf {
    out.unwrap_or_else(|| std::env::temp_dir().join("fleet-artifacts"))
}
