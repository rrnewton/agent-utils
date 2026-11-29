"""Differential: Rust `wrkviz serve` against the Python oracle.

Both editions serve the same fixture archive over loopback;
status line, headers (except `Date` and `Server`, which embed
the wall clock and the interpreter version), body bytes and the
request log on stderr must agree. Pre-flight failures are the
one deliberate divergence: the Python edition raises (so its
stderr is a traceback ending in the `ValueError` line) while
the Rust edition prints that same message cleanly. The same
holds for an out-of-range or occupied port (interpreter
traceback versus a clean one-line refusal).
"""

from __future__ import annotations

import gzip
import hashlib
import http.client
import os
import re
import selectors
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest

from tests.wrkviz_rust_binary import rust_wrkvizd

AU_ROOT = Path(__file__).resolve().parents[2]
PYTHON_WRKVIZ = AU_ROOT / "py" / "bin" / "wrkviz"

Request = tuple[str, str, dict[str, str]]
Observed = tuple[int, int, str, tuple[tuple[str, str], ...], bytes]

REQUESTS: list[Request] = [
    ("GET", "/", {}),
    ("GET", "/index.html", {}),
    ("GET", "/app.js", {}),
    ("HEAD", "/app.js", {}),
    ("GET", "/app.js", {"Accept-Encoding": "gzip"}),
    ("GET", "/pair.json", {"Accept-Encoding": "gzip"}),
    ("GET", "/pair.json", {}),
    ("GET", "/only.json", {"Accept-Encoding": "gzip"}),
    ("GET", "/only.json", {}),
    ("GET", "/only.json", {"Range": "bytes=2-5"}),
    ("GET", "/app.js", {"Range": "bytes=0-3"}),
    ("GET", "/app.js", {"Range": "bytes=-4"}),
    ("GET", "/app.js", {"Range": "bytes=10000-"}),
    ("GET", "/app.js", {"Range": "bytes=2-1"}),
    ("GET", "/app.js", {"Range": "bytes=0-1,3-4"}),
    ("GET", "/app.js", {"If-Range": '"nope"', "Range": "bytes=0-3"}),
    ("GET", "/empty.txt", {}),
    ("GET", "/empty.txt", {"Range": "bytes=0-"}),
    ("GET", "/empty.txt", {"Range": "bytes=-5"}),
    ("GET", "/link.js", {}),
    ("GET", "/link.js", {"Range": "bytes=0-3"}),
    ("GET", "/sub", {}),
    ("GET", "/sub?x=1", {}),
    ("GET", "/sub/", {}),
    ("GET", "/missing.txt", {}),
    ("GET", "/source_snapshots/secret.txt", {}),
    ("GET", "/" + hashlib.sha256(b"hashed").hexdigest() + ".", {}),
    ("GET", "/" + hashlib.sha256(b"hashed").hexdigest() + ".!bad", {}),
    ("GET", "/f.tar", {}),
    ("GET", "/f.log", {}),
    ("GET", "/json", {}),
    ("GET", "/link.js",
     {"If-Modified-Since": "Wed, 01 Jan 2042 00:00:00 GMT"}),
    ("POST", "/app.js", {}),
    ("GET", "/data.json.gz", {}),
    ("GET", "/" + hashlib.sha256(b"hashed").hexdigest() + ".json", {}),
]


_BANNER_TIMEOUT_S = 15.0
_BANNER_PORT = re.compile(r"http://127\.0\.0\.1:(\d+)/")


def _stop_process(process: subprocess.Popen[bytes]) -> None:
    """Terminate, wait bounded, then kill: no path leaves the child behind."""
    if process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


