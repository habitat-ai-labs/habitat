"""Offline, isolated PR budget and recovery checks. Run after cargo build -p habitat-ai."""
import tempfile
import threading
from pathlib import Path

from check_reliability import FakeProvider, ThreadingHTTPServer, check_review_progress, failed


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), FakeProvider) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            check_review_progress(Path(folder), server)
            if failed:
                raise SystemExit(1)
        finally:
            server.shutdown()
