"""Run against an isolated, pinned checkout. Report only completed test failures."""
import json, os, pathlib, secrets, socket, subprocess, sys, tempfile, urllib.request
from contextlib import closing
here = pathlib.Path(__file__).resolve().parent
repo = here.parents[2]
t3 = pathlib.Path(os.environ["T3_SOURCE"]).resolve()
expected_commit = os.environ.get("T3_EXPECTED_COMMIT", "490be6eb81b299d542e21915daee94aee28e7280")
assert subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=t3, text=True).strip() == expected_commit
subprocess.run([sys.executable, here / "fixture.py", t3], check=True)
with tempfile.TemporaryDirectory() as tmp:
    d = pathlib.Path(tmp)
    with closing(socket.socket()) as s:
        s.bind(("127.0.0.1",0))
        addr = "127.0.0.1:" + str(s.getsockname()[1])
    token = secrets.token_hex(24)
    (d/"token").write_text(token)
    (d/"classes.toml").touch()
    conf = f'''listen = "{addr}"
data = "state"
token_file = "token"
classes = "classes.toml"
[policy]
stale_after_ms = 3000
lease_ms = 5000
requeue_margin_ms = 1000
start_within_ms = 20000
aging_interval_ms = 60000
hold_after_ms = 600000
near_best_percent = 20
tick_ms = 200
observe_every_ms = 300
heartbeat_every_ms = 500
[threads]
cores_per_thread = 1
mb_per_thread = 1000
'''
    for name in ["east","west"]:
        conf += f'''[threads.hosts.{name}]
limit = 1
[threads.hosts.{name}.environments.environment-{name}]
limit = 1
protect_cores = 1
protect_mb = 1000
projects = ["github.com/acme/app"]
'''
    (d/"config.toml").write_text(conf)
    fixture=d/"checkout"
    subprocess.run(["git","init","-q",fixture],check=True)
    subprocess.run(["git","commit","-qm","fixture","--allow-empty"],cwd=fixture,check=True)
    peer=d/"peer"
    subprocess.run(["git","clone","-q","--local",fixture,peer],check=True)
    west=d/"west"
    subprocess.run(["git","clone","-q","--local",fixture,west],check=True)
    env=dict(os.environ,FLEET_PEER=str(peer),FLEET_WEST=str(west),T3_FLEET_PROJECTS="github.com/acme/app",FLEET_FIXTURE=str(fixture),
             T3_FLEET_SERVER="http://"+addr,T3_FLEET_TOKEN_FILE=str(d/"token"))
    server=subprocess.Popen([repo/"target/debug/fleet","serve","--config",d/"config.toml"],cwd=d)
    try:
        report=d/"results.json"
        command=[t3/"node_modules/.bin/vp","test","run","apps/server/src/peer/FleetProof.test.ts",
                 "-t","^Fleet |wakes the laptop's parent","--reporter=verbose","--reporter=json","--outputFile.json",report]
        run=subprocess.run(command,cwd=t3,env=env,timeout=60,stdout=subprocess.PIPE,text=True)
        for line in run.stdout.splitlines():
            if "acknowledgements (ms)" in line or "remote launches (ms)" in line:
                print(line)
        results=json.loads(report.read_text())
        tests=[r for suite in results["testResults"] for r in suite["assertionResults"] if r["status"]!="pending" and r["status"]!="skipped"]
        withdraw = bool(os.getenv("FLEET_WITHDRAW"))
        assert len(tests)==3 + withdraw, [(r["title"],r["status"]) for r in tests]
        failed=[t for t in tests if t["status"]!="passed"]
        for t in tests:
            print(t["title"], t["status"],t["duration"],t["failureMessages"][:1])
        assert all(t["title"].startswith("Fleet ") for t in failed)
        assert (run.returncode==0)==(not failed) and server.poll() is None
        if not failed:
            import sqlite3
            with sqlite3.connect(d/"state/threads.sqlite3") as db:
                rows=db.execute("SELECT environment,child,evidence FROM requests WHERE environment IS NOT NULL").fetchall()
                assert db.execute("SELECT count(*) FROM withdrawn").fetchone()[0] == int(withdraw)
                assert len(rows)==3+withdraw and len({r[1] for r in rows if r[1]})==3
                assert {r[0] for r in rows}=={"environment-east","environment-west"}
                assert all("Read the repository" not in r[2] for r in rows)
        print(len(failed))
    finally:
        server.terminate()
        server.wait(timeout=5)
