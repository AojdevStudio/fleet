"""The real guard, collector and report on this machine. Machines, hosts and repositories are fictional."""

import copy
import datetime
import hashlib
import itertools
import json
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import ask
import collect
import report

AT = datetime.datetime(2026, 1, 2, 12, 0, tzinfo=datetime.timezone.utc)
COMMIT = "a" * 40


ASKED = {"hostname": "east", "since": "2026-01-02T11:54:00Z", "until": "2026-01-02T11:59:00Z"}


def verdict(status, coverage="full", **more):
    sources = [{"name": "journal", "state": "ok", "detail": "read"} if coverage == "full" else {"name": "journal", "state": "missing", "detail": "not readable"}]
    return json.dumps({"schema": "host-diagnose/v1", "status": status, "faults": [], "counts": {}, "coverage": {"state": coverage, "sources": sources},
                       "collected": {"route": "local", "runner": "east.example.test"}, "window": {"since": "2026-01-02T11:54:00.000000Z", "until": "2026-01-02T11:59:00.000000Z"}, **more})


class Readers(unittest.TestCase):
    def test_health_is_clean_only_with_full_coverage_and_a_matching_exit(self):
        def read(exit_code, output):
            return collect.read_host_diagnose(exit_code, output, ASKED)

        self.assertEqual(read(0, verdict("ok")), ("healthy", []))
        self.assertEqual(read(1, verdict("fault", faults=["oom"], counts={"oom": 2})), ("fault", ["oom x2"]))
        for exit_code, output in [(0, verdict("unknown", "none")), (0, verdict("ok", "partial")), (1, verdict("ok")), (1, verdict("fault")),
                                  (2, json.dumps({"schema": "host-diagnose/v1", "status": "error", "error": "wrong machine"}))]:
            state, findings = read(exit_code, output)
            self.assertEqual(state, "unknown", output)
            self.assertTrue(findings)
        good, gap = {"name": "journal", "state": "ok", "detail": "read"}, {"name": "journal", "state": "missing", "detail": "gone"}
        for coverage in ({"state": "full", "sources": []}, {"state": "full", "sources": [good, gap]}, {"state": "partial", "sources": [good]}):
            self.assertEqual(read(0, json.dumps(json.loads(verdict("ok")) | {"coverage": coverage}))[0], "unknown", coverage)

    def test_a_verdict_from_another_route_machine_or_window_is_unknown(self):
        good = json.loads(verdict("ok"))
        for change in ({"collected": {"route": "replay", "runner": "east"}}, {"collected": {"route": "ssh", "runner": "east"}}, {"collected": {"route": "local", "runner": "west"}},
                       {"window": {"since": "2025-11-30T11:54:00.000000Z", "until": "2025-11-30T11:59:00.000000Z"}}, {"collected": {}}, {"window": {}}):
            self.assertEqual(collect.read_host_diagnose(0, json.dumps(good | change), ASKED)[0], "unknown", change)

    def test_output_of_the_wrong_shape_is_unknown_for_every_reader(self):
        good = json.loads(verdict("ok"))
        shapes = [good | {key: value} for key in good for value in (None, [], "x", 1, {"sources": [1]})] + [None, 1, [], {"jobs": None}, {"jobs": [None]}]
        for reader, shape, code in itertools.product(("host-diagnose", "swamp-host-diagnose"), shapes, (0, 1)):
            wrapped = {"jobs": [{"steps": [{"name": "diagnose", "outputs": {"exitCode": code, "stdout": json.dumps(shape)}}]}]}
            for output in (shape, wrapped):
                state, findings = collect.interpret(reader, code, json.dumps(output), "", ASKED)
                if state == "healthy":  # only when the damaged field is one the verdict does not rest on
                    self.assertEqual({key for key in good if shape[key] != good[key]} - {"faults", "counts"}, set())
                else:
                    self.assertEqual(state, "unknown", (reader, output))
                    self.assertTrue(findings)

    def test_a_workflow_run_without_a_verdict_is_unknown(self):
        step = {"name": "diagnose", "outputs": {"exitCode": 0, "stdout": verdict("ok")}}
        self.assertEqual(collect.read_swamp_host_diagnose(0, json.dumps({"jobs": [{"steps": [step]}]}), ASKED)[0], "healthy")
        for output in ["", "{}", json.dumps({"jobs": [{"steps": []}]}), json.dumps({"jobs": [{"steps": [{"name": "diagnose"}]}]})]:
            self.assertEqual(collect.read_swamp_host_diagnose(0, output, ASKED)[0], "unknown", output)

    def test_a_program_that_refuses_to_run_is_denied_and_other_failures_are_not(self):
        refusal = json.dumps({"error": "needs an account", "code": "auth_gate_blocked"}, indent=2)
        self.assertEqual(collect.interpret("swamp-host-diagnose", 1, "", refusal, ASKED)[0], "denied")
        finished = json.dumps({"jobs": [{"steps": [{"name": "diagnose", "outputs": {"exitCode": 0, "stdout": verdict("ok")}}]}]})
        self.assertEqual(collect.interpret("swamp-host-diagnose", 0, finished, refusal, ASKED)[0], "healthy")
        for code, output, errors in ((0, "", refusal), (1, "", json.dumps({"code": "timeout"})), (1, "", "auth_gate_blocked"), (1, "", ""), (1, "", "[]")):
            self.assertEqual(collect.interpret("swamp-host-diagnose", code, output, errors, ASKED)[0], "unknown", (code, errors))

    def test_config_states_need_an_exit_code_that_fits_the_lines(self):
        ok, unread, drift = "ok      a @ east", "unknown b not read @ east", "drift   c @ east"
        expected = {(True, False, False, 0): "match", (True, True, False, 3): "unknown", (True, False, True, 1): "drift", (True, True, True, 1): "drift"}
        for has_ok, has_unread, has_drift, code in itertools.product([True, False], [True, False], [True, False], [0, 1, 2, 3, 97, 255]):
            output = "\n".join(line for line, on in [(ok, has_ok), (unread, has_unread), (drift, has_drift)] if on)
            state, findings = collect.read_config_sync(code, output, ASKED)
            self.assertEqual(state, expected.get((has_ok, has_unread, has_drift, code), "unknown"), (output, code))
            self.assertTrue(findings or state == "match")
            if has_drift:
                self.assertIn(drift, findings)


