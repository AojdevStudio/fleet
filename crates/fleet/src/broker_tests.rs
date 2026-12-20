//! The broker's rules, each stated once over generated input: the address rule, the state against
//! a model of the reads, and the board's round trip. 300 cases each. `PROPTEST_CASES` overrides
//! that for a deeper run.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use chrono::{DateTime, Utc};
use fleet_sched::core::board::{Board, BoardProvider, BoardRequest, RequestState, Totals};
use fleet_sched::core::threads::{Environment, Host, ThreadPolicy, Verdict};
use proptest::prelude::*;
use serde_json::{Value, json};

use super::view::*;
use super::*;

fn config() -> ProptestConfig {
    let base = ProptestConfig::default();
    if std::env::var_os("PROPTEST_CASES").is_some() {
        base
    } else {
        ProptestConfig { cases: 300, ..base }
    }
}

/// One generated address, by part.
#[derive(Debug, Clone)]
struct Parts {
    scheme: &'static str,
    userinfo: Option<&'static str>,
    host: &'static str,
    port: Option<u16>,
    path: &'static str,
    query: Option<&'static str>,
    fragment: Option<&'static str>,
}

impl Parts {
    fn text(&self) -> String {
        let userinfo = self.userinfo.map(|u| format!("{u}@")).unwrap_or_default();
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        let query = self.query.map(|q| format!("?{q}")).unwrap_or_default();
        let fragment = self.fragment.map(|f| format!("#{f}")).unwrap_or_default();
        format!(
            "{}://{userinfo}{}{port}{}{query}{fragment}",
            self.scheme, self.host, self.path
        )
    }

    /// The rule the address breaks first, in [`BrokerAddress::parse`]'s order.
    fn expected(&self) -> Result<(), AddressError> {
        let scheme = self.scheme.to_ascii_lowercase();
        if self.userinfo.is_some() {
            Err(AddressError::Userinfo)
        } else if !(scheme == "https" || scheme == "http" && matches!(self.host, "127.0.0.1" | "[::1]")) {
            Err(AddressError::Transport)
        } else if !matches!(self.path, "" | "/") {
            Err(AddressError::Path)
        } else if self.query.is_some() {
            Err(AddressError::Query)
        } else if self.fragment.is_some() {
            Err(AddressError::Fragment)
        } else {
            Ok(())
        }
    }
}

fn parts() -> impl Strategy<Value = Parts> {
    use proptest::sample::select;
    (
        select(vec!["https", "http", "HTTPS", "Http", "ftp", "ws"]),
        proptest::option::of(select(vec!["user", "user:secret", ":secret", "user:"])),
        select(vec![
            "127.0.0.1",
            "[::1]",
            "localhost",
            "127.0.0.2",
            "[::ffff:127.0.0.1]",
            "fleet.example.test",
            "10.0.0.5",
        ]),
        proptest::option::of(1u16..),
        select(vec!["", "/", "/v1", "/v1/threads", "/a/b/"]),
        proptest::option::of(select(vec!["", "limit=50", "token=secret"])),
        proptest::option::of(select(vec!["", "top", "secret"])),
    )
        .prop_map(|(scheme, userinfo, host, port, path, query, fragment)| Parts {
            scheme,
            userinfo,
            host,
            port,
            path,
            query,
            fragment,
        })
}

/// What every accepted address holds, whatever text it came from.
fn assert_safe(address: &BrokerAddress) -> Result<(), TestCaseError> {
    let url = &address.0;
    let loopback = matches!(
        url.host(),
        Some(url::Host::Ipv4(ip)) if ip == std::net::Ipv4Addr::LOCALHOST
    ) || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip == std::net::Ipv6Addr::LOCALHOST);
    prop_assert!(url.scheme() == "https" || url.scheme() == "http" && loopback, "{url}");
    prop_assert!(url.username().is_empty() && url.password().is_none(), "{url}");
    prop_assert_eq!(url.path(), "/");
    prop_assert_eq!(url.query(), None);
    prop_assert_eq!(url.fragment(), None);
    // What is stored reads back as the same address.
    let stored = serde_json::to_value(address).unwrap();
    prop_assert_eq!(&serde_json::from_value::<BrokerAddress>(stored).unwrap(), address);
    prop_assert_eq!(&BrokerAddress::parse(&address.to_string()).unwrap(), address);
    Ok(())
}

