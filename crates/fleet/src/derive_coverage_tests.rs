//! Coverage: the machines and runners the view shows equal the lab's set. Each runner shows once,
//! under the machine whose `host-<id>` label it carries, whichever watched account it belongs to.

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::{Fixture, ago, gh, peer};
use crate::model::*;

/// A lab shaped like the real one: a Mac and a LAN box with fleet runners, and two Proxmox VMs
/// watched only for SSH health whose runners were registered by hand. `vm-ci` has no labels in
/// the inventory. `vm-chapel`'s runner belongs to a second account the app watches.
const LAB_INVENTORY: &str = r#"
repositories = ["acme/web", "chapel/media"]

[organization]
name = "acme"
url = "https://github.com/acme"
runner_group = "trusted"

[[hosts]]
id = "mini"
platform = "darwin-arm64"
ssh = "builder@mini.example.ts.net"
ssh_transport = "tailscale"
root = "~/gh-runners/acme"
service_mode = "launchagent"
labels = ["fleet", "macos-build", "host-mini"]
runners = [{ name = "mini-01", directory = "runner-01" }]

[[hosts]]
id = "lan-box"
platform = "linux-x64"
ssh = "builder@192.168.1.20"
tailnet = "lan-box.example.ts.net"
root = "~/gh-runners/acme"
service_mode = "systemd"
labels = ["fleet", "linux-build", "host-lan-box"]
runners = [{ name = "lan-box-01", directory = "runner-01" }]

[[hosts]]
id = "vm-ci"
platform = "linux-x64"
ssh = "ci@192.168.1.124"
root = "~/gh-runners/acme"
service_mode = "systemd"

[[hosts]]
id = "vm-chapel"
platform = "linux-x64"
ssh = "ci@192.168.1.125"
root = "~/gh-runners/acme"
service_mode = "systemd"
labels = ["host-vm-chapel"]
"#;

/// Adds a second watched account and its runners.
fn second_account(f: &mut Fixture, login: &str, runners: Vec<GhRunner>) {
    let mut org = f.config.orgs[0].clone();
    org.login = login.into();
    f.config.orgs.push(org);
    f.obs
        .github
        .entry(login.to_lowercase())
        .or_default()
        .set_runners(Ok(Timed::new(ago(10), runners)));
}

/// Each machine by name with its runners' names, then the runners linked to no machine.
fn shown(view: &FleetView) -> (BTreeMap<String, Vec<String>>, Vec<String>) {
    let machines = view
        .machines
        .iter()
        .map(|m| {
            (
                m.display_name.clone(),
                m.runners.iter().map(|r| r.name.clone()).collect(),
            )
        })
        .collect();
    let unlinked = view.unmatched_runners.iter().map(|r| r.name.clone()).collect();
    (machines, unlinked)
}

#[test]
fn the_lab_fixture_shows_every_machine_with_its_runners() {
    let mut f = Fixture::new();
    f.plan.inventory = Some(Ok(crate::desired::inventory::parse_inventory(
        LAB_INVENTORY,
        &Default::default(),
    )
    .unwrap()));
    f.obs.tailscale.last_good_mut().unwrap().value.peers.extend([
        TailnetPeer {
            dns_name: Some("mini.example.ts.net".into()),
            ..peer("nMini", "mini", "macOS", true)
        },
        TailnetPeer {
            dns_name: Some("lan-box.example.ts.net".into()),
            ..peer("nLan", "lan-box", "linux", true)
        },
    ]);
    f.gh_runners(
        ago(10),
        vec![
            gh(
                1,
                "mini-01",
                "online",
                false,
                &["self-hosted", "fleet", "macos-build", "host-mini"],
            ),
            gh(
                2,
                "lan-box-01",
                "online",
                false,
                &["self-hosted", "fleet", "linux-build", "host-lan-box"],
            ),
            gh(
                3,
                "vm-ci-hand",
                "online",
                false,
                &["self-hosted", "Linux", "host-vm-ci"],
            ),
            gh(4, "cloud-x", "online", false, &["self-hosted"]),
        ],
    );
    second_account(
        &mut f,
        "Chapel",
        vec![GhRunner {
            repository: Some("chapel/media".into()),
            ..gh(
                1,
                "chapel-media",
                "online",
                false,
                &["self-hosted", "Linux", "host-vm-chapel"],
            )
        }],
    );

    let expected = (
        BTreeMap::from([
            ("lan-box".to_string(), vec!["lan-box-01".to_string()]),
            ("mini".to_string(), vec!["mini-01".to_string()]),
            ("vm-chapel".to_string(), vec!["chapel-media".to_string()]),
            ("vm-ci".to_string(), vec!["vm-ci-hand".to_string()]),
        ]),
        vec!["cloud-x".to_string()],
    );
    assert_eq!(shown(&f.view()), expected);
}

