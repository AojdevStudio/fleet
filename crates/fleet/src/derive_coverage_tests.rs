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
