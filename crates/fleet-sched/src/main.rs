//! The `fleet` command: the scheduler service, the worker and the client commands.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use fleet_sched::config::ServiceConfig;
use fleet_sched::core::MachineId;
use fleet_sched::http::{Api, Connection};
use fleet_sched::worker::WorkerOptions;

/// Fleet runs work on the best machine in the fleet.
#[derive(Debug, Parser)]
#[command(name = "fleet", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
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
        #[command(flatten)]
        connection: ConnectionArgs,
    },
}

/// Where the service is.
#[derive(Debug, clap::Args)]
struct ConnectionArgs {
    /// The service's address, such as http://build-01:7480.
    #[arg(long, global = true)]
    server: Option<String>,
    /// A file that holds the service's bearer token.
    #[arg(long, global = true)]
    token_file: Option<PathBuf>,
}

impl ConnectionArgs {
    fn api(self) -> anyhow::Result<Api> {
        Ok(Connection::resolve(self.server, self.token_file)?.api())
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("FLEET_LOG").unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Fleet could not start its runtime: {error}.");
            return ExitCode::from(70);
        }
    };
    let result = runtime.block_on(async {
        match cli.command {
            Command::Serve { config } => {
                let config = ServiceConfig::load(&config)?;
                fleet_sched::service::serve(config).await
            }
            Command::Worker {
                machine,
                data,
                connection,
            } => {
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
                .await
            }
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::from(70)
        }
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