class _RunningServer:
    """One `wrkviz serve` child on an OS-assigned port, banner-bounded.

    The banner wait is the hang this guards (#1189): reading it with a bare
    ``readline()`` blocks forever when a server never writes a full line
    (buffered stdout, stuck startup), and the old probe-then-bind port range
    raced other gates. Binding port 0 removes the race; the deadline turns a
    silent server into a test failure carrying its stderr so far.
    """

    def __init__(self, command: list[str], archive_dir: Path, timeout_s: float = _BANNER_TIMEOUT_S) -> None:
        self.command = command
        self.archive_dir = archive_dir
        self.timeout_s = timeout_s
        self.process: subprocess.Popen[bytes]
        self.banner = ""
        self.port = 0
        self.stderr_text = ""
        self._stderr_chunks: list[bytes] = []
        self._stderr_thread: threading.Thread | None = None

    def _drain_stderr(self) -> None:
        assert self.process.stderr is not None
        while chunk := self.process.stderr.read(65536):
            self._stderr_chunks.append(chunk)

    def _read_banner(self) -> str:
        assert self.process.stdout is not None
        selector = selectors.DefaultSelector()
        selector.register(self.process.stdout, selectors.EVENT_READ)
        buffer = b""
        deadline = time.monotonic() + self.timeout_s
        try:
            while b"\n" not in buffer:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise AssertionError(
                        f"server banner did not arrive within {self.timeout_s}s; "
                        f"stderr so far: {b''.join(self._stderr_chunks).decode(errors='replace')[-500:]!r}"
                    )
                if not selector.select(timeout=remaining):
                    continue
                chunk = os.read(self.process.stdout.fileno(), 4096)
                if not chunk:
                    raise AssertionError(
                        "server exited "
                        f"({self.process.poll()}) before its banner; "
                        f"stderr: {b''.join(self._stderr_chunks).decode(errors='replace')[-500:]!r}"
                    )
                buffer += chunk
        finally:
            selector.close()
        return buffer.splitlines()[0].decode(errors="replace") + "\n"

    def __enter__(self) -> "_RunningServer":
        self.process = subprocess.Popen(
            [*self.command, "serve", "--output", str(self.archive_dir), "--port", "0"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self._stderr_thread = threading.Thread(target=self._drain_stderr, daemon=True)
        self._stderr_thread.start()
        try:
            self.banner = self._read_banner()
            match = _BANNER_PORT.search(self.banner)
            if match is None:
                raise AssertionError(f"server banner carries no port: {self.banner!r}")
            self.port = int(match.group(1))
        except BaseException:
            self.__exit__(None, None, None)
            raise
        return self

    def __exit__(self, *exc: object) -> None:
        _stop_process(self.process)
        if self._stderr_thread is not None:
            self._stderr_thread.join(timeout=5)
        self.stderr_text = b"".join(self._stderr_chunks).decode(errors="replace")


@pytest.fixture(scope="module")
def rust_wrkviz() -> Path:
    return rust_wrkvizd()


@pytest.fixture(scope="module")
def archive(tmp_path_factory: pytest.TempPathFactory) -> Path:
    root = tmp_path_factory.mktemp("wrkviz-serve-archive")
    (root / "index.html").write_bytes(b"<h1>timeline</h1>\n")
    (root / "app.js").write_bytes(b"console.log('timeline');\n")
    (root / "empty.txt").write_bytes(b"")
    pair = b'{"pair": true}\n'
    (root / "pair.json").write_bytes(pair)
    (root / "pair.json.gz").write_bytes(gzip.compress(pair))
    only = b'{"only": [1, 2, 3]}\n'
    (root / "only.json.gz").write_bytes(gzip.compress(only))
    (root / "data.json.gz").write_bytes(gzip.compress(b'{"data": 1}\n'))
    hashed = hashlib.sha256(b"hashed").hexdigest()
    (root / f"{hashed}.json").write_bytes(b'{"hashed": true}\n')
    (root / f"{hashed}.").write_bytes(b"dot\n")
    (root / f"{hashed}.!bad").write_bytes(b"bang\n")
    (root / "f.tar").write_bytes(b"tar\n")
    (root / "f.log").write_bytes(b"log\n")
    (root / "json").write_bytes(b"json\n")
    (root / "sub").mkdir()
    (root / "sub" / "index.htm").write_bytes(b"<h1>sub</h1>\n")
    (root / "source_snapshots").mkdir()
    (root / "source_snapshots" / "secret.txt").write_bytes(b"secret\n")
    (root / "link.js").symlink_to("app.js")
    return root


def _serve(command: list[str], archive_dir: Path) -> tuple[str, list[Observed], str]:
    server = _RunningServer(command, archive_dir)
    with server:
        banner = server.banner
        observed: list[Observed] = []
        etag = ""
        connection = http.client.HTTPConnection("127.0.0.1", server.port, timeout=10)
        for method, path, headers in REQUESTS:
            connection.request(method, path, headers=headers)
            response = connection.getresponse()
            body = response.read()
            selected = tuple(
                (name.lower(), value)
                for name, value in response.getheaders()
                if name.lower() not in ("date", "server")
            )
            if path == "/app.js" and response.status == 200:
                etag = dict(selected).get("etag", "")
            observed.append((response.version, response.status, response.reason, selected, body))
        connection.request("GET", "/app.js", headers={"If-None-Match": etag})
        response = connection.getresponse()
        selected = tuple(
            (name.lower(), value)
            for name, value in response.getheaders()
            if name.lower() not in ("date", "server")
        )
        observed.append((response.version, response.status, response.reason, selected, response.read()))
        connection.close()
        time.sleep(0.3)
    log = re.sub(r"\[[^\]]*\]", "[T]", server.stderr_text)
    return banner, observed, log


@pytest.mark.load_quarantine(
    issue="#1252",
    reason="#1252: disabled from gating under rule 346 until it is condition-based; the 15 s server-banner wall-clock budget runs out under host load",
)
def test_serve_matches_python(archive: Path, rust_wrkviz: Path) -> None:
    py_banner, py_observed, py_log = _serve(
        [sys.executable, str(PYTHON_WRKVIZ)], archive)
    rs_banner, rs_observed, rs_log = _serve([str(rust_wrkviz)], archive)
    def normalize(banner: str) -> str:
        return re.sub(r"http://127\.0\.0\.1:\d+/", "http://127.0.0.1:P/", banner)

    assert normalize(rs_banner) == normalize(py_banner)
    assert rs_observed == py_observed
    assert rs_log == py_log


def _cli(args: list[str], *, rust: bool,
         rust_wrkviz: Path) -> subprocess.CompletedProcess[str]:
    if rust:
        command = [str(rust_wrkviz), *args]
    else:
        command = [sys.executable, str(PYTHON_WRKVIZ), *args]
    return subprocess.run(
        command, cwd=AU_ROOT, capture_output=True, text=True, check=False,
        timeout=60,
    )


def test_serve_cli_matches_python(rust_wrkviz: Path, archive: Path) -> None:
    for args in (
        ["serve", "--help"],
        ["serve", "-h"],
        ["serve"],
        ["serve", "--output"],
        ["serve", "--output", str(archive), "--port", "abc"],
        ["serve", "--output", str(archive), "--port"],
        ["serve", "--bogus"],
        ["serve", "extra"],
        ["serve", "--output", str(archive), "extra"],
        ["serve", "--open=1", "--output", str(archive)],
        ["serve", "--port", "8765"],
        ["serve", "--he"],
        ["serve", "--help=foo"],
        ["serve", "--output", "--help"],
        ["serve", "--port", "abc", "--help"],
        ["serve", "extra", "--help"],
    ):
        oracle = _cli(args, rust=False, rust_wrkviz=rust_wrkviz)
        result = _cli(args, rust=True, rust_wrkviz=rust_wrkviz)
        assert result.returncode == oracle.returncode, (args, result.stderr)
        assert result.stdout == oracle.stdout, args
        assert result.stderr == oracle.stderr, (args, result.stderr, oracle.stderr)


def test_serve_preflight_messages(rust_wrkviz: Path, tmp_path: Path) -> None:
    cases = (
        (tmp_path / "does-not-exist", "archive directory does not exist"),
        (tmp_path, "archive has no index.html"),
    )
    for output, fragment in cases:
        args = ["serve", "--output", str(output)]
        oracle = _cli(args, rust=False, rust_wrkviz=rust_wrkviz)
        result = _cli(args, rust=True, rust_wrkviz=rust_wrkviz)
        assert oracle.returncode == 1
        assert fragment in oracle.stderr
        assert result.returncode == 2
        assert result.stderr.startswith("wrkviz: ")
        assert fragment in result.stderr


RAW_REQUESTS: list[bytes] = [
    b"GET /app.js FOO\r\n\r\n",
    b"GET\r\n\r\n",
    b"GET /app.js\r\n\r\n",
    b"POST /app.js\r\n\r\n",
    b"GET /app.js HTTP/0.9\r\n\r\n",
    b"GET /app.js HTTP/2.0\r\n\r\n",
    b"GET /app.js HTTP/1.1\nHost: x\n\n",
    b"GET /x HTTP/1.1 EXTRA\r\n\r\n",
    b"GET /app.js HTTP/1.1\r\nHost: x\r\n"
    b"Range: bytes=99999999999999999999999999999999999999999-\r\n\r\n",
    b"GET /app.js HTTP/1.1\r\nHost: x\r\n"
    b"Range: bytes=-99999999999999999999999999999999999999999\r\n\r\n",
    b"<script> /app.js HTTP/1.1\r\n\r\n",
]


def _raw_serve(command: list[str], archive_dir: Path) -> list[bytes]:
    with _RunningServer(command, archive_dir) as server:
        observed: list[bytes] = []
        for request in RAW_REQUESTS:
            with socket.create_connection(("127.0.0.1", server.port), timeout=10) as sock:
                sock.sendall(request)
                chunks: list[bytes] = []
                while True:
                    chunk = sock.recv(65536)
                    if not chunk:
                        break
                    chunks.append(chunk)
                observed.append(b"".join(chunks))
        time.sleep(0.3)
    return [
        re.sub(rb"(Date|Server): [^\r]+", rb"\1: X", response)
        for response in observed
    ]


@pytest.mark.load_quarantine(
    issue="#1252",
    reason="#1252: disabled from gating under rule 346 until it is condition-based; the 15 s server-banner wall-clock budget runs out under host load",
)
def test_serve_raw_requests_match_python(archive: Path, rust_wrkviz: Path) -> None:
    oracle = _raw_serve([sys.executable, str(PYTHON_WRKVIZ)], archive)
    result = _raw_serve([str(rust_wrkviz)], archive)
    assert result == oracle


def test_serve_banner_timeout_kills_child(archive: Path) -> None:
    # A server that never prints its banner must fail within the bound, with
    # the child dead on every path out -- the 2026-11-09 gate hang (#1189).
    fake = [sys.executable, "-c", "import time; time.sleep(60)"]
    server = _RunningServer(fake, archive, timeout_s=1.0)
    started = time.monotonic()
    with pytest.raises(AssertionError, match="banner"):
        with server:
            pass
    assert time.monotonic() - started < 20
    assert server.process.poll() is not None