/// The `host-*` alias a host lists besides its own `host-<id>`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Alias {
    None,
    /// `host-old<n>`, which no host is named for, so hosts can share one.
    Shared(u8),
    /// Another host's `host-<id>`.
    Other(usize),
}

#[derive(Debug, Clone)]
struct LabHost {
    /// The inventory lists `host-<id>` among the host's labels. A host needs no labels without runners.
    lists_own_label: bool,
    alias: Alias,
    /// The host's `host-*` labels are written in capitals.
    capitals: bool,
    /// The host declares the runner `d<index>`.
    declares: bool,
}

/// A label a GitHub runner carries.
#[derive(Debug, Clone, Copy)]
enum Label {
    Host(usize),
    Shared(u8),
}

#[derive(Debug, Clone, Copy)]
enum Name {
    Fresh,
    /// The name host `n` declares, `d<n>`.
    Declared(usize),
    /// A runner-up runner in the place `ci-linux-1`, which the coordinator reports.
    Pool,
    /// A runner-up runner in `ci-linux-9`, a place the coordinator doesn't report.
    OtherPool,
}

#[derive(Debug, Clone)]
struct LabRunner {
    second_account: bool,
    name: Name,
    labels: Vec<Label>,
    capitals: bool,
}

/// The lab around the hosts and runners.
#[derive(Debug, Clone)]
struct Lab {
    hosts: Vec<LabHost>,
    /// An extra host whose ID differs from `h<n>` only by case, `H<n>`.
    twin: Option<usize>,
    /// The coordinator has been read, so the pools show their places.
    coordinator: bool,
    runners: Vec<LabRunner>,
}

/// Where the rule puts a runner.
#[derive(Debug, Clone, PartialEq)]
enum Place {
    Machine(usize),
    Pool,
    Unlinked,
}

fn lab() -> impl Strategy<Value = Lab> {
    (1usize..5).prop_flat_map(|hosts| {
        let alias = prop_oneof![
            2 => Just(Alias::None),
            1 => (0u8..2).prop_map(Alias::Shared),
            1 => (0..hosts).prop_map(Alias::Other),
        ];
        let host = (any::<bool>(), alias, any::<bool>(), any::<bool>()).prop_map(
            |(lists_own_label, alias, capitals, declares)| LabHost {
                lists_own_label,
                alias,
                capitals,
                declares,
            },
        );
        let name = prop_oneof![
            3 => Just(Name::Fresh),
            1 => (0..hosts).prop_map(Name::Declared),
            1 => Just(Name::Pool),
            1 => Just(Name::OtherPool),
        ];
        let label = prop_oneof![
            3 => (0..hosts).prop_map(Label::Host),
            1 => (0u8..2).prop_map(Label::Shared),
        ];
        let runner = (
            any::<bool>(),
            name,
            proptest::collection::vec(label, 0..3),
            any::<bool>(),
        )
            .prop_map(|(second_account, name, labels, capitals)| LabRunner {
                second_account,
                name,
                labels,
                capitals,
            });
        (
            proptest::collection::vec(host, hosts),
            proptest::option::weighted(0.2, 0..hosts),
            any::<bool>(),
            proptest::collection::vec(runner, 0..8),
        )
            .prop_map(|(hosts, twin, coordinator, runners)| Lab {
                hosts,
                twin,
                coordinator,
                runners,
            })
    })
}

