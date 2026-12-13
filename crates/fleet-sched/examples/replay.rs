//! Run with machines.toml and trace.json. Redirect stdout for JSON and stderr for the table.
use std::{env, fs, io};

use fleet_sched::sim::replay;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [machines, trace] = args.as_slice() else {
        return Err("Usage: replay <machines.toml> <trace.json>".into());
    };
    let setup = toml::from_str(&fs::read_to_string(machines)?)?;
    let trace = serde_json::from_slice(&fs::read(trace)?)?;
    let result = replay(&setup, &trace)?;
    eprintln!("{}", result.model);
    for (name, report) in [("as-happened", &result.as_happened), ("fleet", &result.fleet)] {
        eprintln!(
            "\n{name}  {} jobs  {} window  last finish {} ms  {:.2} jobs/hour  {} moved",
            report.jobs.len(),
            report.elapsed,
            report.last_finish.0,
            report.jobs_per_hour,
            report.moved
        );
        eprintln!(
            "{:20} {:10} {:>10} {:>10} {:>10} {:>12}",
            "Machine", "Resource", "Capacity", "Peak", "Mean", "Over (min)"
        );
        for (id, machine) in &report.machines {
            for (unit, stats) in [("mCPU", &machine.cpu), ("MiB", &machine.memory)] {
                eprintln!(
                    "{:20} {unit:10} {:10} {:10} {:10.1} {:12.3}",
                    id.0, stats.capacity, stats.peak, stats.mean, stats.over_minutes
                );
            }
        }
        eprintln!("{:20} {:>12} {:>12} {:>12}", "Time (ms)", "Median", "P95", "Longest");
        for (label, t) in [("Queue", &report.wait), ("Arrival to finish", &report.completion)] {
            eprintln!("{label:20} {:12.1} {:12} {:12}", t.median, t.p95.0, t.longest.0);
        }
        for job in report.jobs.iter().filter(|job| job.machine != job.origin) {
            eprintln!("{}  {} -> {}", job.id, job.origin, job.machine);
        }
    }
    serde_json::to_writer_pretty(io::stdout().lock(), &result)?;
    Ok(())
}
