import json
import os
import select
import subprocess
import tempfile
from pathlib import Path


def event(method, params=None, request_id=None):
    message = {"jsonrpc": "2.0", "method": method}
    if params is not None:
        message["params"] = params
    if request_id is not None:
        message["id"] = request_id
    return message


def send(proc, message):
    body = json.dumps(message, ensure_ascii=False).encode()
    proc.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    proc.stdin.flush()


def receive(proc):
    def read(size):
        data = bytearray()
        while len(data) < size:
            if not select.select([proc.stdout], [], [], 10)[0]:
                raise TimeoutError("waiting for a proxy response")
            block = os.read(proc.stdout.fileno(), size - len(data))
            if not block:
                raise EOFError("proxy closed before its response")
            data.extend(block)
        return bytes(data)

    headers = bytearray()
    while not headers.endswith(b"\r\n\r\n"):
        headers.extend(read(1))
    name, length = headers.strip().split(b": ")
    assert name == b"Content-Length"
    return json.loads(read(int(length)))


def edit(start_line, start_col, end_line, end_col, text):
    return {
        "range": {
            "start": {"line": start_line, "character": start_col},
            "end": {"line": end_line, "character": end_col},
        },
        "text": text,
    }


def at(line, character):
    return {"line": line, "character": character}


def span(line, start, end):
    return {"start": at(line, start), "end": at(line, end)}


def navigate(proc, uri):
    navigation = Path("tests/fixtures/navigation.el").resolve()
    nav_uri = navigation.as_uri()
    doc = {"uri": nav_uri}
    send(
        proc,
        event(
            "textDocument/didOpen",
            {
                "textDocument": {
                    "uri": nav_uri,
                    "languageId": "emacs-lisp",
                    "version": 1,
                    "text": navigation.read_text().replace("\n", "\r\n"),
                },
            },
        ),
    )
    requests = [
        ("textDocument/definition", {"position": at(11, 3)}),
        (
            "textDocument/references",
            {"position": at(4, 10), "context": {"includeDeclaration": True}},
        ),
        ("textDocument/documentHighlight", {"position": at(8, 9)}),
        ("textDocument/documentHighlight", {"position": at(9, 13)}),
        ("textDocument/definition", {"position": at(9, 28)}),
        ("textDocument/documentSymbol", {}),
        ("textDocument/foldingRange", {}),
        ("textDocument/selectionRange", {"positions": [at(9, 23)]}),
    ]
    results = []
    for offset, (method, params) in enumerate(requests):
        send(proc, event(method, {"textDocument": doc, **params}, 10 + offset))
        reply = receive(proc)
        assert reply["id"] == 10 + offset and "result" in reply, reply
        results.append(reply["result"])
    location = lambda *args: {"uri": nav_uri, "range": span(*args)}
    assert results[0] == [location(6, 7, 23)], results[0]
    assert results[1] == [location(4, 8, 24), location(9, 31, 47)], results[1]
    assert results[2] == [
        {"range": span(8, 9, 10), "kind": 3},
        {"range": span(9, 10, 11), "kind": 2},
    ], results[2]
    assert results[3] == [
        {"range": span(9, 13, 14), "kind": 2},
        {"range": span(9, 18, 19), "kind": 2},
        {"range": span(9, 21, 22), "kind": 1},
    ], results[3]
    assert results[4] == [location(6, 30, 32)], results[4]
    code = results[5][0]
    assert code["name"] == "Code:", results[5]
    assert [child["name"] for child in code["children"]] == [
        "navigation-count",
        "navigation-greet",
        "navigation",
    ], code
    assert {"startLine": 6, "endLine": 9} in results[6], results[6]
    assert results[7][0]["range"] == span(9, 23, 27), results[7]
    assert results[7][0]["parent"]["range"] == span(9, 4, 48), results[7]
    send(proc, event("textDocument/didClose", {"textDocument": doc}))


def main():
    with tempfile.TemporaryDirectory() as directory:
        log = Path(directory, "server.log")
        cmd = [
            "lsp-touchstone",
            "proxy",
            "run-proxy",
            "--record-file",
            "test-out/proxy.ndjson",
            "--server-command-args",
            "target/debug/elsmith",
            "server",
            "run-server",
            "--log-file",
            str(log),
        ]
        env = dict(os.environ, ELSMITH_CONFIG_DIR=directory)
        with subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env
        ) as proc:
            try:
                fixture = Path("tests/fixtures/sample.el").resolve()
                uri = fixture.as_uri()
                root = fixture.parent.as_uri()
                send(
                    proc,
                    event(
                        "initialize",
                        {
                            "processId": None,
                            "rootUri": root,
                            "capabilities": {},
                            "initializationOptions": {"trustWorkspace": True},
                        },
                        1,
                    ),
                )
                reply = receive(proc)
                assert (
                    reply["id"] == 1
                    and reply["result"]["capabilities"]["positionEncoding"] == "utf-16"
                ), reply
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
                                "text": fixture.read_text().replace("\n", "\r\n"),
                            },
                        },
                    ),
                )
                send(
                    proc,
                    event(
                        "textDocument/didChange",
                        {
                            "textDocument": {"uri": uri, "version": 2},
                            "contentChanges": [
                                {"text": ';; 日本😀\r\n(message "old")\r\n'},
                                edit(0, 5, 0, 7, "😀😀"),
                                edit(0, 9, 1, 0, "\r\n;; extra\r\n"),
                                edit(2, 10, 2, 13, "new"),
                                edit(3, 0, 3, 0, ";; tail\r\n"),
                            ],
                        },
                    ),
                )
                send(
                    proc, event("textDocument/didSave", {"textDocument": {"uri": uri}})
                )
                send(
                    proc,
                    event(
                        "workspace/didChangeConfiguration",
                        {
                            "settings": {
                                "trustWorkspace": True,
                                "emacs_path": "./workspace-emacs",
                            },
                        },
                    ),
                )
                send(
                    proc, event("textDocument/didClose", {"textDocument": {"uri": uri}})
                )
                navigate(proc, uri)
                send(proc, event("shutdown", request_id=2))
                assert receive(proc) == {"jsonrpc": "2.0", "id": 2, "result": None}
                send(proc, event("exit"))
                assert proc.wait(timeout=10) == 0
            finally:
                if proc.poll() is None:
                    proc.kill()
        lines = log.read_text().splitlines()
        assert lines == ["Trust epoch 0, 0/1 file workspace roots trusted"] * 2, lines


if __name__ == "__main__":
    main()