/// The rule, stated once:
/// - A pool runner stays with its pool: under its place when the coordinator reports it, otherwise
///   linked to nothing.
/// - Of the inventory organization's runners named like a declared runner, the one the name lookup
///   finds (the last listed) stays with the declaring host.
/// - Otherwise a runner sits on the one host its labels name, or on none. A label two hosts claim
///   (an ID and its case twin, an alias both list, or an ID another host lists) names neither.
fn expected_place(lab: &Lab, index: usize) -> Place {
    let runner = &lab.runners[index];
    match runner.name {
        Name::Pool if lab.coordinator => return Place::Pool,
        Name::Pool | Name::OtherPool => return Place::Unlinked,
        Name::Declared(h) if claimed_by_declared(lab, index) => return Place::Machine(h),
        _ => {}
    }
    let mut named: Vec<usize> = runner
        .labels
        .iter()
        .filter_map(|label| match *label {
            Label::Host(h) => {
                let listed_elsewhere = (0..lab.hosts.len()).any(|i| i != h && lab.hosts[i].alias == Alias::Other(h));
                (lab.twin != Some(h) && !listed_elsewhere).then_some(h)
            }
            Label::Shared(n) => {
                let listers: Vec<usize> = (0..lab.hosts.len())
                    .filter(|&h| lab.hosts[h].alias == Alias::Shared(n))
                    .collect();
                (listers.len() == 1).then(|| listers[0])
            }
        })
        .collect();
    named.sort_unstable();
    named.dedup();
    match named[..] {
        [h] => Place::Machine(h),
        _ => Place::Unlinked,
    }
}

/// Whether runner `index` is the one a declared name finds: the last runner of the inventory's
/// organization with the name a host declares.
fn claimed_by_declared(lab: &Lab, index: usize) -> bool {
    let runner = &lab.runners[index];
    let Name::Declared(h) = runner.name else { return false };
    !runner.second_account
        && lab.hosts[h].declares
        && !lab.runners[index + 1..]
            .iter()
            .any(|r| !r.second_account && matches!(r.name, Name::Declared(d) if d == h))
}

