"""Offline, isolated PR budget and recovery checks. Run after cargo build -p habitat-ai."""
import json
import os
import subprocess
import tempfile
import threading
from pathlib import Path

from check_reliability import CLI, ROOT, FakeProvider, ThreadingHTTPServer, routes, calls


def main(home, server):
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

    def run(first, second, status, *args):
        routes.clear()
        calls.clear()
        routes.update({"review-first": first, "review-second": second})
        out = home / env["HABITAT_HOME"].split(os.sep)[-1] / "output"
        proc = subprocess.run([str(CLI), "review", "--repo", str(repo), "--out", str(out), *args],
                              cwd=home, env=env, text=True, encoding="utf-8", capture_output=True, timeout=120)
        log = proc.stdout + proc.stderr
        assert proc.returncode == status, log
        return json.loads((out / "review.json").read_text(encoding="utf-8")), log

    local = ("--base", "main", "--head", "feature")
    read = ("file__read", {"path": "diff.patch"}, 0.03)
    data, log = run([read, export([], 0.06), done], [read, export([], 0.06), done], 0, *local)
    assert log.count("extended review budget") == 2 and len(calls) == 6, log
    assert abs(data["spent_usd"] - 0.182) < 0.000001, data
    print("ok    concurrent extensions charge each answer once")
    searches = [("repo__grep", {"pattern": f"nothing_{i}", "rev": head}, 0.001) for i in range(15)]
    data, log = run(searches, [export([]), done], 3, *local, "--budget", "0.49")
    assert len(searches) == 3 and "without new evidence" in json.dumps(data), log
    print("ok    changing empty searches hit the no-progress guard")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), FakeProvider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            main(Path(folder), server)
        finally:
            server.shutdown()
