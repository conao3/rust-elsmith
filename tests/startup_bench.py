import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from protocol_proxy import event, receive, send

RUNS = 7
TEXT = ";;; bench.el --- Bench -*- lexical-binding: t -*-\n(defun bench-run (items) (car items))\n"


def run(binary, cache, workspace):
    env = dict(os.environ, XDG_CACHE_HOME=cache, ELSMITH_CONFIG_DIR=cache)
    uri = Path(workspace, "bench.el").as_uri()
    started = time.perf_counter()
    proc = subprocess.Popen(
        [binary, "server", "run-server"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        env=env,
    )
    try:
        send(
            proc,
            event(
                "initialize",
                {
                    "processId": None,
                    "rootUri": Path(workspace).as_uri(),
                    "capabilities": {},
                },
                1,
            ),
        )
        receive(proc)
        initialized = time.perf_counter()
        send(proc, event("initialized", {}))
        send(
            proc,
            event(
                "textDocument/didOpen",
                {
                    "textDocument": {
                        "uri": uri,
                        "languageId": "emacs-lisp",
                        "version": 1,
                        "text": TEXT,
                    }
                },
            ),
        )
        send(
            proc,
            event(
                "textDocument/hover",
                {
                    "textDocument": {"uri": uri},
                    "position": {"line": 1, "character": 27},
                },
                2,
            ),
        )
        hover = receive(proc)
        ready = time.perf_counter()
        assert "(car LIST)" in hover["result"]["contents"]["value"], hover
        send(proc, event("shutdown", request_id=3))
        receive(proc)
        send(proc, event("exit"))
        proc.wait(timeout=10)
    finally:
        if proc.poll() is None:
            proc.kill()
    return (initialized - started) * 1000, (ready - started) * 1000


def summary(samples):
    return {
        "MedianMs": round(statistics.median(samples), 1),
        "MinMs": round(min(samples), 1),
        "MaxMs": round(max(samples), 1),
    }


def main():
    binary = str(Path(sys.argv[1]).resolve())
    results = {"Runs": RUNS}
    with tempfile.TemporaryDirectory() as workspace:
        Path(workspace, "bench.el").write_text(TEXT)
        cold = []
        for _ in range(RUNS):
            with tempfile.TemporaryDirectory() as cache:
                cold.append(run(binary, cache, workspace))
        with tempfile.TemporaryDirectory() as cache:
            run(binary, cache, workspace)
            warm = [run(binary, cache, workspace) for _ in range(RUNS)]
    for name, samples in (("Cold", cold), ("Warm", warm)):
        results[name] = {
            "Initialize": summary([sample[0] for sample in samples]),
            "FirstHover": summary([sample[1] for sample in samples]),
        }
    Path("test-out").mkdir(exist_ok=True)
    Path("test-out/startup.json").write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