fn written(label: String, capitals: bool) -> String {
    if capitals { label.to_uppercase() } else { label }
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Every inventory host is a machine, and every runner shows exactly once, where
    /// [`expected_place`] puts it. A runner linked by label never shows the service state or plan
    /// the last check read for a declared runner of the same name.
    #[test]
    fn each_runner_shows_once_where_its_name_or_host_label_puts_it(lab in lab()) {
        let Lab { hosts, twin, coordinator, runners } = &lab;
        let name = |i: usize, r: &LabRunner| match r.name {
            Name::Fresh => format!("r{i}"),
            Name::Declared(h) => format!("d{h}"),
            Name::Pool => format!("runner-up-ci-linux-1-{i}"),
            Name::OtherPool => format!("runner-up-ci-linux-9-{i}"),
        };
        let key = |i: usize, r: &LabRunner| format!("gh:{}:{}", if r.second_account { "chapel" } else { "acme" }, i + 1);
        let mut entries: Vec<String> = hosts
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let mut labels: Vec<String> = Vec::new();
                if h.declares {
                    labels.extend(["fleet".to_string(), "linux-build".to_string()]);
                }
                if h.lists_own_label {
                    labels.push(written(format!("host-h{i}"), h.capitals));
                }
                match h.alias {
                    Alias::None => {}
                    Alias::Shared(n) => labels.push(written(format!("host-old{n}"), h.capitals)),
                    Alias::Other(j) => labels.push(written(format!("host-h{j}"), h.capitals)),
                }
                let labels: Vec<String> = labels.iter().map(|l| format!("\"{l}\"")).collect();
                let runners = if h.declares {
                    format!("runners = [{{ name = \"d{i}\", directory = \"runner-01\" }}]\n")
                } else {
                    String::new()
                };
                format!(
                    "[[hosts]]\nid = \"h{i}\"\nplatform = \"linux-x64\"\nssh = \"ci@192.168.1.{i}\"\n\
                     root = \"~/gh-runners/acme\"\nservice_mode = \"systemd\"\nlabels = [{}]\n{runners}",
                    labels.join(", ")
                )
            })
            .collect();
        if let Some(t) = twin {
            entries.push(format!(
                "[[hosts]]\nid = \"H{t}\"\nplatform = \"linux-x64\"\nssh = \"ci@192.168.1.100\"\n\
                 root = \"~/gh-runners/acme\"\nservice_mode = \"systemd\"\n"
            ));
        }
        let text = format!(
            "[organization]\nname = \"acme\"\nurl = \"https://github.com/acme\"\nrunner_group = \"trusted\"\n\n{}",
            entries.join("\n")
        );
        let mut f = Fixture::new();
        f.plan.inventory = Some(Ok(crate::desired::inventory::parse_inventory(&text, &Default::default()).unwrap()));
        // A last check that read the inventory's organization, so declared runners have status rows.
        f.plan.snapshot = Some(crate::desired::model::FleetSnapshot::default());
        f.plan.checked_at = Some(ago(30));
        super::pools::coordinator_read(&mut f, *coordinator);
        let github = |second: bool| -> Vec<GhRunner> {
            runners
                .iter()
                .enumerate()
                .filter(|(_, r)| r.second_account == second)
                .map(|(i, r)| {
                    let labels: Vec<String> = r
                        .labels
                        .iter()
                        .map(|l| match *l {
                            Label::Host(h) => written(format!("host-h{h}"), r.capitals),
                            Label::Shared(n) => written(format!("host-old{n}"), r.capitals),
                        })
                        .collect();
                    let labels: Vec<&str> = ["self-hosted"].into_iter().chain(labels.iter().map(String::as_str)).collect();
                    gh(u64::try_from(i).unwrap() + 1, &name(i, r), "online", false, &labels)
                })
                .collect()
        };
        f.gh_runners(ago(10), github(false));
        second_account(&mut f, "Chapel", github(true));
        let view = f.view();

        // Each machine by name with its runners' keys. A declared runner GitHub doesn't list shows
        // under its inventory key.
        let mut expected_machines: BTreeMap<String, Vec<String>> = (0..hosts.len())
            .map(|h| {
                let declared = hosts[h].declares.then(|| {
                    (0..runners.len())
                        .find(|&i| claimed_by_declared(&lab, i) && matches!(runners[i].name, Name::Declared(d) if d == h))
                        .map_or_else(|| format!("inv:h{h}:d{h}"), |i| key(i, &runners[i]))
                });
                (format!("h{h}"), declared.into_iter().collect())
            })
            .collect();
        if let Some(t) = twin {
            expected_machines.insert(format!("H{t}"), Vec::new());
        }
        let (mut expected_unlinked, mut expected_pool) = (Vec::new(), Vec::new());
        for (i, runner) in runners.iter().enumerate() {
            if claimed_by_declared(&lab, i) {
                continue;
            }
            match expected_place(&lab, i) {
                Place::Machine(h) => expected_machines.get_mut(&format!("h{h}")).unwrap().push(key(i, runner)),
                Place::Pool => expected_pool.push(key(i, runner)),
                Place::Unlinked => expected_unlinked.push(key(i, runner)),
            }
        }
        let expected_machines: BTreeMap<String, Vec<String>> =
            expected_machines.into_iter().map(|(k, v)| (k, sorted(v))).collect();
        let machines: BTreeMap<String, Vec<String>> = view
            .machines
            .iter()
            .map(|m| (m.display_name.clone(), sorted(m.runners.iter().map(|r| r.key.clone()).collect())))
            .collect();
        prop_assert_eq!(machines, expected_machines);
        prop_assert_eq!(sorted(view.unmatched_runners.iter().map(|r| r.key.clone()).collect()), sorted(expected_unlinked));
        prop_assert_eq!(sorted(view.pool_runners.iter().map(|r| r.key.clone()).collect()), sorted(expected_pool));
        // The last check has rows only for declared runners, so a runner linked by label never
        // shows one, even when it shares a declared runner's name.
        for runner in view.machines.iter().flat_map(|m| &m.runners) {
            let desired = runner.desired.as_ref().unwrap();
            if matches!(desired.role, crate::fleet_plan::DesiredRunnerRole::Undeclared) {
                prop_assert!(desired.status.is_none() && desired.plan.is_empty(), "{} shows a declared runner's check", runner.key);
            }
        }
    }
}

