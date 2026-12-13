use super::{Command, FLEET, STEADY, Stdio, Value, Write, configure};

#[test]
fn racing_parents_reserve_once_and_only_confirmed_completion_frees_a_slot() {
    let mut fleet = configure(STEADY);
    std::fs::OpenOptions::new()
        .append(true)
        .open(fleet.path("service.toml"))
        .unwrap()
        .write_all(
            br#"
[threads]
cores_per_thread = 1
mb_per_thread = 1000
[threads.hosts.rack]
limit = 1
[threads.hosts.rack.environments.east]
limit = 4
protect_cores = 1
protect_mb = 1000
projects = ["example/repo"]
[threads.hosts.rack.environments.west]
limit = 4
protect_cores = 1
protect_mb = 1000
projects = ["example/repo"]
"#,
        )
        .unwrap();
    let server = fleet.server();
    let token = fleet.path("token");
    let invoke = |body: Value| {
        let mut client = Command::new(FLEET)
            .args(["thread", "--server", &server, "--token-file"])
            .arg(&token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(client.stdin.take().unwrap(), &body).unwrap();
        client.wait_with_output().unwrap()
    };
    let call = |body: Value| {
        let out = invoke(body);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let claim = |key: &str| {
        let sample = serde_json::json!({
            "at_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
            "cpu_count": 8, "cpu_used_percent": 10, "available_mb": 8000, "healthy": true,
            "active": 0, "projects":{"example/repo":"remote"}, "models":["codex/example"]
        });
        call(serde_json::json!({"op":"reserve","key":key,"project":"example/repo",
            "model":"codex/example","samples":{"east":sample,"west":sample}}))
    };
    fleet.start_service();
    let (winner, waiting) = std::thread::scope(|scope| {
        let a = scope.spawn(|| claim("first"));
        let b = claim("second");
        let a = a.join().unwrap();
        let (a, b) = if a["state"] == "launch" { (a, b) } else { (b, a) };
        assert_eq!(a["target"]["projectId"], "remote");
        assert_eq!(b["state"], "waiting");
        (
            a["key"].as_str().unwrap().to_owned(),
            b["key"].as_str().unwrap().to_owned(),
        )
    });
    fleet.stop_service();
    fleet.start_service();
    assert_eq!(claim(&winner)["state"], "held");
    assert_eq!(claim(&waiting)["state"], "waiting");
    call(serde_json::json!({"op":"finish","key":winner,"child":"finished-child"}));
    assert_eq!(claim(&waiting)["state"], "launch");
    assert_eq!(claim(&winner)["state"], "finished");
    for child in ["finished-child", " finished-child "] {
        let out = invoke(serde_json::json!({"op":"finish","key":waiting,"child":child}));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("child ID"));
    }
    let status = call(serde_json::json!({"op":"status","key":waiting}));
    assert_eq!(status["state"], "held");
    assert_eq!(status["evidence"]["decision"]["target"]["projectId"], "remote");

    // A trusted parent can relinquish a permit it never sent. The key stays spent.
    let withdraw = serde_json::json!({"op":"not_started","key":waiting,"environment":status["environment"]});
    assert!(
        !invoke(serde_json::json!({"op":"not_started","key":waiting,"environment":"elsewhere"}))
            .status
            .success()
    );
    assert!(
        !invoke(serde_json::json!({"op":"not_started","key":winner,"environment":"east"}))
            .status
            .success()
    );
    assert_eq!(call(withdraw.clone())["state"], "withdrawn");
    fleet.stop_service();
    fleet.start_service();
    assert_eq!(call(withdraw)["state"], "withdrawn");
    assert_eq!(claim(&waiting)["state"], "withdrawn");
    assert!(
        !invoke(serde_json::json!({"op":"finish","key":waiting,"child":"later"}))
            .status
            .success()
    );
    assert_eq!(claim("replacement")["state"], "launch");
}
