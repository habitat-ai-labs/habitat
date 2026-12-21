"""Offline, isolated PR budget and recovery checks. Run after cargo build -p habitat-ai."""
import json
import os
import subprocess
import tempfile
import threading
from pathlib import Path

from check_reliability import CLI, FakeProvider, ThreadingHTTPServer, routes, calls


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
    assert data["status"] == "partial" and data["coverage"]["completed"] == 1, log
    assert len(data["findings"]) == 1 and data["verified"] and cache.exists(), log
    assert not (state / "posted.json").exists(), log
    print("ok    unfinished reviewer contributes validated findings without posting")
    env["HABITAT_HOME"] = str(home / "runner2")
    data, log = run([export([item])], [], 3, *ci, verifier=[verdict, done])
    assert "reused completed reviewer" in log and data["status"] == "partial", log
    calls.clear()
    env["HABITAT_HOME"] = str(home / "runner3")
    paused = subprocess.run([str(CLI), "review", "--repo", str(repo), *ci], env=env, cwd=home,
                            capture_output=True, text=True, encoding="utf-8", timeout=60)
    assert paused.returncode == 3 and "Automatic review paused" in paused.stderr and not calls, paused
    print("ok    consecutive incomplete runs pause without a model call")
    env["GITHUB_RUN_ATTEMPT"] = "2"
    data, log = run([export([item]), done], [], 0, *ci, verifier=[verdict, done])
    assert len(calls) == 4 and "reused completed reviewer" in log, log
    assert "prior.json" in json.dumps(calls[0]) and data["coverage"]["completed"] == 2, log
    assert (state / "posted.json").exists() and abs(data["spent_usd"] - 0.004) < 1e-8, log
    print("ok    a fresh runner resumes the failed role and reuses the completed one")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), FakeProvider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            main(Path(folder), server)
        finally:
            server.shutdown()