/// A lab where SSH reaches machines by LAN addresses: an alias that resolves to a LAN IP for a
/// machine that reported its tailnet node, and a pool VM reached through a jump host whose read
/// failed. The tailnet lists the first machine's node, a device offline for months, one offline
/// for two days, and a new one.
const LAN_INVENTORY: &str = r#"
[organization]
name = "acme"
url = "https://github.com/acme"
runner_group = "trusted"

[[hosts]]
id = "mini"
platform = "darwin-arm64"
ssh = "fleet-mini"
root = "~/gh-runners/acme"
service_mode = "launchagent"

[[hosts]]
id = "vm-pool"
platform = "linux-x64"
ssh = "fleet-vm-pool"
root = "~/gh-runners/acme"
service_mode = "systemd"
"#;

fn lan_lab() -> Fixture {
    let mut f = Fixture::new();
    let inventory = crate::desired::inventory::parse_inventory(LAN_INVENTORY, &Default::default()).unwrap();
    f.plan.ssh_hosts = BTreeMap::from([
        ("fleet-mini".to_string(), "10.0.0.100".to_string()),
        ("fleet-vm-pool".to_string(), "10.0.0.226".to_string()),
    ]);
    let tailnet = &mut f.obs.tailscale.last_good_mut().unwrap().value;
    let device = |id: &str, name: &str, online: bool, last_seen_days: i64| TailnetPeer {
        dns_name: Some(format!("{name}.example.ts.net")),
        ips: vec![format!("100.64.2.{}", name.len())],
        last_seen: (!online).then(|| ago(last_seen_days * 86_400)),
        ..peer(id, name, "linux", online)
    };
    tailnet.peers.extend([
        device("nMini", "mini-box", true, 0),
        device("nGhost", "old-builder", false, 120),
        device("nAway", "travel-laptop", false, 2),
        device("nNew", "new-box", true, 0),
    ]);
    let mini = &inventory.hosts[0];
    let facts = "RFM\tos\tmacos\nRFM_END\nRFM\tdiag:tailscale_cli\t/usr/local/bin/tailscale\n\
                 RFM\tdiag:tailscale_node_id\tnMini\nRFM\tdiag:complete\t1\nRFM_RUNNERS\n";
    f.obs.machines.insert(
        inventory_machine_key(&mini.id),
        MachineObservation {
            target: mini.clone(),
            report: Polled::read(Timed::new(
                ago(5),
                crate::machine::parse_inspection(mini, facts).unwrap(),
            )),
        },
    );
    let vm = &inventory.hosts[1];
    let mut failed = Polled::default();
    failed.record(Err(Timed::new(ago(5), "Permission denied (publickey).".to_string())));
    f.obs.machines.insert(
        inventory_machine_key(&vm.id),
        MachineObservation {
            target: vm.clone(),
            report: failed,
        },
    );
    f.plan.inventory = Some(Ok(inventory));
    f
}