proptest! {
    #![proptest_config(config())]

    /// Over the generated parts, an address parses exactly when it is HTTPS, or HTTP to 127.0.0.1
    /// or [::1], with no userinfo, query or fragment and an empty or `/` path. A refusal does not
    /// contain the generated password.
    #[test]
    fn an_address_is_https_or_loopback_http_and_nothing_else(parts in parts()) {
        let text = parts.text();
        match (BrokerAddress::parse(&text), parts.expected()) {
            (Ok(address), Ok(())) => assert_safe(&address)?,
            (Err(error), Err(expected)) => {
                prop_assert_eq!(&error, &expected, "{}", text);
                prop_assert!(!error.to_string().contains("secret"), "{}", error);
                prop_assert!(serde_json::from_value::<BrokerAddress>(json!(text)).is_err());
            }
            (got, expected) => prop_assert!(false, "{text}: got {got:?}, expected {expected:?}"),
        }
    }

    /// Whatever the text, an address that parses is safe to send the token to.
    #[test]
    fn any_accepted_text_is_a_safe_address(text in "[a-zA-Z]{0,6}:(//)?[a-z0-9:@.?#/%\\[\\]-]{0,24}") {
        if let Ok(address) = BrokerAddress::parse(&text) {
            assert_safe(&address)?;
        }
    }
}

/// One step a user or the poll loop can take.
#[derive(Debug, Clone)]
enum Step {
    /// Save setting `n` of [`settings`], or remove it.
    Save(Option<usize>),
    /// Start a read under the current setting.
    Start,
    /// Finish the `n`th started read that has not finished, as a board or an error.
    Finish(usize, bool),
}

fn settings() -> [BrokerSetting; 2] {
    ["https://fleet-a.example.test", "http://127.0.0.1:7480"].map(|address| BrokerSetting {
        address: BrokerAddress::parse(address).unwrap(),
        token_file: TokenFile::parse("~/.config/fleet/token").unwrap(),
    })
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(
        prop_oneof![
            1 => proptest::option::of(0..2usize).prop_map(Step::Save),
            3 => Just(Step::Start),
            3 => (0..4usize, any::<bool>()).prop_map(|(n, ok)| Step::Finish(n, ok)),
        ],
        0..30,
    )
}

/// A board told apart from the others by its `now_ms`.
fn board(id: u64) -> Board {
    serde_json::from_value(json!({
        "now_ms": id,
        "policy": { "cores_per_thread": 1, "mb_per_thread": 1000, "hosts": {} },
        "holds": {},
        "totals": { "requests": 0, "waiting": 0, "held": 0, "finished": 0, "withdrawn": 0, "ran_locally": 0, "future_dated": 0 },
        "requests": [],
    }))
    .unwrap()
}

fn at(id: u64) -> DateTime<Utc> {
    DateTime::from_timestamp(i64::try_from(id).unwrap(), 0).unwrap()
}

