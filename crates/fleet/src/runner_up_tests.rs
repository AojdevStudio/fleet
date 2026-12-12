use super::*;

fn runner_up(pools: &[&str]) -> RunnerUp {
    RunnerUp {
        host: "coordinator".into(),
        config: "~/.config/runner-up/config.json".into(),
        program: "runner-up".into(),
        tart_host: None,
        pools: pools.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn parses_place_waiting_and_starting_lines() {
    let status = parse_status(fixture::STATUS);
    assert_eq!(status.places.len(), 5);
    assert_eq!(
        status.places[0],
        PlaceStatus {
            id: "ci-linux-1".into(),
            machine: "ci-linux".into(),
            provider: "docker".into(),
            cores: 4,
            memory_mb: 8192,
            state: PlaceState::Busy,
            detail: "busy (job): example/app \"test / linux\" running".into(),
        }
    );
    let states: Vec<PlaceState> = status.places.iter().map(|p| p.state).collect();
    assert_eq!(
        states,
        [
            PlaceState::Busy,
            PlaceState::Free,
            PlaceState::Free,
            PlaceState::Busy,
            PlaceState::Resting
        ]
    );
    assert_eq!(
        status.waiting,
        vec![
            PoolJob {
                repo: Some("example/app".into()),
                pool: "central-linux".into(),
                name: "lint".into(),
                place: None
            },
            PoolJob {
                repo: None,
                pool: "central-macos".into(),
                name: "native check".into(),
                place: None
            },
        ]
    );
    assert_eq!(status.starting[0].place.as_deref(), Some("ci-kvm-1"));
    assert_eq!(status.starting[0].pool, "central-linux-kvm");
}

#[test]
fn drained_and_unknown_lines_are_kept_or_skipped() {
    let status = parse_status(
        "place a on m (kvm, 2 cores, 1024 MB) drained (for \"x\")\nplace b on m (kvm, 2 cores, 1024 MB) napping\nnot a status line\ndrain \"x\" of a for \"y\"\n",
    );
    assert_eq!(status.places[0].state, PlaceState::Drained);
    assert_eq!(status.places[1].state, PlaceState::Unknown);
    assert_eq!(status.places.len(), 2);
}

#[test]
fn counts_places_jobs_and_vms_per_pool() {
    let report = parse_read(&fixture::output(), None).unwrap();
    let view = pools_view(&runner_up(&[]), &report, None, None);
    let pool = |name: &str| view.pools.iter().find(|p| p.name == name).unwrap().clone();
    assert_eq!(
        view.pools.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["central-linux", "central-linux-kvm", "central-macos"]
    );
    let linux = pool("central-linux");
    assert_eq!((linux.places, linux.free, linux.busy, linux.waiting_jobs), (2, 1, 1, 1));
    let kvm = pool("central-linux-kvm");
    assert_eq!((kvm.places, kvm.free, kvm.starting_jobs), (1, 1, 1));
    let mac = pool("central-macos");
    assert_eq!(
        (mac.places, mac.busy, mac.unavailable, mac.running_vms, mac.waiting_jobs),
        (2, 1, 1, 1, 1)
    );
    let vms = view.tart_vms.unwrap();
    assert_eq!(vms.len(), 2);
    assert_eq!(vms[0].place.as_deref(), Some("mac-1"));
    assert_eq!(vms[1].place, None);
}

#[test]
fn inventory_pools_filter_and_name_missing_pools() {
    let report = parse_read(&fixture::output(), None).unwrap();
    let view = pools_view(&runner_up(&["central-macos", "central-gpu"]), &report, None, None);
    assert_eq!(view.pools.len(), 2);
    assert_eq!(view.pools[1].name, "central-gpu");
    assert_eq!(view.pools[1].places, 0);
    assert!(
        view.places
            .iter()
            .all(|p| p.pools.contains(&"central-macos".to_string()))
    );
}

#[test]
fn tart_may_be_missing_or_read_separately() {
    let without_tart = format!("{}{CONFIG_MARKER}\n{}", fixture::STATUS, fixture::CONFIG);
    assert_eq!(parse_read(&without_tart, None).unwrap().tart, None);
    let tart_read = format!("\n{TART_MARKER}\n{}", fixture::TART);
    let report = parse_read(&without_tart, Some(&tart_read)).unwrap();
    assert_eq!(report.tart.unwrap().len(), 2);
    assert!(parse_read("runner-up: command not found", None).is_err());
}

#[test]
fn read_script_quotes_paths_and_only_reads() {
    let mut config = runner_up(&[]);
    config.config = "~/runner up/it's.json".into();
    let script = read_script(&config, true);
    assert!(script.contains(r#"'runner-up' status --config "$HOME"/'runner up/it'\''s.json' || exit $?"#));
    assert!(script.contains("tart list --format json"));
    for verb in ["serve", "drain", "borrow", "update", "rm ", "delete", "stop"] {
        assert!(!script.contains(verb), "{verb}");
    }
    assert!(!read_script(&config, false).contains("tart"));
}

fn place(id: &str) -> PlaceView {
    PlaceView {
        id: id.into(),
        machine: "ci-linux".into(),
        provider: "docker".into(),
        pools: vec!["central-linux".into()],
        state: PlaceState::Busy,
        detail: None,
        machine_id: None,
    }
}

#[test]
fn a_pool_runner_links_to_the_place_its_name_names() {
    let places = [place("ci-linux-1"), place("ci-linux-10")];
    let id = |name: &str| place_for_runner(name, &places).map(|p| p.id.as_str());
    assert_eq!(id("runner-up-ci-linux-1-1795573483"), Some("ci-linux-1"));
    // The longest place id wins: ci-linux-1 never claims ci-linux-10's runners.
    assert_eq!(id("runner-up-ci-linux-10-1795573483"), Some("ci-linux-10"));
    assert_eq!(id("runner-up-ci-linux-4-1795573483"), None, "unknown place id");
    assert_eq!(id("runner-up-ci-linux-1-"), None, "no number");
    assert_eq!(id("runner-up-ci-linux-1-12a"), None, "not a number");
    assert_eq!(id("ci-linux-1-1795573483"), None, "no runner-up prefix");
    assert_eq!(
        place_for_runner("runner-up-ci-linux-1-1795573483", &[]),
        None,
        "no coordinator read"
    );
}

mod place_links {
    use super::*;
    use proptest::prelude::*;

    /// The last is a loopback name: runner-up running a machine on the coordinator itself.
    const ADDRESSES: [&str; 4] = ["10.0.0.1", "10.0.0.2", "vm-a.example.ts.net", "localhost"];

    /// How a host or runner-up writes an address: as is, with a user, or in capitals.
    fn spelled(address: usize, style: u8) -> String {
        let address = ADDRESSES[address];
        match style {
            0 => address.to_string(),
            1 => format!("agent@{address}"),
            _ => address.to_uppercase(),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]

        /// A place links to the one host that is its runner-up machine: the coordinator when
        /// runner-up names no destination or a loopback one, otherwise the host with that
        /// destination. No match,
        /// or two, leaves it unlinked. Only a jump through localhost preserves a remote match.
        #[test]
        fn a_place_links_to_exactly_the_host_its_destination_names(
            hosts in proptest::collection::vec(proptest::collection::vec((0..4usize, 0..3u8), 0..3), 1..4),
            coordinator in 0..4usize,
            destination in proptest::option::of((0..4usize, 0..3u8, 0..5u8)),
        ) {
            // 0: the destination alone. 1: a jump host before it. 2: a port after it.
            // 3: an address override. 4: a local jump to the same destination.
            let ssh: Vec<String> = destination.map_or_else(Vec::new, |(address, style, options)| {
                let target = spelled(address, style);
                let other = spelled((address + 1) % 4, 0);
                match options {
                    0 => vec![target],
                    1 => vec!["-J".into(), "gateway.example".into(), target],
                    2 => vec![target, "-p".into(), "2222".into()],
                    4 => vec!["-J".into(), "localhost".into(), target],
                    _ => vec!["-o".into(), format!("HostName={other}"), target],
                }
            });
            let ids: Vec<String> = (0..hosts.len()).map(|i| format!("h{i}")).collect();
            let machine_ids: Vec<String> = (0..hosts.len()).map(|i| format!("inv:h{i}")).collect();
            let place_hosts: Vec<PlaceHost<'_>> = hosts
                .iter()
                .enumerate()
                .map(|(i, dests)| PlaceHost {
                    host_id: &ids[i],
                    destinations: dests.iter().map(|&(a, s)| spelled(a, s)).collect(),
                    machine_id: &machine_ids[i],
                })
                .collect();
            let mut pools = PoolsView {
                coordinator: format!("h{coordinator}"),
                checked_at: None,
                error: None,
                pools: Vec::new(),
                places: vec![place("p1")],
                tart_vms: None,
            };
            let machine_ssh = BTreeMap::from([(pools.places[0].machine.clone(), ssh)]);
            link_places(&mut pools, &machine_ssh, &place_hosts);

            // A loopback destination is the coordinator, like no destination: from Fleet's Mac it
            // would name this Mac instead.
            let named: Vec<usize> = match destination {
                None | Some((3, _, 0)) => (0..hosts.len()).filter(|&i| i == coordinator).collect(),
                Some((address @ 0..=2, _, 0 | 4)) => (0..hosts.len())
                    .filter(|&i| hosts[i].iter().any(|&(a, _)| a == address))
                    .collect(),
                Some(_) => Vec::new(),
            };
            let expected = match named[..] {
                [i] => Some(format!("inv:h{i}")),
                _ => None,
            };
            prop_assert_eq!(pools.places[0].machine_id.clone(), expected);
        }
    }
}