#[test]
fn lan_alias_hosts_match_their_tailnet_node_and_add_machine_offers_only_new_recent_devices() {
    let view = lan_lab().view();
    let tailnet: BTreeMap<&str, (&MachineTailnetStatus, Option<&str>)> = view
        .machines
        .iter()
        .map(|m| {
            let node = m.tailnet.as_ref().map(|p| p.node_id.as_str());
            (m.display_name.as_str(), (&m.tailnet_status, node))
        })
        .collect();
    assert_eq!(
        tailnet,
        BTreeMap::from([
            (
                "mini",
                (
                    &MachineTailnetStatus::Peer {
                        ssh_over_tailnet: false,
                        stale: false
                    },
                    Some("nMini")
                )
            ),
            ("vm-pool", (&MachineTailnetStatus::NotFound, None)),
        ])
    );
    let offered: Vec<&str> = view.tailnet_devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(offered, ["new-box", "travel-laptop"]);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Add machine offers a device no host claims unless it is offline and was last seen longer
    /// ago than the app keeps history ([`crate::monitoring::EVENT_RETENTION`]). A device whose
    /// last-seen time Tailscale doesn't give stays offered.
    #[test]
    fn add_machine_hides_only_devices_offline_past_the_history_window(
        devices in proptest::collection::vec((any::<bool>(), proptest::option::of(0i64..400)), 1..6)
    ) {
        let mut f = Fixture::new();
        f.plan.inventory = Some(Ok(crate::desired::inventory::parse_inventory(LAN_INVENTORY, &Default::default()).unwrap()));
        let tailnet = &mut f.obs.tailscale.last_good_mut().unwrap().value;
        tailnet.peers.extend(devices.iter().enumerate().map(|(i, (online, days))| TailnetPeer {
            dns_name: Some(format!("d{i}.example.ts.net")),
            ips: vec![format!("100.64.3.{i}")],
            last_seen: days.map(|d| ago(d * 86_400)),
            ..peer(&format!("nD{i}"), &format!("d{i}"), "linux", *online)
        }));
        let window = crate::monitoring::EVENT_RETENTION.num_days();
        let expected: Vec<String> = devices
            .iter()
            .enumerate()
            .filter(|(_, (online, days))| *online || days.is_none_or(|d| d <= window))
            .map(|(i, _)| format!("d{i}"))
            .collect();
        let offered: Vec<String> = f.view().tailnet_devices.iter().map(|d| d.name.clone()).collect();
        prop_assert_eq!(offered, expected);
    }

    /// Each inventory host shows once with its kind, and the summary counts each kind exactly:
    /// the per-kind counts add up to the host total.
    #[test]
    fn the_summary_counts_hosts_by_kind(
        kinds in proptest::collection::vec(
            proptest::option::of(proptest::sample::select(crate::desired::model::HostKind::ALL.to_vec())),
            1..12,
        )
    ) {
        let hosts: String = kinds
            .iter()
            .enumerate()
            .map(|(i, kind)| {
                let line = kind.map(|k| format!("kind = \"{k}\"\n")).unwrap_or_default();
                format!(
                    "\n[[hosts]]\nid = \"h{i}\"\nplatform = \"linux-x64\"\nssh = \"h{i}\"\n\
                     root = \"~/gh-runners/acme\"\nservice_mode = \"systemd\"\n{line}"
                )
            })
            .collect();
        let text = format!("[organization]\nname = \"acme\"\nurl = \"https://github.com/acme\"\nrunner_group = \"trusted\"\n{hosts}");
        let mut f = Fixture::new();
        f.plan.inventory = Some(Ok(crate::desired::inventory::parse_inventory(&text, &Default::default()).unwrap()));
        let view = f.view();

        let mut shown: Vec<(String, crate::desired::model::HostKind)> =
            view.machines.iter().map(|m| (m.display_name.clone(), m.kind)).collect();
        shown.sort();
        let mut declared: Vec<_> = kinds.iter().enumerate().map(|(i, k)| (format!("h{i}"), k.unwrap_or_default())).collect();
        declared.sort();
        prop_assert_eq!(shown, declared);

        let counts = view.summary.hosts_by_kind;
        let count = |kind| u32::try_from(kinds.iter().filter(|k| k.unwrap_or_default() == kind).count()).unwrap();
        use crate::desired::model::HostKind;
        prop_assert_eq!(
            [counts.machine, counts.node, counts.vps, counts.storage, counts.runner],
            HostKind::ALL.map(count)
        );
        prop_assert_eq!(counts.machine + counts.node + counts.vps + counts.storage + counts.runner, view.summary.machines);
    }
}