proptest! {
    #![proptest_config(config())]

    /// The view follows the latest read that finished under the current setting, and nothing
    /// else: a read started before a save never lands, a failed read never shows a current board,
    /// and its last good board is the newest good one under the same setting.
    #[test]
    fn the_state_follows_the_latest_read_under_the_current_setting(steps in steps()) {
        let settings = settings();
        let mut reads = BrokerReads::new(None);
        // The model: the current setting, the reads under way with the setting they started
        // under, and the reads that finished under the current setting, oldest first.
        let mut setting: Option<usize> = None;
        let mut epoch = 0u64;
        let mut running: Vec<(Revision, u64, u64)> = Vec::new();
        let mut finished: Vec<(u64, bool)> = Vec::new();
        let mut next_id = 1u64;
        for step in steps {
            match step {
                Step::Save(choice) => {
                    reads.save(choice.map(|n| settings[n].clone()));
                    setting = choice;
                    epoch += 1;
                    finished.clear();
                }
                Step::Start => {
                    if let Some((revision, read_setting, _)) = reads.next_read() {
                        prop_assert_eq!(Some(&read_setting), setting.map(|n| &settings[n]));
                        running.push((revision, epoch, next_id));
                        next_id += 1;
                    } else {
                        prop_assert_eq!(setting, None);
                    }
                }
                Step::Finish(n, ok) => {
                    if running.is_empty() {
                        continue;
                    }
                    let (revision, started, id) = running.remove(n % running.len());
                    let result = if ok {
                        Ok(Timed::new(at(id), board(id)))
                    } else {
                        Err(Timed::new(at(id), format!("read {id} failed")))
                    };
                    let landed = reads.land(revision, result);
                    prop_assert_eq!(landed, started == epoch);
                    if landed {
                        finished.push((id, ok));
                    }
                }
            }
            let address = setting.map(|n| settings[n].address.to_string());
            let last_good = finished.iter().rev().find(|(_, ok)| *ok).map(|(id, _)| *id);
            let expected = match (address, finished.last()) {
                (None, _) => BrokerView::NotConfigured,
                (Some(address), None) => BrokerView::Checking { address },
                (Some(address), Some(&(id, true))) => BrokerView::Current {
                    address,
                    read: BoardRead { read_at: at(id), board: (&board(id)).into() },
                },
                (Some(address), Some(&(id, false))) => BrokerView::Failed {
                    address,
                    error: format!("read {id} failed"),
                    failed_at: at(id),
                    last: last_good.map(|good| BoardRead { read_at: at(good), board: (&board(good)).into() }),
                },
            };
            prop_assert_eq!(BrokerView::from(&reads), expected);
        }
    }
}

const VERDICTS: [&str; 12] = [
    "disabled",
    "restricted",
    "missing",
    "stale",
    "pressure",
    "no_project",
    "no_model",
    "provider_limit",
    "host_full",
    "busy",
    "cpu",
    "memory",
];
const STATES: [&str; 6] = ["waiting", "held", "expired", "finished", "withdrawn", "ran_locally"];

fn verdict() -> impl Strategy<Value = Value> {
    prop_oneof![
        proptest::sample::select(VERDICTS.to_vec()).prop_map(Value::from),
        any::<u32>().prop_map(|slots| json!({ "free": slots })),
    ]
}

fn ids() -> impl Strategy<Value = String> {
    "[a-z]{1,3}(-[0-9]{1,2})?"
}

/// A board as the broker writes it, over every field, state and verdict.
fn board_json() -> impl Strategy<Value = Value> {
    let environment = (any::<u32>(), any::<u32>(), any::<u32>(), proptest::collection::btree_set(ids(), 0..3))
        .prop_map(|(limit, cores, mb, projects)| json!({ "limit": limit, "protect_cores": cores, "protect_mb": mb, "projects": projects }));
    let host = (any::<u32>(), proptest::collection::btree_map(ids(), environment, 0..3))
        .prop_map(|(limit, environments)| json!({ "limit": limit, "environments": environments }));
    let request = (
        ids(),
        ids(),
        ids(),
        proptest::sample::select(STATES.to_vec()),
        proptest::option::of(ids()),
        any::<u64>(),
        proptest::collection::btree_map(ids(), verdict(), 0..4),
    )
        .prop_map(|(key, project, model, state, environment, decided_ms, verdicts)| {
            json!({ "key": key, "project": project, "model": model, "state": state, "environment": environment,
                "decided_ms": decided_ms, "verdicts": verdicts })
        });
    let provider_entry = (ids(), proptest::option::of(any::<u32>()), any::<u32>())
        .prop_map(|(provider, limit, holds)| json!({ "provider": provider, "limit": limit, "holds": holds }));
    (
        any::<u64>(),
        any::<u64>(),
        1..=u32::MAX,
        1..=u32::MAX,
        1..=fleet_sched::core::threads::MAX_HOLD_TTL_MS,
        1..=fleet_sched::core::threads::MAX_MAX_CLOCK_SKEW_MS,
        proptest::collection::btree_map(ids(), any::<u32>(), 0..3),
        proptest::collection::btree_map(ids(), host, 0..3),
        proptest::collection::btree_map(ids(), ids(), 0..4),
        proptest::collection::vec(provider_entry, 0..3),
        proptest::array::uniform8(any::<u32>()),
        proptest::collection::vec(request, 0..5),
    )
        .prop_map(
            |(
                now_ms,
                clock_skew_ms,
                cores,
                mb,
                hold_ttl_ms,
                max_clock_skew_ms,
                policy_providers,
                hosts,
                holds,
                providers,
                t,
                requests,
            )| {
                let mut policy = json!({
                    "cores_per_thread": cores,
                    "mb_per_thread": mb,
                    "hold_ttl_ms": hold_ttl_ms,
                    "max_clock_skew_ms": max_clock_skew_ms,
                    "hosts": hosts
                });
                if !policy_providers.is_empty() {
                    policy["providers"] = json!(policy_providers);
                }
                let mut board = json!({
                    "now_ms": now_ms,
                    "clock_skew_ms": clock_skew_ms,
                    "policy": policy,
                    "holds": holds,
                    "totals": { "requests": t[0], "waiting": t[1], "held": t[2], "expired": t[3],
                        "finished": t[4], "withdrawn": t[5], "ran_locally": t[6], "future_dated": t[7] },
                    "requests": requests,
                });
                if !providers.is_empty() {
                    board["providers"] = json!(providers);
                }
                board
            },
        )
}

