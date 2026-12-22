//! Approved T3 projects from a terminal: `plan` reads every machine, `apply` runs the steps `plan`
//! shows and reads again. Both print JSON. `apply` needs `--machine` or `--repository`, so no one
//! prepares the whole file by accident.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use fleet::broker::view::FleetBoard;
use fleet::broker::{self, BrokerSetting, TokenReader};
use fleet::desired::process::SubprocessRunner;
use fleet::desired::remote::{Programs, RemoteClient};
use fleet::projects::{Approved, Fleet, Readiness, Repository, assess_all};

const USAGE: &str =
    "use: projects plan|apply [--file PATH] [--machine ID] [--repository github.com/owner/name] [--commit SHA]";

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(ok) => ExitCode::from(u8::from(!ok)),
        Err(error) => {
            eprintln!("projects: error: {error}");
            ExitCode::from(2)
        }
    }
}

async fn run() -> Result<bool, String> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or(USAGE)?;
    let (mut file, mut machine, mut repository, mut commit) = (None, None, None, None);
    while let Some(flag) = args.next() {
        let slot = match flag.as_str() {
            "--file" => &mut file,
            "--machine" => &mut machine,
            "--repository" => &mut repository,
            "--commit" => &mut commit,
            _ => return Err(USAGE.into()),
        };
        *slot = Some(args.next().ok_or(USAGE)?);
    }
    let file = file.map_or_else(
        || PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../inventory/projects.toml")),
        PathBuf::from,
    );
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut approved = Approved::parse(&text)?;
    if let Some(id) = &machine {
        approved.machines.retain(|m| m.id == *id);
        for project in &mut approved.projects {
            project.checkouts.retain(|m, _| m == id);
        }
    }
    let repository = repository.map(Repository::try_from).transpose()?;
    if let Some(repository) = &repository {
        approved.projects.retain(|p| p.repository == *repository);
        let named: Vec<_> = approved
            .projects
            .iter()
            .flat_map(|p| p.checkouts.keys().cloned())
            .collect();
        approved.machines.retain(|m| named.contains(&m.id));
    }
    if approved.machines.is_empty() || approved.projects.is_empty() {
        return Err("nothing approved matches.".into());
    }
    let commits = match (commit, &repository) {
        (None, _) => BTreeMap::new(),
        (Some(sha), Some(repository)) if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) => {
            BTreeMap::from([(repository.clone(), sha)])
        }
        (Some(_), _) => return Err("--commit takes a full commit ID and needs --repository.".into()),
    };

    let broker = approved.broker.as_ref().ok_or("the file has no [broker].")?;
    let setting = BrokerSetting::parse(&broker.address, &broker.token_file)?;
    let runner = Arc::new(SubprocessRunner);
    let remote = RemoteClient::new(runner.clone(), Duration::from_secs(20), Programs::installed());
    let local = RemoteClient::local(runner, Duration::from_secs(20));
    let fleet = Fleet {
        remote: &remote,
        local: &local,
    };
    let read = async || -> Vec<Readiness> {
        let board = read_board(setting.clone()).await;
        let facts = fleet.read(&approved, &commits);
        assess_all(&approved, &facts, board.as_ref().map_err(String::as_str))
    };
    match command.as_str() {
        "plan" => {
            let rows = read().await;
            print(&rows);
            Ok(rows.iter().all(|r| r.ready))
        }
        "apply" if machine.is_none() && repository.is_none() => Err("apply needs --machine or --repository.".into()),
        "apply" => {
            let outcomes = fleet.set_up(&approved, &read().await);
            let rows = read().await;
            print(&serde_json::json!({"outcomes": outcomes, "after": rows}));
            Ok(outcomes.iter().all(|o| o.error.is_none()) && rows.iter().all(|r| r.steps.is_empty() && !r.blocked))
        }
        _ => Err(USAGE.into()),
    }
}

async fn read_board(setting: Option<BrokerSetting>) -> Result<FleetBoard, String> {
    let setting = setting.ok_or("no address is set.")?;
    let reading = Arc::new(AtomicBool::new(false));
    let http = broker::client()?;
    broker::read_board(&http, &TokenReader::default(), &setting, &reading, || true)
        .await
        .map_err(|e| e.to_string())?
        .map(|board| FleetBoard::from(&board))
        .ok_or_else(|| "the read was dropped.".into())
}

fn print(value: &impl serde::Serialize) {
    println!("{}", serde_json::to_string_pretty(value).expect("json"));
}