/// A coordinator Mac and a pool VM. runner-up's config names the VM's places by an SSH target
/// that the inventory's alias for the VM resolves to, and runs its tart places on the coordinator.
const POOL_INVENTORY: &str = r#"
[organization]
name = "acme"
url = "https://github.com/acme"
runner_group = "trusted"

[runner_up]
host = "coordinator"
config = "~/.config/runner-up/config.json"

[[hosts]]
id = "coordinator"
platform = "darwin-arm64"
ssh = "fleet-coordinator"
root = "~/gh-runners/acme"
service_mode = "launchagent"

[[hosts]]
id = "vm-a"
platform = "linux-x64"
ssh = "fleet-vm-a"
root = "~/gh-runners/acme"
service_mode = "systemd"

[[hosts]]
id = "nas"
platform = "linux-x64"
ssh = "admin@10.0.0.173"
root = "~/gh-runners/acme"
service_mode = "systemd"
"#;

#[test]
fn each_pool_place_links_to_the_machine_it_runs_on() {
    let mut f = Fixture::new();
    f.plan.inventory = Some(Ok(crate::desired::inventory::parse_inventory(
        POOL_INVENTORY,
        &Default::default(),
    )
    .unwrap()));
    f.plan.ssh_hosts = BTreeMap::from([
        ("fleet-coordinator".to_string(), "10.0.0.139".to_string()),
        // The fixture config reaches the pool VM as ci@192.0.2.10.
        ("fleet-vm-a".to_string(), "192.0.2.10".to_string()),
    ]);
    super::pools::coordinator_read(&mut f, true);
    let view = f.view();
    let machine_of = |id: &str| {
        view.machines
            .iter()
            .find(|m| m.display_name == id)
            .map(|m| m.id.clone())
    };
    let places = serde_json::to_value(&view.pools.as_ref().unwrap().places).unwrap();
    let linked: BTreeMap<String, Option<String>> = places
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let machine = p["machineId"].as_str().map(str::to_string);
            (p["id"].as_str().unwrap().to_string(), machine)
        })
        .collect();
    let vm = machine_of("vm-a");
    let coordinator = machine_of("coordinator");
    assert_eq!(
        linked,
        BTreeMap::from([
            ("ci-kvm-1".to_string(), vm.clone()),
            ("ci-linux-1".to_string(), vm.clone()),
            ("ci-linux-2".to_string(), vm),
            ("mac-1".to_string(), coordinator.clone()),
            ("mac-2".to_string(), coordinator),
        ])
    );
    // Which machine a place runs on is current state: after a failed coordinator read, no place
    // keeps a link from the read before.
    f.obs
        .pools
        .as_mut()
        .unwrap()
        .report
        .record(Err(Timed::new(ago(1), "SSH connection timed out.".to_string())));
    let stale = f.view();
    assert!(
        stale
            .pools
            .as_ref()
            .unwrap()
            .places
            .iter()
            .all(|p| { serde_json::to_value(p).unwrap()["machineId"].is_null() })
    );
    // A host watched only for SSH health, with no runners, is still one machine.
    let nas = view.machines.iter().find(|m| m.display_name == "nas").unwrap();
    assert!(nas.runners.is_empty());
}