/// The exposed board back as the broker's, field for field, so the round trip can compare them.
fn back(board: &FleetBoard) -> Board {
    let FleetBoard {
        now_ms,
        clock_skew_ms,
        policy,
        holds,
        providers,
        totals,
        requests,
    } = board;
    let FleetThreadPolicy {
        cores_per_thread,
        mb_per_thread,
        hold_ttl_ms,
        max_clock_skew_ms,
        providers: policy_providers,
        hosts,
    } = policy;
    let FleetBoardTotals {
        requests: count,
        waiting,
        held,
        expired,
        finished,
        withdrawn,
        ran_locally,
        future_dated,
    } = *totals;
    Board {
        now_ms: *now_ms,
        clock_skew_ms: *clock_skew_ms,
        policy: ThreadPolicy {
            cores_per_thread: NonZeroU32::new(*cores_per_thread).unwrap(),
            mb_per_thread: NonZeroU32::new(*mb_per_thread).unwrap(),
            hold_ttl_ms: std::num::NonZeroU64::new(*hold_ttl_ms).unwrap(),
            max_clock_skew_ms: std::num::NonZeroU64::new(*max_clock_skew_ms).unwrap(),
            providers: policy_providers.clone(),
            hosts: hosts
                .iter()
                .map(|(id, FleetThreadHost { limit, environments })| {
                    let environments = environments
                        .iter()
                        .map(|(id, e)| {
                            let FleetThreadEnvironment {
                                limit,
                                protect_cores,
                                protect_mb,
                                projects,
                            } = e;
                            let environment = Environment {
                                limit: *limit,
                                protect_cores: *protect_cores,
                                protect_mb: *protect_mb,
                                projects: projects.iter().cloned().collect(),
                            };
                            (id.clone(), environment)
                        })
                        .collect();
                    (
                        id.clone(),
                        Host {
                            limit: *limit,
                            environments,
                        },
                    )
                })
                .collect(),
        },
        holds: holds.clone(),
        providers: providers
            .iter()
            .map(|FleetBoardProvider { provider, limit, holds }| BoardProvider {
                provider: provider.clone(),
                limit: *limit,
                holds: *holds,
            })
            .collect(),
        totals: Totals {
            requests: count,
            waiting,
            held,
            expired,
            finished,
            withdrawn,
            ran_locally,
            future_dated,
        },
        requests: requests.iter().map(back_request).collect(),
    }
}

