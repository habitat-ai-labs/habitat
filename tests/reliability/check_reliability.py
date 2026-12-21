"""End-to-end checks of what Habitat promises when things go wrong.

Runs the `habitat` binary against a local fake model provider (an
OpenAI-compatible server on 127.0.0.1) and checks, for each case, what the
agent did and what Habitat reports:

- an answer that takes spending past the budget is kept, its actions are not
  run, and the agent is blocked until a person gives it more;
- calls whose provider reports no cost are counted at the default price, not
  at $0;
- an agent that says it is done without what its checks ask for is not done;
- the owner is told when an agent finishes, is blocked or will try again;
- an agent reads a granted git repository at another commit without
  checking it out;
- a run that is killed midway is run again by the daemon;
- a provider that is down is tried again within the run; if it stays down the
  agent waits to try again (not "working" forever), the daemon leaves it until
  its time, and a later run resumes without repeating finished work.

With HABITAT_RELIABILITY_VM_IMAGES set to a folder with the VM image
(vmlinuz, boot.cpio.gz, rootfs.img), it also reviews the example shop with
its tests run in VMs, which needs QEMU.

Usage: python tests/reliability/check_reliability.py [path/to/habitat]
(default: target/debug/habitat). Exits 1 if any check fails.
"""

import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CLI = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target" / "debug" / "habitat"
if os.name == "nt" and not CLI.suffix:
    CLI = CLI.with_suffix(".exe")

calls = []
replies = []
# Replies for the agent whose first messages hold the key, for agents that
# run side by side; the rest come from `replies`, in order.
routes = {}
failed = []


class FakeProvider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send_json(self, status, obj):
        body = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.send_json(200, {"data": [{"id": "fixture", "context_length": 16000}]})

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        calls.append(request)
        start = json.dumps(request.get("messages", [])[:2])
        queue = next((q for key, q in routes.items() if key in start and q), replies)
        if not queue:
            return self.send_json(400, {"error": {"message": "fixture: no reply left"}})
        tool, args, cost = queue.pop(0)
        if tool == "hang":
            time.sleep(15)
            return self.send_json(503, {"error": {"message": "fixture: too late"}})
        if tool == "503":
            return self.send_json(503, {"error": {"message": "fixture: provider down"}})
        usage = {"prompt_tokens": 120, "completion_tokens": 35}
        if cost is not None:
            usage["cost"] = cost
        call = {"id": f"call_{len(calls)}", "type": "function",
                "function": {"name": tool, "arguments": json.dumps(args)}}
        message = {"role": "assistant", "content": None, "tool_calls": [call]}
        self.send_json(200, {"model": "fixture", "usage": usage, "choices": [
            {"index": 0, "message": message, "finish_reason": "tool_calls"}]})


def check(what, ok, detail=""):
    print(("ok    " if ok else "FAIL  ") + what)
    if not ok:
        failed.append(what)
        if detail:
            print("      " + detail.replace("\n", "\n      "))


