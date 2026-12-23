"""Run against an isolated, pinned checkout. Report only completed test failures."""
import http.client, http.server, json, os, pathlib, secrets, socket, subprocess, sys, tempfile, threading, urllib.request
from contextlib import closing
here = pathlib.Path(__file__).resolve().parent
repo = here.parents[2]
t3 = pathlib.Path(os.environ["T3_SOURCE"]).resolve()
expected_commit = os.environ.get("T3_EXPECTED_COMMIT", "b4d7803bd99c8c2dd02486a647f0b4beb6a23d18")
# T3's tests hide the machine's git config, and Linux git will not commit without an author.
for role in ("AUTHOR", "COMMITTER"):
    os.environ[f"GIT_{role}_NAME"] = "Fleet proof"
    os.environ[f"GIT_{role}_EMAIL"] = "proof@example.test"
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
stale_after_ms = 15000
lease_ms = 20000
requeue_margin_ms = 1000
start_within_ms = 40000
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
    # Two peers and the parent's own machine, the laptop, which also counts its parent thread.
    for name in ["east","west","laptop"]:
        conf += f'''[threads.hosts.{name}]
limit = 2
[threads.hosts.{name}.environments.environment-{name}]
limit = 2
protect_cores = 1
protect_mb = 1000
projects = ["github.com/acme/app"]
'''
    (d/"config.toml").write_text(conf)
    fixture=d/"checkout"
    subprocess.run(["git","init","-q",fixture],check=True)
    subprocess.run(["git","commit","-qm","fixture","--allow-empty"],cwd=fixture,check=True)
    # The shared remote the laptop pushes to. A commit only the laptop has is unpushed.
    remote=d/"remote.git"
    subprocess.run(["git","clone","-q","--bare",fixture,remote],check=True)
    peer=d/"peer"
    subprocess.run(["git","clone","-q","--local",remote,peer],check=True)
    west=d/"west"
    subprocess.run(["git","clone","-q","--local",remote,west],check=True)
    # Each fetch from east's remote, logged where the remote serves it.
    fetches=d/"east-fetches.log"
    (d/"upload-pack").write_text(f'#!/bin/sh\necho fetch >> "{fetches}"\nexec git-upload-pack "$@"\n')
    (d/"upload-pack").chmod(0o755)
    subprocess.run(["git","config","remote.origin.uploadpack",d/"upload-pack"],cwd=peer,check=True)
    # T3 reaches the broker through this proxy. It logs each request where it arrives, before any
    # reply, so a request whose reply is lost still counts. The test's own requests go direct.
    log=d/"requests.log"
    log.touch()
    class Proxy(http.server.BaseHTTPRequestHandler):
        def forward(self):
            body=self.rfile.read(int(self.headers.get("content-length") or 0))
            if self.command=="POST":
                request=json.loads(body)
                with open(log,"a") as f:
                    f.write(request["op"]+" "+request["key"]+"\n")
            upstream=http.client.HTTPConnection(addr,timeout=60)
            upstream.request(self.command,self.path,body or None,
                             {k:v for k,v in self.headers.items() if k.lower() in ("authorization","content-type")})
            reply=upstream.getresponse()
            data=reply.read()
            self.send_response(reply.status)
            self.send_header("content-type",reply.getheader("content-type") or "text/plain")
            self.send_header("content-length",str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        do_GET=do_POST=forward
        def log_message(self,*args):
            pass
    proxy=http.server.ThreadingHTTPServer(("127.0.0.1",0),Proxy)
    threading.Thread(target=proxy.serve_forever,daemon=True).start()
    env=dict(os.environ,FLEET_PEER=str(peer),FLEET_WEST=str(west),T3_FLEET_PROJECTS="github.com/acme/app",FLEET_FIXTURE=str(fixture),FLEET_EAST_FETCHES=str(fetches),
             T3_FLEET_SERVER="http://127.0.0.1:"+str(proxy.server_address[1]),FLEET_BROKER_DIRECT="http://"+addr,
             FLEET_REQUEST_LOG=str(log),T3_FLEET_TOKEN_FILE=str(d/"token"))
    # FLEET_BROKER_BIN runs the proof against another broker build, such as one from origin/main.
    server=subprocess.Popen([os.environ.get("FLEET_BROKER_BIN", repo/"target/debug/fleet"),"serve","--config",d/"config.toml"],cwd=d)
    try:
        report=d/"results.json"
        command=[t3/"node_modules/.bin/vp","test","run","apps/server/src/peer/FleetProof.test.ts","apps/server/src/orchestration-v2/FleetLaunchProof.test.ts",
                 "-t",os.environ.get("FLEET_PROOF_FILTER","^Fleet |wakes the laptop's parent"),"--reporter=verbose","--reporter=json","--outputFile.json",report]
        run=subprocess.run(command,cwd=t3,env=env,timeout=900,stdout=subprocess.PIPE,text=True)
        for line in run.stdout.splitlines():
            if "(ms)" in line or line.startswith("Fleet proof:"):
                print(line)
        results=json.loads(report.read_text())
        tests=[r for suite in results["testResults"] for r in suite["assertionResults"] if r["status"]!="pending" and r["status"]!="skipped"]
        if os.getenv("FLEET_PROOF_FILTER"):
            # One case on its own, for a clean red: report it and skip the whole-run checks.
            for t in tests:
                print(t["title"], t["status"], t["failureMessages"][:1])
            sys.exit(0)
        withdraw = bool(os.getenv("FLEET_WITHDRAW"))
        assert len(tests)==67 + withdraw, [(r["title"],r["status"]) for r in tests]
        failed=[t for t in tests if t["status"]!="passed"]
        for t in tests:
            print(t["title"], t["status"],t["duration"],t["failureMessages"][:1])
        assert all(t["title"].startswith("Fleet ") for t in failed)
        assert (run.returncode==0)==(not failed) and server.poll() is None
        if not failed:
            import sqlite3
            with sqlite3.connect(d/"state/threads.sqlite3") as db:
                rows=db.execute("""SELECT environment,child,evidence,
                    EXISTS(SELECT 1 FROM withdrawn w WHERE w.key=r.key),
                    (SELECT environment FROM ran_locally l WHERE l.key=r.key) FROM requests r""").fetchall()
                # Every slot ever granted ended: a child finished it or T3 returned it unused.
                granted=[r for r in rows if r[0] is not None]
                assert all(r[1] or r[3] for r in granted), granted
                assert len({r[1] for r in granted if r[1]})==len([r for r in granted if r[1]])
                assert {r[0] for r in granted}=={"environment-east","environment-west"}
                # Work that stayed on the laptop held nothing there.
                local=[r for r in rows if r[4] is not None]
                assert local and all(r[0] is None and r[4]=="environment-laptop" for r in local), local
                assert all("Read the repository" not in r[2] for r in rows)
        print(len(failed))
    finally:
        server.terminate()
        server.wait(timeout=5)