fn back_request(request: &FleetBoardRequest) -> BoardRequest {
    let FleetBoardRequest {
        key,
        project,
        model,
        state,
        environment,
        decided_ms,
        verdicts,
    } = request;
    BoardRequest {
        key: key.clone(),
        project: project.clone(),
        model: model.clone(),
        state: match state {
            FleetRequestState::Waiting => RequestState::Waiting,
            FleetRequestState::Held => RequestState::Held,
            FleetRequestState::Expired => RequestState::Expired,
            FleetRequestState::Finished => RequestState::Finished,
            FleetRequestState::Withdrawn => RequestState::Withdrawn,
            FleetRequestState::RanLocally => RequestState::RanLocally,
        },
        environment: environment.clone(),
        decided_ms: *decided_ms,
        verdicts: verdicts
            .iter()
            .map(|(id, verdict)| {
                let verdict = match *verdict {
                    FleetVerdict::Free { slots } => Verdict::Free(slots),
                    FleetVerdict::Disabled => Verdict::Disabled,
                    FleetVerdict::Restricted => Verdict::Restricted,
                    FleetVerdict::Missing => Verdict::Missing,
                    FleetVerdict::Stale => Verdict::Stale,
                    FleetVerdict::Pressure => Verdict::Pressure,
                    FleetVerdict::NoProject => Verdict::NoProject,
                    FleetVerdict::NoModel => Verdict::NoModel,
                    FleetVerdict::ProviderLimit => Verdict::ProviderLimit,
                    FleetVerdict::HostFull => Verdict::HostFull,
                    FleetVerdict::Busy => Verdict::Busy,
                    FleetVerdict::Cpu => Verdict::Cpu,
                    FleetVerdict::Memory => Verdict::Memory,
                };
                (id.clone(), verdict)
            })
            .collect::<BTreeMap<_, _>>(),
    }
}

proptest! {
    #![proptest_config(config())]

    /// A board from the broker's JSON, as the app holds it and as it exposes it, carries every
    /// value back to the same JSON.
    #[test]
    fn a_board_round_trips_from_the_brokers_json_with_nothing_lost(sent in board_json()) {
        let held: Board = serde_json::from_value(sent.clone()).unwrap();
        let exposed = FleetBoard::from(&held);
        let shown: FleetBoard = serde_json::from_value(serde_json::to_value(&exposed).unwrap()).unwrap();
        prop_assert_eq!(&shown, &exposed);
        prop_assert_eq!(serde_json::to_value(back(&shown)).unwrap(), sent);
    }
}

/// The part after `~/`, built from names, `.`, `..`, empty parts and slashes.
fn after_home() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        proptest::sample::select(vec!["token", "fleet", ".", "..", "", "a b"]),
        0..4,
    )
    .prop_flat_map(|parts| (Just(parts.join("/")), any::<bool>()))
    .prop_map(|(rest, rooted)| if rooted { format!("/{rest}") } else { rest })
}

proptest! {
    #![proptest_config(config())]

    /// A `~/` path parses when the text that follows names a file below HOME, and then resolves to
    /// a path whose text starts with HOME. A rest that is empty, absolute or uses `..` is refused.
    #[test]
    fn a_path_under_home_resolves_inside_home(rest in after_home()) {
        use std::path::{Component, Path};
        let home = Path::new("/Users/fictional");
        let text = format!("~/{rest}");
        let inside = Path::new(&rest).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            && Path::new(&rest).components().any(|c| matches!(c, Component::Normal(_)));
        match TokenFile::parse(&text) {
            Ok(file) => {
                prop_assert!(inside, "{} parsed", text);
                let resolved = file.resolve_in(Some(home.as_os_str())).unwrap();
                let below = resolved.strip_prefix(home);
                prop_assert!(below.is_ok(), "{} resolved to {}", text, resolved.display());
                prop_assert!(below.unwrap().components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)));
                prop_assert_eq!(TokenFile::parse(&file.to_string()).unwrap(), file);
            }
            Err(error) => {
                prop_assert!(!inside, "{} was refused: {}", text, error);
                prop_assert_eq!(
                    error,
                    "The Fleet token file after ~/ must name a file inside your home folder, with no .. and no second /."
                );
            }
        }
    }
}

/// The reviewer's case: `~//token` once resolved to `/token`, outside HOME.
#[test]
fn a_second_slash_after_the_tilde_is_refused() {
    assert!(TokenFile::parse("~//token").is_err(), "~//token parsed");
}

/// Up to three characters that `char::is_whitespace` accepts, which is what `str::trim` removes.
fn white_space() -> impl Strategy<Value = String> {
    let chars: Vec<char> = (0..=u32::from(char::MAX))
        .filter_map(char::from_u32)
        .filter(|c| c.is_whitespace())
        .collect();
    proptest::collection::vec(proptest::sample::select(chars), 0..4).prop_map(String::from_iter)
}