class Guard(unittest.TestCase):
    """Uses this machine's own ssh client, and connects only to a port on this machine."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.work = Path(folder.name).resolve()

    def run_guarded(self, script, guard="kernel", name="check"):
        check = {"argv": ["/bin/sh", "-c", script], "reader": "config-sync", "cwd": "/"}
        return collect.run_check(name, check, {"home": "/"}, self.work, guard)

    def test_an_ssh_call_hidden_in_a_nested_script_is_refused_and_recorded(self):
        nested = self.work / "nested.sh"
        nested.write_text("ssh -T private@example.test || echo 'unknown inner ssh failed'\ngit ls-remote git@example.test:a/b.git\nexit 3\n")
        for guard in ("path", "kernel"):
            result = self.run_guarded(f"echo 'ok a'; sh {nested}", guard, guard)
            self.assertEqual(result["ssh_attempts"], ["ssh", "ssh"], "names only, never the arguments")
            self.assertEqual(result["state"], "unknown")

    def test_the_kernel_guard_stops_an_absolute_path_and_port_22(self):
        ssh = shutil.which("ssh")
        if not ssh:
            self.skipTest("this machine has no ssh client")
        dial = f"{sys.executable} -c 'import socket;s=socket.socket();s.settimeout(5);print(\"unknown dial\", s.connect_ex((\"127.0.0.1\", 22)))'"
        result = self.run_guarded(f"echo 'ok a'; {ssh} -V || echo 'unknown ssh refused'; {dial}; exit 3")
        self.assertIn("unknown ssh refused", result["findings"])
        self.assertTrue({"unknown dial 1", "unknown dial 13"} & set(result["findings"]), result["findings"])

    def test_other_programs_and_ports_still_work(self):
        with socket.create_server(("127.0.0.1", 0)) as server:
            port = server.getsockname()[1]
            dial = f"{sys.executable} -c 'import socket;socket.create_connection((\"127.0.0.1\", {port}), 5);print(\"ok dial\")'"
            self.assertEqual(self.run_guarded(dial)["state"], "match")

    def test_a_check_at_its_limit_leaves_nothing_running(self):
        late = self.work / "late"
        with patch.object(collect, "CHECK_SECONDS", 1):
            result = self.run_guarded(f"(sleep 2; touch {late}) & wait", "path")
        self.assertEqual((result["state"], result["exit"]), ("unknown", None))
        time.sleep(1.5)
        self.assertFalse(late.exists())

    def test_a_difference_past_the_display_limit_still_counts(self):
        lines = "; ".join(f"echo 'drift {n}'" for n in range(collect.MAX_FINDINGS))
        runs = [self.run_guarded(f"echo 'ok a'; {lines}; echo '{last}'; exit 1", "path", name) for name, last in (("a", "drift x"), ("b", "drift y"), ("c", "unknown z"))]
        self.assertEqual(runs[0]["findings"], runs[1]["findings"])
        self.assertEqual(len({run["findings_sha256"] for run in runs}), 3)
        self.assertEqual([run["unread"] for run in runs], [0, 0, 1])

    def test_a_health_error_is_not_an_unread_fact_and_bad_text_still_leaves_a_result(self):
        for error in ("unknown host", "unknown \ud800"):
            output = self.work / "output.json"
            output.write_text(json.dumps({"schema": "host-diagnose/v1", "status": "error", "error": error}))
            check = {"argv": ["/bin/sh", "-c", f"cat {output}; exit 2"], "reader": "host-diagnose", "cwd": "/"}
            result = collect.run_check(f"health{len(error)}", check, ASKED, self.work, "path")
            self.assertEqual((result["state"], result["unread"], result["findings_total"]), ("unknown", 0, 1))
            json.dumps(result, ensure_ascii=False).encode()

    def test_leaving_another_fact_unread_is_a_difference(self):
        a, b = (self.run_guarded(f"echo 'ok {read}'; echo 'unknown {unread}'; exit 3", "path", read) for read, unread in ("ab", "ba"))
        self.assertEqual((a["state"], a["unread"]), (b["state"], b["unread"]))
        self.assertNotEqual(a["findings_sha256"], b["findings_sha256"])

    def test_a_check_does_not_run_when_the_guard_does_not_hold(self):
        ran = self.work / "ran"
        shims = self.work / "shims"
        collect.write_shims(shims)
        (shims / "ssh").unlink()
        env = collect.base_env()
        env["PATH"] = f"{shims}:{env['PATH']}"
        done = subprocess.run([sys.executable, collect.__file__, "--guarded", "path", str(shims), "/usr/bin/touch", str(ran)], env=env, capture_output=True, text=True)
        self.assertEqual(done.returncode, collect.GUARD_FAILED)
        self.assertFalse(ran.exists())


class Collector(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        repo = self.root / "repo"
        repo.mkdir()
        (repo / "check.sh").write_text('echo "ok      file @ $1"\nexit 0\n')
        git = ["git", "-C", str(repo), "-c", "user.name=T", "-c", "user.email=t@example.test"]
        for args in (["init", "-q"], ["add", "."], ["commit", "-qm", "check"]):
            subprocess.run([*git, *args], check=True, capture_output=True)
        commit = subprocess.run([*git, "rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
        self.plan = {
            "window_minutes": 5, "max_age_minutes": 30,
            "sources": {"settings": {"url": f"file://{repo}", "commit": commit}},
            "machines": {"east": {"hostname": socket.gethostname().split(".")[0], "workdir": str(self.root)}, "west": {"hostname": "west"}},
            "checks": {"config": {"reader": "config-sync", "argv": ["sh", "{src_settings}/check.sh", "{machine}"]}},
        }

    def test_a_run_leaves_a_receipt_the_report_accepts_and_no_files(self):
        plan = json.dumps(self.plan).encode()
        before = set(self.root.iterdir())
        receipt = collect.collect(plan, "east")
        self.assertEqual(set(self.root.iterdir()), before)
        text = f"```\n{json.dumps(receipt, indent=1)}\nreceipt-sha256: {collect.digest(receipt)}\n```"
        attempts = [{"machine": "east", "at": receipt["started"], "outcome": "answered", "receipt": "r"}]
        row = report.build_answer(plan, attempts, {"r": text}.__getitem__, collect.now())["machines"]["east"]["config"]
        self.assertEqual((row["state"], row["ssh_attempts"], row["same_as_baseline"]), ("match", [], True))
        self.assertEqual(row["ran"], "sh <work>/settings/check.sh east")

    def test_a_followed_branch_is_read_once_and_every_part_agrees_on_its_commit(self):
        source = self.plan["sources"]["settings"]
        pinned = source.pop("commit")
        branch = subprocess.run(["git", "-C", source["url"].removeprefix("file://"), "branch", "--show-current"], check=True, capture_output=True, text=True).stdout.strip()
        source["branch"] = branch
        plan = json.dumps(self.plan).encode()
        tips = collect.branch_tips(self.plan)
        self.assertEqual(tips, {"settings": pinned})
        receipt = collect.collect(plan, "east", "r1", tips)
        self.assertEqual(receipt["sources"], tips)
        text = f"{json.dumps(receipt)}\nreceipt-sha256: {collect.digest(receipt)}"
        for named, state in ((tips, "match"), ({"settings": "b" * 40}, "unknown"), ({}, "unknown"), (tips | {"other": COMMIT}, "unknown"), ({"settings": None}, "unknown")):
            entry = {"machine": "east", "at": "t", "run": "r1", "tips": named, "outcome": "answered", "receipt": "r"}
            self.assertEqual(report.build_answer(plan, [entry], {"r": text}.__getitem__, collect.now())["machines"]["east"]["config"]["state"], state, named)
        source["branch"] = "gone"
        with self.assertRaisesRegex(RuntimeError, "could not be read"):
            collect.branch_tips(self.plan)

    def test_a_source_named_twice_is_refused(self):
        self.assertEqual(collect.named_tips(["a=1", "b=2"]), {"a": "1", "b": "2"})
        with self.assertRaises(ValueError):
            collect.named_tips(["a=1", "a=2"])

    def test_a_run_never_picks_its_own_commit(self):
        for source, tips in (({"branch": "main"}, None), ({"branch": "main"}, {"settings": "main"}), ({"branch": "main", "commit": COMMIT}, {"settings": COMMIT}), ({"commit": COMMIT}, {"settings": "b" * 40})):
            plan = self.plan | {"sources": {"settings": {"url": "https://example.test/a", **source}}}
            with patch.object(collect, "fetch") as fetch, self.assertRaises(ValueError):
                collect.collect(json.dumps(plan).encode(), "east", "r1", tips)
            fetch.assert_not_called()

    def test_the_wrong_machine_runs_nothing(self):
        with patch.object(collect, "fetch") as fetch, self.assertRaises(SystemExit):
            collect.collect(json.dumps(self.plan).encode(), "west")
        fetch.assert_not_called()

    def test_a_source_that_cannot_be_fetched_runs_no_check_and_says_so(self):
        self.plan["sources"]["settings"]["commit"] = COMMIT
        with patch.object(collect, "run_check") as run_check, self.assertRaisesRegex(SystemExit, "settings failed.*No check ran"):
            collect.collect(json.dumps(self.plan).encode(), "east")
        run_check.assert_not_called()

    def test_a_source_over_ssh_is_refused(self):
        for url in ("git@example.test:a/b.git", "ssh://example.test/a"):
            with self.assertRaises(ValueError):
                collect.fetch("settings", {"url": url}, COMMIT, self.root)
            with self.assertRaises(ValueError):
                collect.branch_tips({"sources": {"settings": {"url": url, "branch": "main"}}})


class Answers(unittest.TestCase):
    PLAN = {
        "window_minutes": 5, "max_age_minutes": 30,
        "sources": {"settings": {"url": "https://example.test/a", "commit": COMMIT}},
        "machines": {"east": {"hostname": "east"}, "west": {"hostname": "west"}},
        "checks": {"health": {"reader": "swamp-host-diagnose"}, "config": {"reader": "config-sync"}},
    }
    BYTES = json.dumps(PLAN).encode()

    def receipt(self, ended=AT, **checks):
        def check(state, findings=(), attempts=()):
            run = {"state": state, "findings": list(findings), "findings_total": len(findings), "unread": 0, "findings_sha256": "f" * 64,
                   "argv": ["check"], "exit": 1 if findings else 0, "ended": collect.stamp(ended)}
            return {**run, "guard": "kernel", "ssh_attempts": list(attempts), "baseline": dict(run)}

        states = {"health": check("healthy"), "config": check("match")} | {name: check(*value) for name, value in checks.items()}
        return {"schema": collect.SCHEMA, "run": "r1", "machine": "east", "hostname": "east", "collector_sha256": hashlib.sha256(Path(collect.__file__).read_bytes()).hexdigest(), "plan_sha256": hashlib.sha256(self.BYTES).hexdigest(),
                "sources": {"settings": COMMIT}, "checks": states}

    def ask(self, receipt=None, text=None, before=(), after=()):
        text = text or f"{json.dumps(receipt)}\nreceipt-sha256: {collect.digest(receipt)}\n"
        answered = {"machine": "east", "at": "2026-01-02T11:59:00Z", "outcome": "answered", "receipt": "r"}
        return report.build_answer(self.BYTES, [*before, answered, *after], {"r": text}.__getitem__, AT)["machines"]

    def states(self, *args, **kwargs):
        return {name: row["state"] for name, row in self.ask(*args, **kwargs)["east"].items()}

    def test_a_good_receipt_answers_and_a_machine_never_asked_is_unknown(self):
        machines = self.ask(self.receipt(config=("drift", ["drift a"])))
        self.assertEqual([row["state"] for row in machines["east"].values()], ["healthy", "drift"])
        self.assertEqual({row["state"] for row in machines["west"].values()}, {"unknown"})

    def test_a_denial_is_final_in_any_order(self):
        denied = {"machine": "east", "at": "2026-01-02T11:58:00Z", "outcome": "denied", "detail": "the machine refused"}
        for where in ({"before": [denied]}, {"after": [denied]}):
            self.assertEqual(self.states(self.receipt(), **where), {"health": "denied", "config": "denied"})

    def test_a_machine_that_did_not_answer_last_is_unavailable_not_its_old_answer(self):
        gone = {"machine": "east", "at": "2026-01-02T12:00:00Z", "outcome": "unavailable", "detail": "no reply"}
        self.assertEqual(set(self.states(self.receipt(), after=[gone]).values()), {"unavailable"})

    def test_age_is_checked_at_the_edge_and_the_old_state_is_named(self):
        limit = datetime.timedelta(minutes=30)
        second = datetime.timedelta(seconds=1)
        self.assertEqual(self.states(self.receipt(AT - limit))["health"], "healthy")
        row = self.ask(self.receipt(AT - limit - second))["east"]["health"]
        self.assertEqual((row["state"], row["detail"]), ("stale", "was healthy 30 minutes ago"))
        self.assertEqual(self.states(self.receipt(AT + datetime.timedelta(minutes=5)))["health"], "unknown")

    def test_a_clean_result_that_tried_ssh_is_not_clean(self):
        self.assertEqual(self.states(self.receipt(health=("healthy", [], ["ssh west"])))["health"], "unknown")
        self.assertEqual(self.states(self.receipt(config=("drift", ["drift a"], ["ssh west"])))["config"], "drift")

    def test_the_answer_says_which_ssh_calls_its_count_covers(self):
        for count, text in ((0, "0 SSH calls recorded through PATH."), (19, "19 SSH calls recorded"), (collect.MAX_FINDINGS, "20 or more SSH calls recorded")):
            answer = {"at": "t", "plan_sha256": "p", "machines": self.ask(self.receipt(config=("drift", ["drift a"], ["ssh"] * count)))}
            self.assertIn(text, report.markdown(answer))

    def test_a_receipt_from_another_run_is_unknown_when_the_attempt_names_its_run(self):
        good = self.receipt()
        text = f"{json.dumps(good)}\nreceipt-sha256: {collect.digest(good)}"
        for run, state in (("r1", "healthy"), ("r2", "unknown"), ("", "unknown")):
            entry = {"machine": "east", "at": "t", "run": run, "outcome": "answered", "receipt": "r"}
            self.assertEqual(report.build_answer(self.BYTES, [entry], {"r": text}.__getitem__, AT)["machines"]["east"]["health"]["state"], state)

    def test_a_receipt_from_another_collector_is_unknown(self):
        self.assertEqual(set(self.states(self.receipt() | {"collector_sha256": "0" * 64}).values()), {"unknown"})

    def test_a_changed_or_foreign_receipt_is_unknown(self):
        good = self.receipt()
        text = f"{json.dumps(good)}\nreceipt-sha256: {collect.digest(good)}"
        self.assertEqual(self.states(text=text.replace(", ", ",\n"))["health"], "healthy")
        for changed in (text.replace('["check"]', '["other"]', 1), text.split("receipt-sha256")[0], "I could not run it.", "receipt-sha256: "):
            self.assertEqual(set(self.states(text=changed).values()), {"unknown"}, changed)
        for key, value in {"machine": "west", "hostname": "west", "plan_sha256": "0", "collector_sha256": "0", "sources": {"settings": "b" * 40}, "checks": {}, "schema": "other"}.items():
            foreign = copy.deepcopy(good) | {key: value}
            self.assertEqual(set(self.states(foreign).values()), {"unknown"}, key)

    def test_a_run_that_contradicts_itself_is_unknown_in_the_check_and_in_its_baseline(self):
        changes = [{"exit": 3}, {"findings_total": 1}, {"findings": ["drift a"]}, {"findings": ["drift a"], "findings_total": 1}, {"unread": 1}, {"state": "perfect"}, {"state": "drift"}]
        for change, baseline in itertools.product(changes, (False, True)):
            receipt = self.receipt()
            check = receipt["checks"]["config"]
            (check["baseline"] if baseline else check).update(change)
            self.assertEqual(self.states(receipt), {"health": "healthy", "config": "unknown"}, (change, baseline))

    def test_a_receipt_with_any_field_missing_or_emptied_is_unknown_and_never_stops_the_report(self):
        fields = [(key,) for key in self.receipt() if key != "run"]  # asked by hand, a receipt needs no run id
        fields += [("checks", "config", key) for key in self.receipt()["checks"]["config"]] + [("checks", "config", "baseline", key) for key in ("state", "findings", "exit", "unread")]
        for path, damage in itertools.product(fields, ("drop", None)):
            receipt = self.receipt()
            parent = receipt
            for key in path[:-1]:
                parent = parent[key]
            if damage == "drop":
                del parent[path[-1]]
            else:
                parent[path[-1]] = None
            states = self.states(receipt)
            self.assertEqual(states["config"], "unknown", (path, damage))
            self.assertEqual(states["health"], "healthy" if len(path) > 1 else "unknown", (path, damage))

    def test_the_table_says_when_facts_were_only_left_unread(self):
        for total, text in ((1, "| **healthy** | **unknown**, nothing found, 1 not read |"), (2, "| **healthy** | **unknown** |")):
            receipt = self.receipt(config=("unknown", ["unknown push not read", "the check did not finish"][:total]))
            receipt["checks"]["config"] |= {"unread": 1, "exit": 3}
            answer = {"at": "t", "plan_sha256": "p", "machines": self.ask(receipt)}
            self.assertIn(f"| east {text}", report.markdown(answer))
        receipt = self.receipt(AT + datetime.timedelta(minutes=10), config=("unknown", ["unknown push not read"]))
        receipt["checks"]["config"] |= {"unread": 1, "exit": 3}
        self.assertNotIn("nothing found", report.markdown({"at": "t", "plan_sha256": "p", "machines": self.ask(receipt)}))
        for name, finding, code in (("config", "unknown push not read", 2), ("config", "the check did not finish", 3), ("health", "unknown host", 3)):
            receipt = self.receipt(**{name: ("unknown", [finding])})
            receipt["checks"][name] |= {"unread": 1, "exit": code}
            self.assertNotIn("nothing found", report.markdown({"at": "t", "plan_sha256": "p", "machines": self.ask(receipt)}), (name, finding, code))

    def test_any_difference_from_the_baseline_is_named(self):
        self.assertTrue(self.ask(self.receipt())["east"]["config"]["same_as_baseline"])
        for key, value in (("state", "healthy"), ("findings_sha256", "e" * 64)):
            receipt = self.receipt()
            receipt["checks"]["config"]["baseline"][key] = value
            self.assertFalse(self.ask(receipt)["east"]["config"]["same_as_baseline"], key)

    def test_a_healthy_baseline_never_replaces_a_denied_check(self):
        receipt = self.receipt(health=("denied", ["the program refused"]))
        receipt["checks"]["health"]["baseline"] = self.receipt()["checks"]["health"]["baseline"]
        row = self.ask(receipt)["east"]["health"]
        self.assertEqual((row["state"], row["baseline"], row["same_as_baseline"]), ("denied", "healthy", False))

    def test_a_denied_check_stays_denied_whatever_comes_later(self):
        def text(receipt):
            return f"{json.dumps(receipt)}\nreceipt-sha256: {collect.digest(receipt)}"

        first = {"machine": "east", "at": "t", "outcome": "answered", "receipt": "denied"}
        for minutes in (-120, 0, 3, 600):  # an old receipt, a fresh one, and two from a machine whose clock is ahead
            denied = self.receipt(AT + datetime.timedelta(minutes=minutes), health=("denied", ["the first refusal"]))
            denied["checks"]["health"]["baseline"] = self.receipt()["checks"]["health"]["baseline"]
            replies = {"denied": text(denied), "good": text(self.receipt()), "again": text(self.receipt(health=("denied", ["another refusal"])))}
            for later, config in (({"outcome": "answered", "receipt": "good"}, "match"), ({"outcome": "answered", "receipt": "again"}, "match"),
                                  ({"outcome": "unavailable", "detail": "gone"}, "unavailable"), ({"outcome": "answered", "receipt": "lost"}, "unknown")):
                last = {"machine": "east", "at": "t", **later}
                for entries in ([first, last], [first, last, last]):
                    rows = report.build_answer(self.BYTES, entries, replies.__getitem__, AT)["machines"]["east"]
                    self.assertEqual((rows["health"]["state"], rows["config"]["state"]), ("denied", config), (minutes, later))
                    self.assertEqual((rows["health"]["detail"], rows["health"]["baseline"]), ("the first refusal. A later attempt was ignored.", "healthy"))

    def test_a_missing_reply_is_unknown_there_and_leaves_other_machines_and_denials_alone(self):
        def missing(name):
            raise FileNotFoundError(name)

        entries = [{"machine": "east", "at": "t", "outcome": "answered", "receipt": "gone"}, {"machine": "west", "at": "t", "outcome": "denied", "detail": "refused"},
                   {"machine": "west", "at": "t", "outcome": "answered", "receipt": "gone"}]
        machines = report.build_answer(self.BYTES, entries, missing, AT)["machines"]
        self.assertEqual([machines[name]["health"]["state"] for name in ("east", "west")], ["unknown", "denied"])

    def test_an_unplanned_machine_or_outcome_stops_the_report(self):
        for entry in ({"machine": "north", "outcome": "denied"}, {"machine": "east", "outcome": "retried over ssh"}):
            with self.assertRaises(ValueError):
                report.build_answer(self.BYTES, [entry], None, AT)


class Followed(unittest.TestCase):
    """Reports about a source that follows a branch."""

    A, B = "a" * 40, "b" * 40
    PLAN = Answers.PLAN | {
        "sources": {"live-settings": {"url": "https://example.test/a", "branch": "main"}},
        "checks": {"health": {"reader": "host-diagnose", "argv": ["health"]}, "config": {"reader": "config-sync", "argv": ["{src_live_settings}/check"]}},
    }
    BYTES = json.dumps(PLAN).encode()

    def report(self, *asked):
        """Each `asked` is (machine, tip, checks, extra attempt fields)."""
        texts, attempts = {}, []
        for n, (machine, tip, checks, extra) in enumerate(asked):
            receipt = Answers.receipt(Answers(), **checks) | {"machine": machine, "hostname": machine, "plan_sha256": hashlib.sha256(self.BYTES).hexdigest(), "sources": {"live-settings": tip}}
            texts[str(n)] = f"{json.dumps(receipt)}\nreceipt-sha256: {collect.digest(receipt)}"
            attempts.append({"machine": machine, "at": "t", "tips": {"live-settings": tip}, "outcome": "answered", "receipt": str(n), **extra})
        return report.build_answer(self.BYTES, attempts, texts.__getitem__, AT)

    def states(self, answer):
        return {machine: tuple(row["state"] for row in checks.values()) for machine, checks in answer["machines"].items()}

    def test_one_report_holds_one_commit_and_names_it(self):
        answer = self.report(("east", self.A, {}, {}), ("west", self.B, {}, {}))
        self.assertEqual(self.states(answer), {"east": ("healthy", "match"), "west": ("unknown", "unknown")})
        self.assertEqual(answer["sources"], {"live-settings": self.A})
        self.assertIn("compared with live-settings aaaaaaaa.", report.markdown(answer))
        denied = self.report(("east", self.A, {}, {}), ("west", self.B, {"health": ("denied", ["it refused"])}, {}))
        self.assertEqual(self.states(denied)["west"], ("denied", "unknown"))

    def test_drift_beside_a_branch_that_moved_is_unknown_and_nothing_else_changes(self):
        drift, moved = {"config": ("drift", ["drift a"])}, {"moved": {"live-settings": "the branch moved"}}
        self.assertEqual(self.states(self.report(("east", self.A, drift, {"moved": {}})))["east"], ("healthy", "drift"))
        unchecked = self.report(("east", self.A, drift, {}))
        self.assertEqual(self.states(unchecked)["east"], ("healthy", "unknown"), "no word about the branch is not a branch that stood still")
        self.assertIn("nobody looked", unchecked["machines"]["east"]["config"]["detail"])
        answer = self.report(("east", self.A, drift, moved), ("west", self.A, {"health": ("fault", ["oom x1"])}, moved))
        self.assertEqual(self.states(answer), {"east": ("healthy", "unknown"), "west": ("fault", "match")})
        self.assertEqual(answer["machines"]["east"]["config"]["detail"], "the branch moved. It had read drift: drift a")

    def test_the_asker_looks_again_after_the_run(self):
        for later, reason in (([{"s": self.A}], None), ([{"s": self.B}], "moved from aaaaaaaa to bbbbbbbb"), (RuntimeError("gone"), "could not be read again")):
            with patch.object(ask, "branch_tips", side_effect=later):
                moved = ask.moves({}, {"s": self.A})
            self.assertEqual(set(moved), {"s"} if reason else set())
            self.assertIn(reason or "", moved.get("s", ""))


class Ask(unittest.TestCase):
    """A stand-in `t3` plays the dispatcher. Nothing leaves this machine."""

    PLAN = Answers.PLAN | {
        "machines": {"east": {"hostname": socket.gethostname().split(".")[0], "route": {"environmentId": "e1"}}, "west": {"hostname": "west", "route": {"environmentId": "e2", "projectId": "p2"}},
                     "far": {"hostname": "far", "route": {"via": "west", "environmentId": "e3"}}},
        "dispatch": {"here": "east", "project": "p", "provider": "x", "model": "m", "options": {"level": "low"}, "seconds": 90},
    }
    BYTES = json.dumps(PLAN).encode()

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        (self.root / "bin").mkdir()
        (self.root / "plan.json").write_bytes(self.BYTES)

    def receipt(self, machine, run="RUN", **checks):
        host = self.PLAN["machines"][machine]["hostname"]
        receipt = Answers.receipt(Answers(), ended=collect.now(), **checks) | {"run": run, "machine": machine, "hostname": host, "plan_sha256": hashlib.sha256(self.BYTES).hexdigest()}
        return f"{json.dumps(receipt)}\nreceipt-sha256: {collect.digest(receipt)}\n"

    def run_ask(self, reply, exit_code=0):
        (self.root / "reply").write_text(reply if isinstance(reply, str) else json.dumps({"threadId": "d1", "output": {"replies": reply}}))
        stub = self.root / "bin/t3"
        stub.write_text(f"#!/bin/sh\necho call >> '{self.root}/calls'\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done > '{self.root}/args'\ncat '{self.root}/reply'\nexit {exit_code}\n")
        stub.chmod(0o755)
        run = Path(tempfile.mkdtemp(dir=self.root))
        here = lambda plan_file, machine, run_id, tips: self.entry(machine, text=self.receipt(machine, run_id))
        with patch.dict("os.environ", {"PATH": f"{self.root}/bin:/usr/bin:/bin"}), patch.object(ask, "read_here", here), patch.object(ask, "build_answer", self.with_fixed_run):
            answer = ask.ask(self.root / "plan.json", "plan-url", COMMIT, run)
        self.assertEqual((self.root / "calls").read_text(), "call\n", "one dispatcher, never a second")
        (self.root / "calls").unlink()
        return answer

    @staticmethod
    def with_fixed_run(plan, attempts, receipts, at):
        """The dispatcher's replies in these tests carry the id "RUN". This machine's own carries the real one."""
        fixed = [a | {"run": "RUN"} if a["machine"] != "east" else a for a in attempts]
        return report.build_answer(plan, fixed, receipts, at)

    def entry(self, machine, outcome="answered", text=None):
        return {"machine": machine, "outcome": outcome, "thread": f"t-{machine}", "text": self.receipt(machine) if text is None else text}

    def states(self, *args, **kwargs):
        return {machine: checks["health"]["state"] for machine, checks in self.run_ask(*args, **kwargs)["machines"].items()}

    def test_one_dispatcher_brings_back_every_machine_with_its_evidence(self):
        answer = self.run_ask([self.entry("west"), self.entry("far")])
        self.assertEqual({m: c["health"]["state"] for m, c in answer["machines"].items()}, {"east": "healthy", "west": "healthy", "far": "healthy"})
        self.assertEqual((answer["dispatcher"], set(answer["replies"])), ("d1", {"east-1.txt", "west-1.txt", "far-1.txt"}))
        args = (self.root / "args").read_text().split("\0")
        self.assertEqual((args[args.index("--option") + 1], args[args.index("--provider") + 1]), ("level=low", "x"))
        text = args[-2]
        self.assertEqual(text.count(f"{answer['run']}\nEOS"), 2, "every machine is told this run's id")
        self.assertEqual([line for line in text.splitlines() if " BEGIN " in line], [f"{ask.LINE} BEGIN west", f"{ask.LINE} BEGIN far"], "the asking machine is not sent to itself")
        far = text.split("BEGIN far")[1]
        self.assertLess(far.index('"e2"'), far.index("You are a relay"), "the relay machine is asked first")
        self.assertIn('"e3"', far)

    def test_every_way_the_dispatch_can_go_wrong_leaves_a_named_state(self):
        west, far = self.entry("west"), self.entry("far")
        changed = self.entry("far", text=self.receipt("far").replace('"healthy"', '"fault"', 1))
        for reply, expected in (
            ([west], ("healthy", "unavailable")),
            ([west, self.entry("far", "denied", "refused")], ("healthy", "denied")),
            ([west, self.entry("far", "unavailable", "offline")], ("healthy", "unavailable")),
            ([west, far, far], ("healthy", "unavailable")),
            ([west, self.entry("far", "denied", "refused"), far], ("healthy", "denied")),
            ([west, changed], ("healthy", "unknown")),
            ([west, self.entry("far", text=self.receipt("far", "an earlier run"))], ("healthy", "unknown")),
            ([west, self.entry("far", text=self.receipt("far", health=("denied", ["it refused"]))), far], ("healthy", "denied")),
            ([west, self.entry("far", text="FLEET-READ-DENIED\nno")], ("healthy", "denied")),
            ([west, self.entry("far", text="Error: permission denied for this environment")], ("healthy", "denied")),
            ([west, self.entry("far", ["answered"])], ("healthy", "unavailable")),
            ([west, self.entry("far") | {"text": None}], ("healthy", "unavailable")),
            ('{"output": {"replies": null}}', ("unavailable", "unavailable")),
            ('{"output": {"replies": "far"}}', ("unavailable", "unavailable")),
            ([west, self.entry("far", text="I could not run it.")], ("healthy", "unknown")),
            ([west, self.entry("far", text=west["text"])], ("healthy", "unknown")),
            ([west, self.entry("far", "fine")], ("healthy", "unavailable")),
            ([west, self.entry("north", text="x"), None, 3], ("healthy", "unavailable")),
            ([], ("unavailable", "unavailable")),
            ("not json", ("unavailable", "unavailable")),
            ('{"output": null}', ("unavailable", "unavailable")),
        ):
            self.assertEqual(self.states(reply), {"east": "healthy", "west": expected[0], "far": expected[1]}, reply)
        self.assertEqual(self.states("server is down", 1), {"east": "healthy", "west": "unavailable", "far": "unavailable"})
        # A failed dispatcher's answers are not used, but a refusal in any of its replies is.
        for refusal in (self.entry("far", "denied", "refused"), self.entry("far", text="FLEET-READ-DENIED\nno"), self.entry("far", text="```text\nFLEET-READ-DENIED\nno\n```"),
                        self.entry("far", text=f"The machine said:\n\n```text\n**FLEET-READ-DENIED**\n```\n{self.receipt('far')}"),
                        self.entry("far", text=f"- __FLEET-READ-DENIED__ by the machine\n{self.receipt('far')}"),
                        self.entry("far", "unavailable", "FLEET-READ-DENIED\nPermission denied"), self.entry("far", "unavailable", "Error: permission denied"),
                        self.entry("far", text=f"FLEET-READ-DENIED\n{self.receipt('far')}"), self.entry("far", "denied") | {"text": None},
                        self.entry("far", text=self.receipt("far", health=("denied", ["it refused"])))):
            self.assertEqual(self.states([west, refusal], 1), {"east": "healthy", "west": "unavailable", "far": "denied"}, refusal)
            self.assertEqual(self.states([west, refusal, self.entry("far")]), {"east": "healthy", "west": "healthy", "far": "denied"}, refusal)

    def test_two_replies_keep_a_checks_denial_and_nothing_else(self):
        answer = self.run_ask([self.entry("west"), self.entry("far", text=self.receipt("far", health=("denied", ["it refused"]))), self.entry("far")])
        self.assertEqual({name: row["state"] for name, row in answer["machines"]["far"].items()}, {"health": "denied", "config": "unavailable"})

    def test_every_machine_is_told_the_same_branch_tip(self):
        plan = self.PLAN | {"sources": {"settings": {"url": "https://example.test/a", "branch": "main"}}}
        (self.root / "follow.json").write_text(json.dumps(plan))
        told = []
        with (patch.object(ask, "branch_tips", return_value={"settings": COMMIT}) as look_up, patch.object(ask, "dispatch", return_value=("", [], None)) as dispatch,
              patch.object(ask, "read_here", side_effect=lambda plan_file, machine, run, tips: told.append(tips) or self.entry(machine))):
            answer = ask.ask(self.root / "follow.json", "plan-url", COMMIT, Path(tempfile.mkdtemp(dir=self.root)))
        self.assertEqual(look_up.call_count, 2, "before the run and after it")
        self.assertEqual((told, answer["sources"]), ([{"settings": COMMIT}], {"settings": COMMIT}))
        self.assertEqual(dispatch.call_args.args[1].count(f" settings={COMMIT}\nEOS"), 2)
        self.assertEqual({a["tips"]["settings"] for a in answer["attempts"]}, {COMMIT})

    def test_a_branch_that_moves_during_the_run_reaches_the_answer(self):
        plan = self.PLAN | {"sources": {"settings": {"url": "https://example.test/a", "branch": "main"}}, "checks": {"health": {"reader": "host-diagnose", "argv": ["h"]}, "config": {"reader": "config-sync", "argv": ["{src_settings}/x"]}}}
        plan["machines"] = {"east": plan["machines"]["east"]}
        (self.root / "follow.json").write_text(json.dumps(plan))
        sha = hashlib.sha256((self.root / "follow.json").read_bytes()).hexdigest()

        def here(plan_file, machine, run, tips):
            receipt = Answers.receipt(Answers(), ended=collect.now(), config=("drift", ["drift a"])) | {"run": run, "hostname": plan["machines"]["east"]["hostname"], "plan_sha256": sha, "sources": tips}
            return self.entry(machine, text=f"{json.dumps(receipt)}\nreceipt-sha256: {collect.digest(receipt)}")

        for later, state in ((COMMIT, "drift"), ("b" * 40, "unknown")):
            with (patch.object(ask, "branch_tips", side_effect=[{"settings": COMMIT}, {"settings": later}]), patch.object(ask, "dispatch", return_value=("", [], None)),
                  patch.object(ask, "read_here", side_effect=here)):
                answer = ask.ask(self.root / "follow.json", "plan-url", COMMIT, Path(tempfile.mkdtemp(dir=self.root)))
            self.assertEqual({name: row["state"] for name, row in answer["machines"]["east"].items()}, {"health": "healthy", "config": state})

    def test_two_runs_never_share_an_id(self):
        with patch.object(ask, "now", return_value=AT):  # not even in the same second
            self.assertNotEqual(self.run_ask([])["run"], self.run_ask([])["run"])

    def test_the_wrong_asking_machine_asks_nobody(self):
        plan = self.PLAN | {"machines": self.PLAN["machines"] | {"east": {"hostname": "somewhere-else"}}}
        (self.root / "wrong.json").write_text(json.dumps(plan))
        with patch.object(ask, "dispatch") as dispatch, patch.object(ask, "read_here") as read_here, self.assertRaisesRegex(ValueError, "Nothing was asked"):
            ask.ask(self.root / "wrong.json", "plan-url", COMMIT, Path(tempfile.mkdtemp(dir=self.root)))
        dispatch.assert_not_called()
        read_here.assert_not_called()

    def test_this_machines_own_failure_is_unavailable(self):
        reply = ask.read_here(self.root / "plan.json", "west", "RUN", {})
        self.assertEqual(reply["outcome"], "unavailable")
        self.assertIn("Nothing ran", reply["text"])

    def test_a_dispatcher_that_hangs_or_is_missing_is_unavailable(self):
        for error in (subprocess.TimeoutExpired("t3", 1), FileNotFoundError("t3")):
            with patch.object(ask.subprocess, "run", side_effect=error):
                thread, replies, problem = ask.dispatch(self.PLAN, "text", self.root / "schema")
            attempts = ask.record(["west"], replies, problem, {"at": "t", "run": "r", "tips": {}}, None)
            self.assertEqual((attempts[0]["outcome"], attempts[0]["detail"]), ("unavailable", problem))

    def test_a_used_run_folder_or_an_odd_machine_name_sends_nothing(self):
        plan = self.PLAN | {"machines": self.PLAN["machines"] | {"we\nst": {}}}
        (self.root / "odd.json").write_text(json.dumps(plan))
        empty = Path(tempfile.mkdtemp(dir=self.root))
        with patch.object(ask, "dispatch") as dispatch, patch.object(ask, "read_here") as read_here:
            for plan_file, folder in ((self.root / "plan.json", self.root), (self.root / "odd.json", empty)):
                with self.assertRaises(ValueError):
                    ask.ask(plan_file, "plan-url", COMMIT, folder)
        dispatch.assert_not_called()
        read_here.assert_not_called()


class Task(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        (self.home / ".bun/bin").mkdir(parents=True)
        for name in ("gh", "python3"):  # stand-ins, first on the PATH the task sets
            stub = self.home / ".bun/bin" / name
            stub.write_text(f"#!/bin/sh\nfor a in {name} \"$@\"; do printf '%s\\n' \"$a\" >> \"$HOME/calls\"; done\n")
            stub.chmod(0o755)

    def test_the_task_passes_every_value_as_plain_text(self):
        hostile = "a b'; touch \"$HOME/ran\"; $(touch $HOME/ran) `touch $HOME/ran` #"
        workdir = self.home / hostile.replace("/", "_")
        workdir.mkdir()
        text = report.task({"sources": {}, "machines": {hostile: {"workdir": str(workdir)}}}, hostile, hostile, hostile, hostile)
        script = text.split("<<'EOS'\n")[1].split("\nEOS\n")[0]
        subprocess.run(["/bin/sh"], input=script, text=True, check=True, env={"HOME": str(self.home), "PATH": "/usr/bin:/bin"})
        self.assertFalse((self.home / "ran").exists())
        calls = (self.home / "calls").read_text().splitlines()
        self.assertEqual(calls.count(hostile), 3, "the plan address, the machine name and the run id")
        self.assertTrue(any(call.endswith(f"?ref={hostile}") for call in calls))
        self.assertEqual(list(workdir.iterdir()), [])

    def test_a_value_that_could_end_the_script_early_is_refused(self):
        plan = {"sources": {}, "machines": {"east": {}, "ea\nst": {}, "west": {"workdir": "/tmp\nEOS\nid"}}}
        for args in (("ea\nst", COMMIT, "url"), ("east", "a\nEOS", "url"), ("east", COMMIT, "url\nEOS\nid"), ("west", COMMIT, "url"), ("east", COMMIT, "url", "r\nEOS")):
            with self.assertRaises(ValueError):
                report.task(plan, *args)


if __name__ == "__main__":
    unittest.main()
