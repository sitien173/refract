"""Run the remote SSH command locally for transport tests.

Like real ssh, the fake owns the pipes to the remote command: when the fake dies, the remote side
sees EOF on stdin and the caller sees EOF on stdout and stderr.

`-R 0:<host>:<port>` listens on a free loopback port, proxies each connection to `<host>:<port>`, and prints
the allocated port on stderr as ssh does. `FAKE_SSH_REFUSE_FORWARD` prints the refusal warning instead.
"""

from __future__ import annotations

import os
import shlex
import socket
import subprocess
import sys
import threading
from pathlib import Path
from typing import IO


def _copy(source: IO[bytes], target: IO[bytes], *, close: bool) -> None:
    try:
        while chunk := source.read1(65536) if hasattr(source, "read1") else source.read(65536):
            target.write(chunk)
            target.flush()
    except (OSError, ValueError):
        pass
    finally:
        if close:
            try:
                target.close()
            except OSError:
                pass


def _pipe(source: socket.socket, target: socket.socket) -> None:
    try:
        while data := source.recv(65536):
            target.sendall(data)
    except OSError:
        pass
    finally:
        try:
            target.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def _accept(listener: socket.socket, host: str, port: int) -> None:
    while True:
        client, _ = listener.accept()
        upstream = socket.create_connection((host, port))
        for source, target in ((client, upstream), (upstream, client)):
            threading.Thread(target=_pipe, args=(source, target), daemon=True).start()


def _forward(spec: str) -> None:
    _, host, port = spec.split(":")
    if os.environ.get("FAKE_SSH_REFUSE_FORWARD"):
        sys.stderr.write("Warning: remote port forwarding failed for listen port 0\r\n")
    else:
        listener = socket.create_server(("127.0.0.1", 0))
        threading.Thread(target=_accept, args=(listener, host, int(port)), daemon=True).start()
        sys.stderr.write(f"Allocated port {listener.getsockname()[1]} for remote forward to {host}:{port}\r\n")
    sys.stderr.flush()


def main() -> int:
    if os.environ.get("FAKE_SSH_MARKER"):
        Path(os.environ["FAKE_SSH_MARKER"]).write_text("called")
    marker = sys.argv.index("--")
    if sys.argv[marker - 1] == "unknown-host":
        return 255
    if "-R" in sys.argv[:marker]:
        _forward(sys.argv[sys.argv.index("-R") + 1])
    argv = shlex.split(sys.argv[marker + 1])
    argv[0] = sys.executable
    process = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    assert process.stdin and process.stdout and process.stderr
    threading.Thread(target=_copy, args=(sys.stdin.buffer, process.stdin), kwargs={"close": True}, daemon=True).start()
    out = threading.Thread(target=_copy, args=(process.stdout, sys.stdout.buffer), kwargs={"close": False})
    err = threading.Thread(target=_copy, args=(process.stderr, sys.stderr.buffer), kwargs={"close": False})
    out.start()
    err.start()
    out.join()
    err.join()
    return process.wait()


if __name__ == "__main__":
    raise SystemExit(main())