proptest! {
    #![proptest_config(config())]

    /// For a token of 1 to 24 visible ASCII characters, with spaces and tabs allowed inside, and up
    /// to three characters on each side that `str::trim` removes, the app sends exactly the token
    /// the broker reads from the same file.
    #[test]
    fn the_app_sends_the_token_the_broker_reads(
        token in "[!-~]([ -~\t]{0,22}[!-~])?",
        before in white_space(),
        after in white_space(),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, format!("{before}{token}{after}")).unwrap();
        let expected = fleet_sched::service::read_token(&path).unwrap();
        prop_assert_eq!(&expected, &token);
        let file = TokenFile::parse(&path.display().to_string()).unwrap();
        let sent = authorization(&file).unwrap();
        let bearer = format!("Bearer {expected}");
        prop_assert_eq!(sent.as_bytes(), bearer.as_bytes());
    }
}

/// `HOME` unset, empty, relative or absolute.
fn any_home() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        Just(None),
        Just(Some(String::new())),
        "[a-z]{1,6}".prop_map(Some),
        "/[a-z]{1,6}".prop_map(Some)
    ]
}

proptest! {
    #![proptest_config(config())]

    /// Whatever `HOME` holds, a token path resolves to an absolute path or to the sentence about
    /// HOME. An absolute token path resolves without HOME.
    #[test]
    fn a_resolved_token_path_is_absolute(
        home in any_home(),
        text in prop_oneof![after_home().prop_map(|rest| format!("~/{rest}")), "/[a-z]{1,8}"],
    ) {
        let Ok(file) = TokenFile::parse(&text) else {
            return Ok(());
        };
        match file.resolve_in(home.as_deref().map(std::ffi::OsStr::new)) {
            Ok(path) => prop_assert!(path.is_absolute(), "{} with HOME {:?} resolved to {}", text, home, path.display()),
            Err(error) => {
                prop_assert!(matches!(file, TokenFile::UnderHome(_)), "{} needs no HOME", text);
                prop_assert_eq!(error, ReadError::NoHome(file));
            }
        }
    }
}

/// Every read error, built from one token file and one address.
fn every_error(file: &TokenFile, address: &BrokerAddress, system: &str) -> Vec<ReadError> {
    vec![
        ReadError::NoHome(file.clone()),
        ReadError::TokenMissing(file.clone()),
        ReadError::TokenUnreadable(file.clone(), system.to_owned()),
        ReadError::TokenNotFile(file.clone()),
        ReadError::TokenTooLarge(file.clone()),
        ReadError::TokenReadPending(file.clone()),
        ReadError::TokenEmpty(file.clone()),
        ReadError::TokenNotText(file.clone()),
        ReadError::TokenNotHeader(file.clone()),
        ReadError::Timeout(address.clone()),
        ReadError::BodyTimeout(address.clone()),
        ReadError::Connect(address.clone()),
        ReadError::NoReply(address.clone()),
        ReadError::BodyFailed(address.clone()),
        ReadError::Status(500),
        ReadError::Empty(204),
        ReadError::Unreadable { line: 1, column: 2 },
        ReadError::SaysTooLarge,
        ReadError::ReplyTooLarge,
    ]
}

proptest! {
    #![proptest_config(config())]

    /// No logged reason holds the token file path or the system's error text.
    #[test]
    fn a_logged_reason_holds_no_token_file_path(
        text in prop_oneof![after_home().prop_map(|rest| format!("~/{rest}")), "/[a-z]{3,8}/[a-z]{3,8}"],
        system in "zq[a-z]{4,8}",
    ) {
        let Ok(file) = TokenFile::parse(&text) else {
            return Ok(());
        };
        let address = BrokerAddress::parse("https://fleet.example.com").map_err(|e| TestCaseError::fail(e.to_string()))?;
        for error in every_error(&file, &address, &system) {
            let logged = error.for_log();
            prop_assert!(!logged.contains(&file.to_string()), "{:?} logs {}", error, logged);
            prop_assert!(!logged.contains(&system), "{:?} logs {}", error, logged);
        }
    }
}
