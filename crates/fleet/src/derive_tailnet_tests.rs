//! Which tailnet node each inventory host is when SSH reaches it over the LAN.

use proptest::prelude::*;

use super::{Fixture, ago, peer};
use crate::machine::parse_inspection;
use crate::model::*;

const ORGANIZATION: &str =
    "[organization]\nname = \"acme\"\nurl = \"https://github.com/acme\"\nrunner_group = \"trusted\"\n";

/// Tailscale keeps each hostname a machine reports, so peers can share one or differ by a suffix.
const HOSTNAMES: [&str; 4] = ["box", "box (4)", "box-rex", "box"];

/// A node a host can name: one of the peers, this Mac, or a node the tailnet doesn't list.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Node {
    Peer(usize),
    ThisMac,
    Missing,
}

impl Node {
    fn id(self) -> String {
        match self {
            Node::Peer(i) => format!("nPeer{i}"),
            Node::ThisMac => "nSelf".into(),
            Node::Missing => "nMissing".into(),
        }
    }
}

fn node(peers: usize) -> impl Strategy<Value = Node> {
    prop_oneof![
        4 => (0..peers).prop_map(Node::Peer),
        1 => Just(Node::ThisMac),
        1 => Just(Node::Missing),
    ]
}

/// A host on a LAN address that reported `reported` in its last read, maybe with a `tailnet` value.
#[derive(Debug, Clone)]
struct LanHost {
    reported: Node,
    explicit: Option<Node>,
}

impl LanHost {
    /// The inventory's `tailnet` value decides when set. Otherwise the reported node does.
    fn node(&self) -> Node {
        self.explicit.unwrap_or(self.reported)
    }
}

fn fixture(peer_count: usize, hosts: &[LanHost]) -> Fixture {
    let entries: Vec<String> = hosts
        .iter()
        .enumerate()
        .map(|(i, h)| {
            // Peers are named by MagicDNS name, this Mac and missing nodes by node ID.
            let explicit = h.explicit.map_or_else(String::new, |n| match n {
                Node::Peer(p) => format!("tailnet = \"node{p}.example.ts.net\"\n"),
                other => format!("tailnet = \"{}\"\n", other.id()),
            });
            format!(
                "[[hosts]]\nid = \"h{i}\"\nplatform = \"linux-x64\"\nssh = \"10.0.0.{i}\"\n{explicit}\
                 root = \"~/gh-runners/acme\"\nservice_mode = \"systemd\"\nlabels = [\"fleet\", \"linux-build\"]\n"
            )
        })
        .collect();
    let text = format!("{ORGANIZATION}\n{}", entries.join("\n"));
    let inventory = crate::desired::inventory::parse_inventory(&text, &Default::default()).unwrap();
    let mut f = Fixture::new();
    f.obs
        .tailscale
        .last_good_mut()
        .unwrap()
        .value
        .peers
        .extend((0..peer_count).map(|i| TailnetPeer {
            dns_name: Some(format!("node{i}.example.ts.net")),
            ips: vec![format!("100.64.1.{i}")],
            ..peer(&Node::Peer(i).id(), HOSTNAMES[i % HOSTNAMES.len()], "linux", true)
        }));
    for (host, lan) in inventory.hosts.iter().zip(hosts) {
        let facts = format!(
            "RFM\tos\tlinux\nRFM_END\nRFM\tdiag:tailscale_cli\t/usr/bin/tailscale\n\
             RFM\tdiag:tailscale_node_id\t{}\nRFM\tdiag:complete\t1\nRFM_RUNNERS\n",
            lan.reported.id()
        );
        f.obs.machines.insert(
            inventory_machine_key(&host.id),
            MachineObservation {
                target: host.clone(),
                report: Polled::read(Timed::new(ago(5), parse_inspection(host, &facts).unwrap())),
            },
        );
    }
    f.plan.inventory = Some(Ok(inventory));
    f
}