def check_review_progress(home, server):
    replies.clear()
    repo = home / "shop"
    cfg = repo / ".habitat" / "review"
    cfg.mkdir(parents=True)
    env = {k: v for k, v in os.environ.items() if k.upper() in
           {"PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT"}}
    env.update(HOME=str(home), USERPROFILE=str(home), TEMP=str(home), TMP=str(home),
               HABITAT_HOME=str(home / "lab"), HABITAT_RETRY_DELAYS="0,0",
               OPENAI_API_KEY="fake", OPENAI_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1",
               NO_PROXY="*")

    def git(*args):
        return subprocess.check_output(["git", "-c", "user.name=test", "-c", "user.email=t@t",
                                        "-c", "commit.gpgsign=false", *args],
                                       cwd=repo, env=env, text=True).strip()

    git("init", "-q", "-b", "main")
    (cfg / "review.toml").write_text("""
mind = "openai/fixture"
privacy = "none"
budget_usd = 0.50
[budget]
strategy = "adaptive"
pause_after_incomplete = 2
initial_per_agent_usd = 0.08
extension_usd = 0.04
reserve_verifier_usd = 0.08
reserve_fixer_usd = 0.06
[[reviewers]]
name = "rules"
instructions = "rules.md"
[[reviewers]]
name = "other"
instructions = "other.md"
[fixer]
enabled = false
""", encoding="utf-8")
    (cfg / "rules.md").write_text("review-first", encoding="utf-8")
    (cfg / "other.md").write_text("review-second", encoding="utf-8")
    git("add", ".")
    git("commit", "-qm", "base")
    base = git("rev-parse", "HEAD")
    git("switch", "-qc", "feature")
    (repo / "price.py").write_text("price = 0\n", encoding="utf-8")
    git("add", ".")
    git("commit", "-qm", "price")
    head = git("rev-parse", "HEAD")
    done = ("finish", {"summary": "Done"}, 0.001)

    def export(items, cost=0.001):
        return ("file__write", {"path": "findings.json",
                                "content": json.dumps({"findings": items})}, cost)

    def run(first, second, status, *args, verifier=None):
        routes.clear()
        calls.clear()
        routes.update({"review-first": first, "review-second": second})
        if verifier:
            routes["You check what other reviewers found"] = verifier
        out = Path(env["HABITAT_HOME"]) / "output"
        proc = subprocess.run([str(CLI), "review", "--repo", str(repo), "--out", str(out), *args],
                              cwd=home, env=env, text=True, encoding="utf-8", capture_output=True, timeout=120)
        log = proc.stdout + proc.stderr
        if proc.returncode != status:
            raise AssertionError(log)
        return json.loads((out / "review.json").read_text(encoding="utf-8")), log

    local = ("--base", "main", "--head", "feature")
    read = ("file__read", {"path": "diff.patch"}, 0.03)
    data, log = run([read, export([], 0.06), done], [read, export([], 0.06), done], 0, *local)
    check("concurrent extensions charge each answer once",
          log.count("extended review budget") == 2 and len(calls) == 6
          and abs(data["spent_usd"] - 0.182) < 0.000001, log)
    searches = [("repo__grep", {"pattern": f"nothing_{i}", "rev": head}, 0.001) for i in range(15)]
    data, log = run(searches, [export([]), done], 3, *local, "--budget", "0.49")
    check("changing empty searches hit the no-progress guard",
          len(searches) == 3 and "without new evidence" in json.dumps(data), log)

    # A real local git repo and two fresh runner homes. Only cache data and
    # the simulated bot comment cross the boundary.
    fake = home / ("gh.exe" if os.name == "nt" else "gh")
    subprocess.run(["rustc", "--edition=2024", str(Path(__file__).with_name("fake_gh.rs").resolve()),
                    "-o", str(fake)], check=True, cwd=home)
    env["PATH"] = str(home) + os.pathsep + env["PATH"]
    git("remote", "add", "origin", "git@github.com:fixture/shop.git")
    pr = dict(number=42, user={"id": 101}, head={"sha": head}, base={"sha": base}, state="open")
    state = repo / ".git"
    (state / "pr.json").write_text(json.dumps(pr), encoding="utf-8")
    (state / "pages.json").write_text("[[]]", encoding="utf-8")
    event = home / "event.json"
    event.write_text(json.dumps({"pull_request": pr}), encoding="utf-8")
    cache = home / "progress.json"
    env.update(GITHUB_EVENT_PATH=str(event), GITHUB_REPOSITORY="fixture/shop",
               GITHUB_EVENT_NAME="pull_request_target", GITHUB_ACTIONS="true",
               HABITAT_REVIEW_PROGRESS=str(cache), HABITAT_HOME=str(home / "runner1"))
    ci = ("--pr", "42", "--incremental", "--actions-state", "--post")
    item = dict(rule="R1", title="Zero", severity="high", file="price.py", line_start=1, line_end=1,
                what="Zero price", why="Should cost one")
    verdict = ("file__write", {"path": "verdicts.json", "content": json.dumps({
        "verdicts": [dict(id="F1", keep=True, severity="high", reason="Confirmed") ]})}, 0.001)
    data, log = run([export([item])], [export([]), done], 3, *ci, verifier=[verdict, done])
    check("unfinished reviewer contributes validated findings without posting",
          data["status"] == "partial" and data["coverage"]["completed"] == 1
          and len(data["findings"]) == 1 and data["verified"] and cache.exists()
          and not (state / "posted.json").exists(), log)
    env["HABITAT_HOME"] = str(home / "runner2")
    data, log = run([export([item])], [], 3, *ci, verifier=[verdict, done])
    check("only the incomplete reviewer retries on a fresh runner",
          "reused completed reviewer" in log and data["status"] == "partial", log)
    calls.clear()
    env["HABITAT_HOME"] = str(home / "runner3")
    paused = subprocess.run([str(CLI), "review", "--repo", str(repo), *ci], env=env, cwd=home,
                            capture_output=True, text=True, encoding="utf-8", timeout=60)
    check("consecutive incomplete runs pause without a model call",
          paused.returncode == 3 and "Automatic review paused" in paused.stderr and not calls, str(paused))
    env["GITHUB_RUN_ATTEMPT"] = "2"
    data, log = run([export([item]), done], [], 0, *ci, verifier=[verdict, done])
    check("a fresh runner resumes the failed role and reuses the completed one",
          len(calls) == 4 and "reused completed reviewer" in log
          and "prior.json" in json.dumps(calls[0]) and data["coverage"]["completed"] == 2
          and (state / "posted.json").exists() and abs(data["spent_usd"] - 0.004) < 1e-8, log)


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), FakeProvider)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    home = Path(tempfile.mkdtemp(prefix="habitat-reliability-"))
    # Windows needs SYSTEMROOT for sockets; os.environ keys are upper case there.
    keep = {"PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT"}
    env = {k: v for k, v in os.environ.items() if k.upper() in keep}
    env.update(
        HOME=str(home), USERPROFILE=str(home), TEMP=str(home), TMP=str(home),
        HABITAT_HOME=str(home / "lab"),
        OPENAI_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1",
        OPENAI_API_KEY="fixture-only", NO_PROXY="*",
        OPENROUTER_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1",
        OPENROUTER_API_KEY="fixture-only",
        HABITAT_RETRY_DELAYS="0,0",
    )
    agents = home / "lab" / "agents"

    def run(*args):
        proc = subprocess.run([str(CLI), *args], env=env, cwd=home, capture_output=True,
                              text=True, encoding="utf-8", timeout=60)
        return proc.returncode, proc.stdout + proc.stderr

    def create(name, budget="0.25", extra="", tools="file.write, file.read",
               mind="openai/fixture"):
        calls.clear()
        replies.clear()
        (home / f"{name}.md").write_text(f"""---
name: {name}
body: host
goal: Write report.md
done_when: report.md exists
mind: {mind}
budget_usd: {budget}
tools: [{tools}]
{extra}---
Write report.md in the workspace, then finish.
""", encoding="utf-8")
        code, out = run("create", "--from", str(home / f"{name}.md"))
        assert code == 0, out

    def manifest(name):
        return json.loads((agents / name / "agent.json").read_text(encoding="utf-8"))

    def report(name):
        return (agents / name / "workspace" / "report.md").is_file()

    write = ("file__write", {"path": "report.md", "content": "ok"}, 0.01)
    finish = ("finish", {"summary": "Report ready"}, 0.01)

    told = home / "told.txt"
    hook = home / "hook.py"
    hook.write_text(
        "import os\n"
        f"with open({str(told)!r}, 'a') as f:\n"
        "    f.write(os.environ['HABITAT_EVENT'] + ' ' + os.environ['HABITAT_AGENT'] + '\\n')\n",
        encoding="utf-8")
    # The program in quotes (its path may have spaces), as cmd and sh both read it.
    code, out = run("notify", "--command", f'"{sys.executable}" {hook}',
                    "--on", "finished,blocked,retrying")
    assert code == 0, out

    try:
        # 1. An answer past the budget: kept, its actions not run, blocked.
        create("priced")
        replies.extend([("file__write", {"path": "report.md", "content": "ok"}, 0.30)])
        code, out = run("run", "priced")
        m = manifest("priced")
        check("an answer past the budget does not run its actions", not report("priced"), out)
        check("the run fails", code != 0, out)
        check("the agent is blocked, with the reason",
              (m.get("halt") or {}).get("kind") == "blocked", json.dumps(m.get("halt")))
        code, out = run("status", "priced")
        check("status shows it is blocked", "Blocked:" in out, out)
        code, out = run("mutate", "priced", "--add-budget", "1")
        code, out = run("wake", "priced")
        check("wake lets a blocked agent go on", code == 0, out)
        replies.extend([finish])
        code, out = run("run", "priced")
        check("with more budget it runs the kept answer and finishes",
              code == 0 and report("priced") and "Goal met" in out, out)

        # 2. No cost reported: counted at the default price, not $0.
        create("unknown", budget="1")
        replies.extend([(t, a, None) for (t, a, _) in (write, finish)])
        code, out = run("run", "unknown")
        check("a run with no reported cost finishes", code == 0, out)
        code, out = run("status", "unknown")
        check("its calls are counted, not $0",
              "Spent:    $0.0000" not in out and "default price" in out, out)

        # 3. Says it is done without the report: not done until the check passes.
        create("declared", budget="1", extra="verify:\n  - file: report.md\n")
        replies.extend([finish, write, finish])
        code, out = run("run", "declared")
        check("finish without the report is not taken as done",
              "checks failed: report.md exists" in out and report("declared"), out)
        check("once the report exists, it finishes", code == 0 and "Goal met" in out, out)
        create("stubborn", budget="1", extra="verify:\n  - file: report.md\nverify_attempts: 2\n")
        replies.extend([finish, finish])
        code, out = run("run", "stubborn")
        m = manifest("stubborn")
        check("an agent that keeps saying it is done without the report is blocked",
              code != 0 and (m.get("halt") or {}).get("kind") == "blocked"
              and m["state"] != "retired", out)

        # 3b. A JSON result held to the schema in its definition.
        schema = ('output_schema: |\n  {"type": "object", "required": ["findings"],\n'
                  '   "properties": {"findings": {"type": "array"}}}\n')
        create("shaped", budget="1", extra="verify:\n  - schema: out.json\n" + schema)
        bad = ("file__write", {"path": "out.json", "content": '{"findings": "none"}'}, 0.01)
        good = ("file__write", {"path": "out.json", "content": '{"findings": []}'}, 0.01)
        replies.extend([bad, finish, good, finish])
        code, out = run("run", "shaped")
        refusal = json.dumps(calls[2]["messages"][-1]) if len(calls) > 2 else ""
        check("a JSON result that breaks the schema is not taken as done",
              "checks failed: out.json matches the output schema" in out, out)
        check("the agent is told where it breaks the schema",
              "/findings" in refusal and "array" in refusal, refusal)
        check("once it matches, it finishes", code == 0 and "Goal met" in out, out)

        # 3c. Privacy asked of the provider that routes the calls.
        create("private", budget="1", extra="privacy: zdr\n",
               mind="openrouter/fixture/m, openai/fixture")
        replies.extend([write, finish])
        code, out = run("run", "private")
        sent = [c.get("provider") for c in calls]
        check("privacy: zdr is asked of OpenRouter on every call",
              code == 0 and len(sent) == 2
              and all(p == {"zdr": True, "data_collection": "deny"} for p in sent), f"{sent}\n{out}")
        check("a mind that can't be asked is named, not passed over silently",
              "privacy: zdr can't be asked of openai/fixture" in out, out)
        code, out = run("status", "private")
        check("status shows what is asked of the provider", '"zdr":true' in out, out)

        # 4. A provider that stays down: retried, then waits; a later run resumes.
        create("outage")
        replies.extend([write, ("503", {}, None), ("503", {}, None), ("503", {}, None)])
        code, out = run("run", "outage")
        m = manifest("outage")
        check("a call that fails for a reason that may pass is tried again in the run",
              len(calls) == 4, f"{len(calls)} requests\n{out}")
        check("the agent waits to try again, not working forever",
              (m.get("halt") or {}).get("kind") == "retrying" and m.get("retry_at") is None
              and m["halt"].get("retry_at"), json.dumps(m.get("halt")))
        code, out = run("status", "outage")
        check("status says when it tries again", "Halted:" in out and "tries again" in out, out)
        before = len(calls)
        code, out = run("daemon", "--once")
        check("the daemon leaves it until its time", len(calls) == before, out)
        replies.extend([finish])
        code, out = run("run", "outage")
        log = (agents / "outage" / "log" / "000000.jsonl").read_text(encoding="utf-8")
        writes = sum(1 for line in log.splitlines() if json.loads(line).get("tool") == "file.write")
        check("a later run resumes and finishes", code == 0 and report("outage"), out)
        check("finished work is not done twice", writes == 1, f"{writes} writes")
        check("the failure count starts again", manifest("outage").get("failures", 0) == 0)

        # 5. A run killed midway (the machine or the process stopped).
        create("killed", budget="1")
        replies.extend([write, ("hang", {}, None)])
        proc = subprocess.Popen([str(CLI), "run", "killed"], env=env, cwd=home,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        deadline = time.time() + 20
        while len(calls) < 2 and time.time() < deadline:
            time.sleep(0.1)
        proc.kill()
        proc.wait()
        code, out = run("status", "killed")
        check("a killed run shows as cut off", "cut off" in out, out)
        replies.clear()
        replies.extend([finish])
        code, out = run("daemon", "--once")
        log = (agents / "killed" / "log" / "000000.jsonl").read_text(encoding="utf-8")
        writes = sum(1 for line in log.splitlines() if json.loads(line).get("tool") == "file.write")
        check("the daemon runs it again and it finishes",
              manifest("killed")["state"] == "retired" and writes == 1,
              f"{writes} writes\n{out}")

        # 6. Reading a granted git repository at a commit, without checking it out.
        code_dir = home / "code"
        code_dir.mkdir()

        def git(*args):
            subprocess.run(["git", "-C", str(code_dir), "-c", "user.name=t", "-c", "user.email=t@t",
                            "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)

        git("init", "-q", "-b", "main")
        (code_dir / "app.py").write_text("def total(a, b):\n    return a + b\n", encoding="utf-8")
        git("add", ".")
        git("commit", "-q", "-m", "first")
        git("switch", "-q", "-c", "feature")
        (code_dir / "app.py").write_text("def total(a, b):\n    return a - b\n", encoding="utf-8")
        git("commit", "-q", "-am", "subtract")
        git("switch", "-q", "main")
        create("reader", budget="1", tools="repo, file.write")
        code, out = run("grant", "reader", "--read", str(code_dir))
        assert code == 0, out
        replies.extend([("repo__read", {"path": "app.py", "rev": "feature"}, 0.01),
                        ("repo__diff", {"base": "main", "head": "feature", "files_only": True}, 0.01),
                        finish])
        code, out = run("run", "reader")
        records = [json.loads(line) for line in
                   (agents / "reader" / "log" / "000000.jsonl").read_text(encoding="utf-8").splitlines()]
        results = {r.get("tool"): r.get("result") for r in records if r.get("tool")}
        read = (results.get("repo.read") or {}).get("value") or results.get("repo.read") or {}
        check("an agent reads a granted repository at another commit",
              code == 0 and "return a - b" in json.dumps(read), out + json.dumps(results)[:800])
        check("and sees what changed between two commits",
              "app.py (+1 -1)" in json.dumps(results.get("repo.diff")), json.dumps(results)[:800])
        check("without checking anything out",
              "return a + b" in (code_dir / "app.py").read_text(encoding="utf-8"))

        # 8. A review: settings from the base, reviewers side by side, a verifier.
        repo_dir = home / "shop"
        (repo_dir / ".habitat" / "review").mkdir(parents=True)

        def shop(*args):
            subprocess.run(["git", "-C", str(repo_dir), "-c", "user.name=t", "-c", "user.email=t@t",
                            "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)

        settings = repo_dir / ".habitat" / "review" / "review.toml"
        settings.write_text('mind = "openai/fixture"\nlanguage = "Spanish"\nprivacy = "none"\n'
                            '[[reviewers]]\nname = "rules"\ninstructions = "rules.md"\n'
                            '[[reviewers]]\nname = "correctness"\ninstructions = "builtin:correctness"\n',
                            encoding="utf-8")
        (repo_dir / ".habitat" / "review" / "rules.md").write_text(
            "R1 (shop-rule): never divide without checking for zero.\n", encoding="utf-8")
        (repo_dir / "price.py").write_text("def unit(total, n):\n    return total\n", encoding="utf-8")
        shop("init", "-q", "-b", "main")
        shop("add", ".")
        shop("commit", "-q", "-m", "first")
        shop("switch", "-q", "-c", "feature")
        (repo_dir / "price.py").write_text(
            "def unit(total, n):\n    return total / n\n\n\ndef tax(x):\n    return x * 0.16\n",
            encoding="utf-8")
        settings.write_text(settings.read_text(encoding="utf-8") + "[verifier]\nenabled = false\n",
                            encoding="utf-8")
        shop("commit", "-q", "-am", "divide")

        def found(*items):
            keys = ("rule", "file", "line_start", "line_end", "severity")
            findings = [dict(zip(keys, item), title=f"{item[0]} {item[2]}", what="w", why="y")
                        for item in items]
            return ("file__write", {"path": "findings.json",
                                    "content": json.dumps({"findings": findings})}, 0.001)

        done = ("finish", {"summary": "Reviewed"}, 0.001)
        verdicts = [{"id": "F1", "keep": True, "severity": "high", "reason": "n puede ser 0"},
                    {"id": "F2", "keep": True, "severity": "high", "reason": "falla con n=0"},
                    {"id": "F3", "keep": False, "severity": "low", "reason": "no es un bug"}]
        calls.clear()
        replies.clear()
        routes.clear()
        routes.update({
            "shop-rule": [found(("R1", "price.py", 2, 2, "medium")), done],
            "code that does the wrong thing": [
                found(("bug", "price.py", 2, 2, "medium"), ("bug", "price.py", 6, 6, "low")), done],
            "You check what other reviewers found": [
                ("file__write", {"path": "verdicts.json",
                                 "content": json.dumps({"verdicts": verdicts})}, 0.001), done],
            "You write the smallest fix": [
                ("file__write", {"path": "fixes.json", "content": json.dumps({
                    "fixes": [{"id": "F1", "note": "Devuelve 0 sin unidades.", "edits": [{
                        "file": "price.py", "old": "    return total / n\n",
                        "new": "    if n == 0:\n        return 0\n    return total / n\n"}]}],
                    "skipped": [{"id": "F2", "reason": "Lo corrige F1."}]})}, 0.001), done],
        })
        code, out = run("review", "--repo", str(repo_dir), "--base", "main", "--head", "feature")
        check("a review runs its reviewers and its verifier",
              code == 0 and "2 finding(s) to look at, of 3 found; 1 dropped by the verifier" in out, out)
        reviews = sorted(p for p in agents.glob("review-*") if p.name.count("-") == 3)
        report = (reviews[0] / "workspace" / "REVIEW.md") if reviews else Path("missing")
        text = report.read_text(encoding="utf-8") if report.exists() else ""
        check("its report says what was kept and why the rest was dropped",
              "### F1 · 🔴 High · `price.py:2`" in text and "no es un bug" in text, text or out)
        patch = (reviews[0] / "workspace" / "fixes.patch") if reviews else Path("missing")
        applies = patch.exists() and subprocess.run(
            ["git", "-C", str(repo_dir), "apply", "--check", str(patch)], capture_output=True).returncode == 0
        check("the fixer's fix comes as a patch that applies to the branch",
              applies and "+    if n == 0:" in patch.read_text(encoding="utf-8")
              and "Fix, checked to apply</summary>\n\nDevuelve 0 sin unidades." in text
              and "No fix: skipped</summary>\n\nLo corrige F1." in text,
              (patch.read_text(encoding="utf-8") if patch.exists() else "no fixes.patch") + text)
        check("settings come from the base, not from the change under review",
              "Why the verifier kept it" in text and "not verified" not in text, text)
        given = sorted(agents.glob("review-*-rules/workspace/diff.patch"))
        check("each reviewer gets the diff", bool(given)
              and "return total / n" in given[0].read_text(encoding="utf-8"), str(given))
        check("the reviewers work side by side, each with its own instructions",
              all(not q for q in routes.values()), json.dumps({k: len(q) for k, q in routes.items()}))
        before = len(calls)
        code, again = run("review", "--repo", str(repo_dir), "--base", "main", "--head", "feature")
        check("running the same review again makes no new model call",
              code == 0 and len(calls) == before and "2 finding(s) to look at" in again, again)
        # Replay against a local gh stand-in. The previous review is cached.
        fake = home / ("gh.exe" if os.name == "nt" else "gh")
        subprocess.run(["rustc", "--edition=2024", str(Path(__file__).with_name("fake_gh.rs")),
                        "-o", str(fake)], check=True, cwd=home)
        env["PATH"] = str(home) + os.pathsep + env["PATH"]
        shop("remote", "add", "origin", "git@github.com:fixture/shop.git")
        git_dir = repo_dir / ".git"
        refs = {key: {"sha": subprocess.check_output(
            ["git", "-C", str(repo_dir), "rev-parse", ref], text=True).strip()}
                for key, ref in [("base", "main"), ("head", "feature")]}
        (git_dir / "pr.json").write_text(json.dumps(dict(refs, state="open")), encoding="utf-8")
        (git_dir / "pages.json").write_text("[[]]", encoding="utf-8")
        posted = git_dir / "posted.json"
        preview = home / "preview"
        pr_args = ("review", "--repo", str(repo_dir), "--pr", "42", "--out", str(preview))
        code, output = run(*pr_args)
        draft = preview / "github-review.json"
        check("PR preview is local and reuses the exact commits",
              code == 0 and not posted.exists() and draft.exists() and len(calls) == before, output)
        code, output = run(*pr_args, "--post")
        payload = json.loads(posted.read_text(encoding="utf-8")) if posted.exists() else {}
        check("only verified findings on changed lines are posted",
              code == 0 and payload.get("event") == "COMMENT"
              and "body" not in payload
              and all("**Regression test**" not in c["body"] for c in payload["comments"])
              and payload.get("commit_id") == refs["head"]["sha"]
              and len(payload.get("comments", [])) == 2
              and all(c["line"] == 2 and c["path"] == "price.py" and c["side"] == "RIGHT"
                      for c in payload["comments"]), output + str(payload))
        (git_dir / "pages.json").write_text(json.dumps([[], payload.get("comments", [])]),
                                             encoding="utf-8")
        code, output = run(*pr_args, "--post")
        check("PR comments are deduplicated across pages",
              code == 0 and "No new inline comments" in output, output)
        for flags in [("--pr", "0"), ("--post",), ("--pr", "1", "--head", "feature"),
                      ("--pr", "1", "--base", "main")]:
            code, output = run("review", *flags)
            check(f"reject incompatible arguments {flags}", code == 2, output)

        # A subsequent push should produce a delta and keep the base settings.
        code, output = run(*pr_args, "--incremental")
        check("first incremental review reuses the full review", code == 0 and len(calls) == before, output)
        shop("switch", "-q", "-c", "next")
        (repo_dir / "new.py").write_text("x = 1\n", encoding="utf-8")
        shop("add", "new.py")
        shop("commit", "-q", "-m", "next push")
        new_head = subprocess.check_output(["git", "-C", str(repo_dir), "rev-parse", "HEAD"], text=True).strip()
        (git_dir / "pr.json").write_text(json.dumps(dict(refs, head={"sha": new_head}, state="open")), encoding="utf-8")
        routes.update({"shop-rule": [found(), done], "code that does the wrong thing": [found(), done]})
        code, output = run(*pr_args, "--incremental")
        report_data = json.loads((preview / "review.json").read_text(encoding="utf-8"))
        check("the next review starts at the previous successful head",
              code == 0 and report_data["incremental"] and report_data["diff_base_sha"] == refs["head"]["sha"]
              and report_data["head"]["sha"] == new_head, output)
        before = len(calls)
        code, output = run(*pr_args, "--incremental", "--post")
        check("posting a delta reuses its preview", code == 0 and len(calls) == before, output)
        shop("switch", "-q", "feature")

        # Each Actions run starts with an empty home, sharing only the fake bot comment.
        shop("switch", "-q", "-c", "ci-base", "main")
        with settings.open("a", encoding="utf-8") as config:
            config.write("\n[limits]\nper_review_usd = 0.50\nper_pr_usd = 0.507\n"
                         "per_author_daily_usd = 5.0\nper_repo_daily_usd = 20.0\n")
        shop("commit", "-q", "-am", "review caps")
        def tip():
            return subprocess.check_output(["git", "-C", str(repo_dir), "rev-parse", "HEAD"], text=True).strip()

        base = tip()
        shop("switch", "-q", "-c", "ci-feature")
        saved_env = env.copy()
        event = home / "event.json"
        env.update(GITHUB_EVENT_PATH=str(event), GITHUB_REPOSITORY="fixture/shop",
                   GITHUB_EVENT_NAME="pull_request_target", GITHUB_ACTIONS="true")
        ci_args = (*pr_args, "--incremental", "--actions-state", "--post", "--budget", "1")
        for push in range(3):
            env["HABITAT_HOME"] = str(home / f"runner-{push}")
            (repo_dir / "price.py").write_text(f"price = {push}\n", encoding="utf-8")
            shop("commit", "-q", "-am", f"push {push}")
            pr = dict(number=42, user={"id": 101}, head={"sha": tip()}, base={"sha": base}, state="open")
            (git_dir / "pr.json").write_text(json.dumps(pr), encoding="utf-8")
            event.write_text(json.dumps({"pull_request": pr}), encoding="utf-8")
            routes.update({"shop-rule": [found(), done], "code that does the wrong thing": [found(), done]})
            before = len(calls)
            code, output = run(*ci_args)
            if push < 2:
                check(f"GitHub Actions push {push} restores review progress",
                      code == 0 and len(calls) == before + 4 and ("Incremental review since" in output) == bool(push)
                      and (git_dir / "bot.json").exists(), output)
                code, output = run(*ci_args)
                check("GitHub Actions retry spends nothing", code == 0 and "Already reviewed" in output
                      and len(calls) == before + 4, output)
            else:
                check("GitHub Actions blocks a PR over its budget cap before any call",
                      code != 0 and "per_pr_usd" in output and len(calls) == before, output)
        env.clear()
        env.update(saved_env)
        shop("switch", "-q", "feature")

        # Only base settings may enable guest execution. This fake Habitat home
        # has no image: the report must be partial, with no host fallback.
        shop("switch", "-q", "-c", "unit-base", "main")
        with settings.open("a", encoding="utf-8") as config:
            config.write('\n[verification]\nlevel = "unit"\nretries = 2\n[environment]\ntest = ["echo test"]\n'
                         '[regression]\nenabled = true\n[fixer]\nenabled = false\n')
        shop("commit", "-q", "-am", "enable guest verification")
        unit_base = tip()
        shop("switch", "-q", "-c", "unit-head")
        settings.write_text("", encoding="utf-8")
        (repo_dir / "price.py").write_text("def unit(total, n):\n    return total * n\n", encoding="utf-8")
        shop("commit", "-q", "-am", "remove settings in proposed change")
        source = ("import unittest\nfrom price import unit\nclass Price(unittest.TestCase):\n"
                  "    def test_unit(self): self.assertEqual(unit(10, 2), 5)")
        routes.update({
            "shop-rule": [found(("R1", "price.py", 2, 2, "medium")), done],
            "code that does the wrong thing": [found(), done],
            "You check what other reviewers found": [
                ("file__write", {"path": "verdicts.json",
                                 "content": json.dumps({"verdicts": verdicts[:1]})}, 0.001), done],
            "You design regression tests": [
                ("file__write", {"path": "regressions.json", "content": json.dumps({"cases": [
                    {"id": "F1", "source": source, "reason": "private-reason @team"}]})}, 0.001), done],
        })
        unit_dir = home / "unit-report"
        unit_pr = dict(number=42, user={"id": 101}, head={"sha": tip()}, base={"sha": unit_base}, state="open")
        (git_dir / "pr.json").write_text(json.dumps(unit_pr), encoding="utf-8")
        (git_dir / "pages.json").write_text("[[]]", encoding="utf-8")
        prior_post = posted.read_bytes()
        code, output = run("review", "--repo", str(repo_dir), "--pr", "42", "--post", "--out", str(unit_dir))
        unit_path = unit_dir / "review.json"
        unit_data = json.loads(unit_path.read_text(encoding="utf-8")) if unit_path.exists() else {}
        check("missing unit VM leaves a partial report even if the PR removes the settings",
              code == 3 and unit_data.get("status") == "partial"
              and (unit_data.get("unit") or {}).get("outcome") == "error"
              and unit_data["unit"]["before"] == [], output)
        attempts = unit_data["unit"]["attempts"]
        check("missing VM image is a permanent error with no automatic retries",
              len(attempts) == 1 and attempts[0]["side"] == "before"
              and attempts[0]["number"] == 1 and attempts[0]["outcome"] == "error", output)
        case = (unit_data.get("findings") or [{}])[0].get("regression", {})
        check("generated case is retained without execution or reviewer credit",
              case.get("source") == source and case.get("outcome") == "not_run"
              and unit_data["coverage"] == {"completed": 2, "total": 2}
              and "Regression test:** not_run" in (unit_dir / "REVIEW.md").read_text(encoding="utf-8")
              and "private-reason" not in (unit_dir / "REVIEW.md").read_text(encoding="utf-8"),
              output)
        draft = json.loads((unit_dir / "github-review.json").read_text(encoding="utf-8"))
        check("incomplete evidence stays in the preview without disclosing guest or model details",
              "suite could not complete" in draft["body"] and len(draft["comments"]) == 1
              and "generated test did not run" in draft["comments"][0]["body"]
              and all(s not in json.dumps(draft) for s in ("private-reason", "@team", "import unittest"))
              and "Skipping publication" in output and posted.read_bytes() == prior_post, output)
        shop("switch", "-q", "feature")

        # A large change is split: each part gets its own copy of the reviewer.
        shop("switch", "-q", "-c", "split-base", "main")
        settings.write_text('mind = "openai/fixture"\nprivacy = "none"\n[split]\npart_files = 1\n'
                            '[[reviewers]]\nname = "rules"\ninstructions = "rules.md"\n'
                            '[verifier]\nenabled = false\n[fixer]\nenabled = false\n',
                            encoding="utf-8")
        shop("commit", "-q", "-am", "split every file")
        shop("switch", "-q", "-c", "split-head")
        (repo_dir / "price.py").write_text("def unit(total, n):\n    return total / n\n", encoding="utf-8")
        (repo_dir / "tax.py").write_text("def tax(x):\n    return x * 16\n", encoding="utf-8")
        shop("add", "tax.py")
        shop("commit", "-q", "-am", "two files")
        routes.clear()
        replies.clear()
        routes.update({
            "part 1 of 2": [found(("R1", "price.py", 2, 2, "medium")), done],
            "part 2 of 2": [found(("R1", "tax.py", 2, 2, "high")), done],
        })
        split_dir = home / "split-report"
        code, output = run("review", "--repo", str(repo_dir), "--base", "split-base",
                           "--head", "split-head", "--out", str(split_dir))
        split_data = (json.loads((split_dir / "review.json").read_text(encoding="utf-8"))
                      if (split_dir / "review.json").exists() else {})
        parts = sorted(agents.glob("review-*-rules-[12]/workspace/diff-[12].patch"))
        check("a large change is split in parts, each with its own reviewer and diff",
              "each reviewer reads it in 2 parts" in output and len(parts) == 2
              and "price.py" in parts[0].read_text(encoding="utf-8")
              and "tax.py" not in parts[0].read_text(encoding="utf-8")
              and "tax.py" in parts[1].read_text(encoding="utf-8"),
              output + str(parts))
        check("the parts' findings are merged as the reviewer's, and the review is complete",
              split_data.get("status") == "complete"
              and sorted(f["file"] for f in split_data.get("findings", [])) == ["price.py", "tax.py"]
              and all(f.get("found_by") == ["rules"] for f in split_data.get("findings", []))
              and all(not q for q in routes.values()),
              output + json.dumps(split_data.get("findings", []))[:2000])
        shop("switch", "-q", "feature")

        def review_case(budget, first, second, status, completed, extra=None):
            routes.clear()
            replies.clear()
            routes.update({"shop-rule": first, "code that does the wrong thing": second})
            routes.update(extra or {})
            dest = home / f"report-{budget}"
            code, output = run("review", "--repo", str(repo_dir), "--base", "main",
                               "--head", "feature", "--budget", budget, "--out", str(dest))
            data = json.loads((dest / "review.json").read_text(encoding="utf-8")) if (
                dest / "review.json").exists() else {}
            md = (dest / "REVIEW.md").read_text(encoding="utf-8") if data else ""
            check(f"review {budget}: {status} with {completed}/2 reviewers",
                  code == {"complete": 0, "partial": 3, "failed": 1}[status]
                  and data.get("status") == status
                  and data.get("coverage") == {"completed": completed, "total": 2}
                  and f"Status: {status}" in md
                  and ("No problems to look at" in md) == (status == "complete"),
                  output + md)
            return data

        review_case("0.91", [found(), done], [found(), done], "complete", 2)
        review_case("0.92", [], [found(), done], "partial", 1)
        review_case("0.93", [found(("bug", "missing.py", 1, 1, "low")), done],
                    [found(("bug", "price.py", 7, 9, "low")), done], "failed", 0)
        expensive = ("file__write", {"path": "findings.json", "content": '{"findings":[]}'}, 1.0)
        review_case("0.94", [expensive], [expensive], "failed", 0)
        data = review_case("0.95", [found(("bug", "price.py", 2, 2, "high")), done],
                           [found(), done], "partial", 2, {
            "You check what other reviewers found": [
                ("file__write", {"path": "verdicts.json", "content": '{"verdicts":[]}'}, 0.001), done],
            "You write the smallest fix": [
                ("file__write", {"path": "fixes.json", "content": json.dumps({
                    "fixes": [], "skipped": [{"id": "F1", "reason": "Needs design."}]})}, 0.001), done],
        })
        check("incomplete verdicts cannot hide candidates",
              data.get("verified") is False and len(data.get("findings", [])) == 1
              and data["findings"][0]["verdict"] is None, str(data))
        routes.clear()
        example = subprocess.run([sys.executable, str(ROOT / "examples" / "review" / "make_shop.py"),
                                  str(home / "example-shop")], capture_output=True, text=True)
        with_unit = subprocess.run([sys.executable, str(ROOT / "examples" / "review" / "make_shop.py"),
                                    str(home / "example-unit"), "--unit"], capture_output=True, text=True)
        code_unit, out_unit = run("review", "--repo", str(home / "example-unit"), "--base", "add-discounts",
                                  "--head", "add-discounts", "--mind", "openai/fixture")
        check("the review example with --unit has settings that plan VM checks",
              with_unit.returncode == 0 and code_unit == 0 and "Nothing to review" in out_unit,
              with_unit.stdout + with_unit.stderr + out_unit)
        code, out = run("review", "--repo", str(home / "example-shop"), "--base", "add-discounts",
                        "--head", "add-discounts", "--mind", "openai/fixture")
        check("the review example builds a repository its settings can review",
              example.returncode == 0 and code == 0 and "Nothing to review" in out,
              example.stdout + example.stderr + out)

        # 8b. A review that runs the shop's tests in VMs, before and after the
        # fixes, and one generated regression test (QEMU and an image only).
        images = os.environ.get("HABITAT_RELIABILITY_VM_IMAGES")
        if images:
            import shutil
            shutil.copytree(images, home / "lab" / "images" / os.uname().machine,
                            dirs_exist_ok=True)
            vm_shop = home / "vm-shop"
            subprocess.run([sys.executable, str(ROOT / "examples" / "review" / "make_shop.py"),
                            str(vm_shop), "--unit"], check=True, capture_output=True)

            def wrote(path, obj):
                return ("file__write", {"path": path, "content": json.dumps(obj)}, 0.001)

            bug = dict(rule="S7", title="price_per_item divides by zero", severity="high",
                       file="shop/cart.py", line_start=25, line_end=25, what="w", why="y")
            test = ("import unittest\nfrom decimal import Decimal\nfrom shop import cart\n"
                    "class T(unittest.TestCase):\n    def test_empty(self):\n        try:\n"
                    "            v = cart.price_per_item([])\n"
                    "        except ArithmeticError as e:\n            self.fail(repr(e))\n"
                    "        self.assertEqual(v, Decimal('0'))\n")
            guard = {"file": "shop/cart.py",
                     "old": '    return subtotal(items) / sum(i["qty"] for i in items)\n',
                     "new": '    units = sum(i["qty"] for i in items)\n    if units == 0:\n'
                            '        return Decimal("0")\n    return subtotal(items) / units\n'}
            calls.clear()
            routes.clear()
            routes.update({
                "The shop's rules": [wrote("findings.json", {"findings": [bug]}), done],
                "code that does the wrong thing": [wrote("findings.json", {"findings": []}), done],
                "Vulnerabilities the change": [wrote("findings.json", {"findings": []}), done],
                "You check what other reviewers found": [wrote("verdicts.json", {"verdicts": [
                    {"id": "F1", "keep": True, "severity": "high", "reason": "real"}]}), done],
                "You design regression tests": [wrote("regressions.json", {"cases": [
                    {"id": "F1", "source": test, "reason": "empty cart"}]}), done],
                "You write the smallest fix": [wrote("fixes.json", {"fixes": [
                    {"id": "F1", "note": "guard", "edits": [guard]}], "skipped": []}), done],
            })
            proc = subprocess.run([str(CLI), "review", "--repo", str(vm_shop), "--base", "main",
                                   "--head", "add-discounts", "--mind", "openai/fixture"],
                                  env=env, cwd=home, capture_output=True, text=True,
                                  encoding="utf-8", timeout=1800)
            out = proc.stdout + proc.stderr
            check("the shop's tests run in VMs on the branch and with the fix",
                  proc.returncode == 0 and "Unit checks: passed_both" in out, out)
            check("a generated test fails on the branch and passes with its fix",
                  "Regression F1: reproduced_fixed" in out and "Review status: complete" in out, out)
            routes.clear()

        check_review_progress(home / "adaptive", server)

        # 7. The owner was told.
        events = told.read_text(encoding="utf-8").splitlines() if told.exists() else []
        for event in ["blocked priced", "finished priced", "finished declared",
                      "blocked stubborn", "retrying outage", "finished outage"]:
            check(f"told: {event}", event in events, "\n".join(events))
    finally:
        server.shutdown()
        server.server_close()

    if failed:
        print(f"\n{len(failed)} check(s) failed")
        sys.exit(1)
    print("\nall checks passed")


if __name__ == "__main__":
    main()
