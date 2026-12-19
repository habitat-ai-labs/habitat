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
        calls.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
        if not replies:
            return self.send_json(400, {"error": {"message": "fixture: no reply left"}})
        tool, args, cost = replies.pop(0)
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
