import argparse
import json
import math
import os
import platform
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from protocol_proxy import event, receive, send
from refactoring import position

ROOT = Path(__file__).resolve().parent.parent
PROBE = """
(defun elsmith-bench-probe (server)
  (vowls-server-ready-p server)
  elsmith-bench-unbound-a)
"""
LIMITS = {
    "warm_initialize": 30,
    "cold_catalog": 2000,
    "static_diagnostics": 5,
    "idle": 10,
    "background": 25,
    "saved_byte_compile": 400,
}


def milliseconds(start, end):
    return (end - start) / 1_000_000


def summarize(samples, limit, statistic="p95"):
    measured = (statistics.median(samples) if statistic == "median"
                else sorted(samples)[math.ceil(0.95 * len(samples)) - 1])
    return {
        "samples_ms": [round(x, 3) for x in samples],
        statistic + "_ms": round(measured, 3),
        "target_ms": limit,
        "met": measured < limit,
    }


class Bench:
    def __init__(self, binary, workspace, env):
        self.id = 0
        self.progress = False
        self.byte_report = None
        self.started = time.perf_counter_ns()
        self.process = subprocess.Popen(
            [str(binary), "server", "run-server"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env,
        )
        self.workspace = workspace

    def open(self):
        _, self.initialized = self.call("initialize", {
            "processId": None,
            "rootUri": self.workspace.as_uri(),
            "capabilities": {
                "textDocument": {"publishDiagnostics": {"versionSupport": True}},
                "window": {"workDoneProgress": True},
            },
        })
        self.notify("initialized", {})

    def notify(self, method, params=None):
        send(self.process, event(method, params))

    def wait(self, match):
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            response = receive(self.process)
            received = time.perf_counter_ns()
            method = response.get("method")
            if method == "window/workDoneProgress/create":
                send(self.process, {"jsonrpc": "2.0", "id": response["id"], "result": None})
            elif method == "$/progress":
                kind = response["params"]["value"]["kind"]
                if kind in ("begin", "end"):
                    self.progress = kind == "begin"
            if method == "textDocument/publishDiagnostics" and any(
                item.get("source") == "elsmith-bytecomp" for item in response["params"]["diagnostics"]
            ):
                self.byte_report = response, received
            if match(response):
                return response, received
        raise TimeoutError("waiting for a matching LSP message")

    def call(self, method, params=None):
        self.id += 1
        send(self.process, event(method, params, self.id))
        reply, received = self.wait(lambda message: message.get("id") == self.id and "method" not in message)
        assert "result" in reply, (method, reply)
        return reply["result"], received

    def __enter__(self):
        try:
            self.open()
        except BaseException:
            self.process.kill()
            self.process.wait()
            raise
        return self

    def __exit__(self, exception, *_):
        try:
            if exception is None:
                assert self.call("shutdown")[0] is None
                self.notify("exit")
                assert self.process.wait(timeout=10) == 0
        finally:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait()


def diagnostics(message, doc, version, symbol, source):
    params = message.get("params", {})
    return (message.get("method") == "textDocument/publishDiagnostics"
            and params.get("uri") == doc["uri"] and params.get("version") == version
            and any(item.get("source") == source and symbol in item["message"]
                    for item in params["diagnostics"]))


def samples(session, path, count):
    text = path.read_text()
    doc = {"uri": path.as_uri()}
    version = 1
    session.notify("textDocument/didOpen", {
        "textDocument": dict(doc, version=version, languageId="emacs-lisp", text=text)
    })
    query = text.rindex("(vowls-server-ready-p server)") + 1
    marker = text.rindex("elsmith-bench-unbound-")
    cases = {
        "completion": ("textDocument/completion", position(text, query + len("vowls-server-re"))),
        "hover": ("textDocument/hover", position(text, query + 2)),
        "definition": ("textDocument/definition", position(text, query + 2)),
        "semantic_tokens": ("textDocument/semanticTokens/full", None),
    }

    def request(name):
        method, point = cases[name]
        params = {"textDocument": doc}
        if point:
            params["position"] = point
        started = time.perf_counter_ns()
        result, received = session.call(method, params)
        assert result, (method, result)
        if name == "completion":
            assert any(item["label"] == "vowls-server-ready-p" for item in result["items"])
        elif name == "definition":
            assert result[0]["uri"] == doc["uri"]
        elif name == "semantic_tokens":
            assert result["data"]
        return milliseconds(started, received)

    def edit():
        nonlocal text, version
        version += 1
        start = marker + len("elsmith-bench-unbound-")
        char = "b" if text[start] == "a" else "a"
        change = {"range": {"start": position(text, start), "end": position(text, start + 1)}, "text": char}
        text = text[:start] + char + text[start + 1:]
        name = f"elsmith-bench-unbound-{char}"
        started = time.perf_counter_ns()
        session.notify("textDocument/didChange", {
            "textDocument": dict(doc, version=version), "contentChanges": [change],
        })
        _, received = session.wait(lambda msg: diagnostics(msg, doc, version, name, "elsmith"))
        return name, milliseconds(started, received)

    for name in cases:
        request(name)
    latency = [edit()[1] for _ in range(count)]
    idle = {name: [request(name) for _ in range(count)] for name in cases}
    background = {name: [] for name in cases}
    saved = []
    for _ in range(count * 4):
        if len(saved) >= count and all(len(samples) >= count for samples in background.values()):
            break
        name, _ = edit()
        path.write_text(text)
        started = time.perf_counter_ns()
        session.notify("textDocument/didSave", {"textDocument": doc})
        session.wait(lambda msg: msg.get("method") == "$/progress" and session.progress)
        for target, timings in background.items():
            if len(timings) < count and session.progress:
                sample = request(target)
                if session.progress:
                    timings.append(sample)
        def byte_report(msg):
            return diagnostics(msg, doc, version, name, "elsmith-bytecomp")
        cached = session.byte_report
        _, received = cached if cached and byte_report(cached[0]) else session.wait(byte_report)
        if len(saved) < count:
            saved.append(milliseconds(started, received))
    assert all(len(timings) == count for timings in background.values()), background
    return {
        "static_diagnostics": summarize(latency, LIMITS["static_diagnostics"]),
        "idle": {name: summarize(timings, LIMITS["idle"]) for name, timings in idle.items()},
        "background": {name: summarize(timings, LIMITS["background"]) for name, timings in background.items()},
        "saved_byte_compile": summarize(saved, LIMITS["saved_byte_compile"]),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--samples", type=int, default=25)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/elsmith")
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("--samples must be positive")
    binary = args.binary.resolve()
    lock = json.loads((ROOT / "flake.lock").read_text())["nodes"]
    with tempfile.TemporaryDirectory(prefix="elsmith-bench-") as temporary:
        temporary = Path(temporary)
        project = temporary / "workspace"
        source = Path(os.environ["ELSMITH_TEST_VOWLS"])
        files = sorted(source.rglob("*.el"))
        for file in files:
            destination = project / file.relative_to(source)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(file, destination)
        (project / "vow").mkdir()
        for library in Path(os.environ["ELSMITH_TEST_VOW"]).glob("*.el"):
            shutil.copyfile(library, project / "vow" / library.name)
        (project / "elsmith.toml").write_text('load_paths = [".", "vow"]\n')
        path = project / "vowls-server.el"
        source_bytes = path.stat().st_size
        path.write_text(path.read_text() + PROBE)
        env = dict(os.environ, XDG_CACHE_HOME=str(temporary / "cache"),
                   ELSMITH_CONFIG_DIR=str(temporary / "config"))
        env.pop("EMACSLOADPATH", None)
        subprocess.run([binary, "trust", "add-root", "--path", str(project)],
                       env=env, stdout=subprocess.DEVNULL, check=True, timeout=30)
        cold = json.loads(subprocess.check_output(
            [binary, "catalog", "build-catalog"], env=env, timeout=65,
        ))
        assert cold["Cached"] is False, cold
        warm = []
        for _ in range(args.samples):
            with Bench(binary, project, env) as session:
                warm.append(milliseconds(session.started, session.initialized))
        with Bench(binary, project, env) as session:
            measured = samples(session, path, args.samples)
        report = {
            "host": platform.node(),
            "machine": platform.machine(),
            "emacs": subprocess.check_output(["emacs", "--version"], text=True).splitlines()[0],
            "vowls_revision": lock["vowls"]["locked"]["rev"],
            "vow_revision": lock["vow"]["locked"]["rev"],
            "corpus_files": len(files),
            "vowls_server_bytes": source_bytes,
            "warm_initialize": summarize(warm, LIMITS["warm_initialize"], "median"),
            "cold_catalog": summarize([cold["DurationMs"]], LIMITS["cold_catalog"], "median"),
            **measured,
        }
    output = ROOT / "test-out"
    output.mkdir(exist_ok=True)
    (output / "slo.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