fn lan_hosts() -> impl Strategy<Value = (usize, Vec<LanHost>)> {
    (1usize..6).prop_flat_map(|peers| {
        let host = (node(peers), proptest::option::weighted(0.3, node(peers)))
            .prop_map(|(reported, explicit)| LanHost { reported, explicit });
        (Just(peers), proptest::collection::vec(host, 1..6))
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Each host gets the node it names, two hosts naming one node conflict, and Add machine offers
    /// exactly the peers no host names.
    #[test]
    fn lan_hosts_match_the_node_they_name_and_add_machine_never_repeats_one((peers, hosts) in lan_hosts()) {
        let view = fixture(peers, &hosts).view();
        let display_sharing = |node: Node| hosts.iter().filter(|h| h.node() == node).count();
        // A host claims its resolved display node (when known in the tailnet) and ALWAYS claims
        // the node ID it reported for itself (even `Node::Missing`, which is absent from `peers`).
        let claimed = |h: &LanHost| -> Vec<Node> {
            let mut ids = vec![h.reported];
            if h.node() != Node::Missing && h.node() != h.reported {
                ids.push(h.node());
            }
            ids
        };
        let owner_sharing = |node: Node| hosts.iter().filter(|h| claimed(h).contains(&node)).count();
        for (i, host) in hosts.iter().enumerate() {
            let m = view.machines.iter().find(|m| m.display_name == format!("h{i}")).unwrap();
            let node = host.node();
            let conflicted = claimed(host).into_iter().any(|n| owner_sharing(n) > 1);
            if conflicted {
                prop_assert!(matches!(m.connection, MachineConnection::Error { .. }), "{m:?}");
                prop_assert_eq!(m.tailnet.as_ref(), None);
                continue;
            }
            match node {
                Node::Peer(p) => {
                    prop_assert_eq!(&m.id, &format!("ts:{}", Node::Peer(p).id()));
                    prop_assert_eq!(
                        m.tailnet_status,
                        MachineTailnetStatus::Peer {
                            ssh_over_tailnet: false,
                            stale: false,
                        }
                    );
                    prop_assert_eq!(m.tailnet.as_ref().map(|t| t.node_id.clone()), Some(Node::Peer(p).id()));
                }
                Node::ThisMac => {
                    prop_assert_eq!(m.tailnet_status, MachineTailnetStatus::ThisMac { online: Some(true) });
                    prop_assert_eq!(&m.id, &format!("inv:h{i}"));
                }
                Node::Missing => {
                    prop_assert_eq!(m.tailnet_status, MachineTailnetStatus::NotFound);
                    prop_assert_eq!(&m.id, &format!("inv:h{i}"));
                }
            }
        }
        let offered: Vec<String> = view.tailnet_devices.iter().map(|d| d.node_id.clone()).collect();
        let mut expected: Vec<(String, String)> = (0..peers)
            .filter(|p| display_sharing(Node::Peer(*p)) == 0)
            .map(|p| (HOSTNAMES[p % HOSTNAMES.len()].to_lowercase(), Node::Peer(p).id()))
            .collect();
        expected.sort();
        prop_assert_eq!(offered, expected.into_iter().map(|(_, id)| id).collect::<Vec<_>>());
    }
}

#[test]
fn a_complete_read_without_tailscale_is_not_on_the_tailnet_and_an_incomplete_one_is_not_found() {
    let mut f = fixture(
        1,
        &[LanHost {
            reported: Node::Missing,
            explicit: None,
        }],
    );
    let host = f.plan.inventory.as_ref().unwrap().as_ref().unwrap().hosts[0].clone();
    for (facts, expected) in [
        (
            "RFM\tdiag:tailscale_cli\t\nRFM\tdiag:complete\t1\n",
            MachineTailnetStatus::NotInstalled,
        ),
        ("RFM\tdiag:tailscale_cli\t\n", MachineTailnetStatus::NotFound),
    ] {
        let report = parse_inspection(&host, &format!("RFM\tos\tlinux\nRFM_END\n{facts}RFM_RUNNERS\n")).unwrap();
        f.obs.machines.get_mut(&inventory_machine_key(&host.id)).unwrap().report =
            Polled::read(Timed::new(ago(5), report));
        let view = f.view();
        assert_eq!(view.machines[0].tailnet_status, expected);
    }
}

#[test]
fn this_mac_by_reported_node_follows_the_current_tailnet_read() {
    let mut f = fixture(
        1,
        &[LanHost {
            reported: Node::ThisMac,
            explicit: None,
        }],
    );
    f.obs
        .tailscale
        .record(Err(Timed::new(ago(1), "Tailscale CLI failed".into())));
    let m = &f.view().machines[0];
    assert_eq!(m.tailnet_status, MachineTailnetStatus::ThisMac { online: None });
}

#[test]
fn lan_ssh_stays_connected_when_its_matched_tailnet_peer_is_offline_or_cached() {
    let mut f = fixture(
        1,
        &[LanHost {
            reported: Node::Peer(0),
            explicit: None,
        }],
    );
    // Tailscale peer goes offline, but LAN SSH read is fresh: machine must remain Connected.
    let mut snapshot = f.obs.tailscale.last_good().unwrap().value.clone();
    snapshot.peers[0].online = false;
    f.obs.tailscale = Polled::read(Timed::new(ago(1), snapshot));
    let m = &f.view().machines[0];
    assert!(matches!(m.connection, MachineConnection::Connected { .. }), "{m:?}");
    assert_eq!(
        m.tailnet_status,
        MachineTailnetStatus::Peer {
            ssh_over_tailnet: false,
            stale: false,
        }
    );

    // Latest tailnet poll fails: cached peer is marked stale and never hides LAN SSH.
    f.obs
        .tailscale
        .record(Err(Timed::new(ago(0), "Tailscale CLI failed".into())));
    let m = &f.view().machines[0];
    assert!(matches!(m.connection, MachineConnection::Connected { .. }), "{m:?}");
    assert_eq!(
        m.tailnet_status,
        MachineTailnetStatus::Peer {
            ssh_over_tailnet: false,
            stale: true,
        }
    );
}

#[test]
fn explicit_tailnet_override_cannot_bypass_ssh_duplicate_machine_guard() {
    let mut f = fixture(
        2,
        &[
            LanHost {
                reported: Node::Missing,
                explicit: None,
            },
            LanHost {
                reported: Node::Missing,
                explicit: Some(Node::Peer(1)),
            },
        ],
    );
    // Both inventory hosts reach the same remote peer over SSH (one by MagicDNS, one by its
    // Tailscale IP), while host h1 sets a different explicit `tailnet` override. Both must still conflict.
    let mut snapshot = f.obs.tailscale.last_good().unwrap().value.clone();
    let self_id = snapshot.self_node_id.clone();
    let remote = snapshot
        .peers
        .iter_mut()
        .find(|p| Some(p.node_id.as_str()) != self_id.as_deref())
        .unwrap();
    remote.ips = vec!["100.64.0.10".into()];
    let remote_dns = remote.dns_name.clone();
    f.obs.tailscale = Polled::read(Timed::new(ago(1), snapshot));
    let inv = f.plan.inventory.as_mut().unwrap().as_mut().unwrap();
    inv.hosts[0].ssh_target = remote_dns;
    inv.hosts[1].ssh_target = Some("100.64.0.10".into());
    f.plan.ssh_hosts.clear();
    let view = f.view();
    for m in &view.machines {
        assert!(
            matches!(m.connection, MachineConnection::Error { ref detail } if detail.contains("share the same machine")),
            "{m:?}"
        );
    }
}

#[test]
fn explicit_tailnet_override_cannot_bypass_reported_node_duplicate_guard() {
    let f = fixture(
        2,
        &[
            LanHost {
                reported: Node::Peer(0),
                explicit: None,
            },
            LanHost {
                reported: Node::Peer(0),
                explicit: Some(Node::Peer(1)),
            },
        ],
    );
    let view = f.view();
    for m in &view.machines {
        assert!(
            matches!(m.connection, MachineConnection::Error { ref detail } if detail.contains("share the same machine")),
            "{m:?}"
        );
    }
}

#[test]
fn duplicate_reported_node_ids_conflict_even_when_tailnet_peers_are_unavailable() {
    let mut f = fixture(
        1,
        &[
            LanHost {
                reported: Node::Peer(0),
                explicit: None,
            },
            LanHost {
                reported: Node::Peer(0),
                explicit: None,
            },
        ],
    );
    // Tailscale peer list is empty/unavailable on this Mac, yet both LAN hosts reported the same node ID.
    f.obs.tailscale = Polled::default();
    let view = f.view();
    for m in &view.machines {
        assert!(
            matches!(m.connection, MachineConnection::Error { ref detail } if detail.contains("share the same machine")),
            "{m:?}"
        );
    }
}

#[test]
fn short_lan_hostname_stays_connected_when_magic_dns_is_off_and_peer_is_offline() {
    let mut f = fixture(
        1,
        &[LanHost {
            reported: Node::Peer(0),
            explicit: None,
        }],
    );
    let mut snapshot = f.obs.tailscale.last_good().unwrap().value.clone();
    let self_id = snapshot.self_node_id.clone();
    let remote = snapshot
        .peers
        .iter_mut()
        .find(|p| Some(p.node_id.as_str()) != self_id.as_deref())
        .unwrap();
    remote.online = false;
    let short_label = remote
        .dns_name
        .as_deref()
        .unwrap()
        .split('.')
        .next()
        .unwrap()
        .to_string();
    snapshot.magic_dns = false;
    f.obs.tailscale = Polled::read(Timed::new(ago(1), snapshot));
    let inv = f.plan.inventory.as_mut().unwrap().as_mut().unwrap();
    inv.hosts[0].ssh_target = Some(short_label.clone());
    f.plan.ssh_hosts.clear();
    // Update the observation target so it matches the mutated host.
    let key = inventory_machine_key(&inv.hosts[0].id);
    f.obs.machines.get_mut(&key).unwrap().target = inv.hosts[0].clone();

    let m = &f.view().machines[0];
    assert!(matches!(m.connection, MachineConnection::Connected { .. }), "{m:?}");
    assert_eq!(
        m.tailnet_status,
        MachineTailnetStatus::Peer {
            ssh_over_tailnet: false,
            stale: false,
        }
    );
}
