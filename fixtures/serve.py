#!/usr/bin/env python3
"""Loopback-only HTTP fixture for manual browser acceptance."""

import argparse
import http.client
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Lock, Thread
from time import monotonic, sleep


ROOT = Path(__file__).resolve().parent
HOSTS = ("127.0.0.1", "localhost")
HTML = "text/html; charset=utf-8"
SVG = "image/svg+xml"
TEXT = "text/plain; charset=utf-8"
SLOW_SECONDS = 1
POST_BODY = b"fixture=accepted"
COUNTER_KEYS = {
    "documents": ("GET /", "GET /target.html", "GET /frame", "GET /slow"),
    "resources": ("GET /image.svg", "GET /target-image.svg", "GET /frame-image.svg"),
    "actions": ("GET /redirect", "GET /redirect-cross-host", "POST /submit", "GET /submit"),
}
FRAME = b"""<!doctype html>
<html lang="en"><meta charset="utf-8"><title>Fixture frame</title>
<body>Fixture iframe <img src="/frame-image.svg" width="72" height="36" alt="Fixture image">
</body></html>
"""


class FixtureServer(ThreadingHTTPServer):
    def __init__(self, port):
        self.lock = Lock()
        self.counters = {
            group: dict.fromkeys(keys, 0) for group, keys in COUNTER_KEYS.items()
        }
        super().__init__((HOSTS[0], port), FixtureHandler)

    def record(self, method, path):
        key = f"{method} {path}"
        with self.lock:
            for counts in self.counters.values():
                if key in counts:
                    counts[key] += 1
                    break

    def snapshot(self):
        with self.lock:
            return (json.dumps(self.counters, indent=2) + "\n").encode()


class FixtureHandler(BaseHTTPRequestHandler):
    def log_request(self, code="-", size="-"):
        # /counts is the measurement interface; leave server errors visible.
        pass

    def reply(self, body, content_type=TEXT, status=200, location=None):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        if location is not None:
            self.send_header("Location", location)
        self.end_headers()
        self.wfile.write(body)

    def route(self):
        host, _, port = self.headers.get("Host", "").lower().partition(":")
        if host not in HOSTS or (port or "80") != str(self.server.server_port):
            self.reply(b"Use the fixture's loopback URL.\n", status=400)
            return None
        path = self.path.partition("?")[0]
        self.server.record(self.command, path)
        return path, host

    def do_GET(self):
        route = self.route()
        if route is None:
            return
        path, host = route
        other_host = HOSTS[1] if host == HOSTS[0] else HOSTS[0]
        other_origin = f"http://{other_host}:{self.server.server_port}"
        if path in ("/", "/target.html"):
            name = "index.html" if path == "/" else "target.html"
            body = (ROOT / name).read_bytes()
            body = body.replace(b"__OTHER_ORIGIN__", other_origin.encode())
            self.reply(body, HTML)
        elif path == "/frame":
            self.reply(FRAME, HTML)
        elif path in ("/image.svg", "/target-image.svg", "/frame-image.svg"):
            self.reply((ROOT / "image.svg").read_bytes(), SVG)
        elif path == "/counts":
            self.reply(self.server.snapshot(), "application/json")
        elif path in ("/redirect", "/redirect-cross-host"):
            prefix = other_origin if path == "/redirect-cross-host" else ""
            self.reply(b"", status=302, location=prefix + "/target.html")
        elif path == "/slow":
            sleep(SLOW_SECONDS)
            self.reply(b"Slow document loaded.\n")
        elif path == "/submit":
            self.reply(b"Expected POST, not GET.\n", status=405)
        else:
            self.reply(b"Not found.\n", status=404)

    def do_POST(self):
        route = self.route()
        if route is None:
            return
        path, _ = route
        if path != "/submit":
            self.reply(b"Not found.\n", status=404)
        elif (
            self.headers.get("Content-Length") != str(len(POST_BODY))
            or self.rfile.read(len(POST_BODY)) != POST_BODY
        ):
            self.reply(b"Unexpected fixture form body.\n", status=400)
        else:
            self.reply(b"POST accepted.\n")


def self_test():
    def check(condition, message):
        if not condition:
            raise AssertionError(message)

    with FixtureServer(0) as server:
        check(server.server_address[0] == "127.0.0.1", "server must bind IPv4 loopback")
        port = server.server_port
        thread = Thread(target=server.serve_forever)
        thread.start()

        def request(path, host="127.0.0.1", method="GET", body=None, status=200):
            connection = http.client.HTTPConnection(host, port, timeout=5)
            try:
                headers = {"Content-Type": "application/x-www-form-urlencoded"} if body else {}
                connection.request(method, path, body=body, headers=headers)
                response = connection.getresponse()
                check(response.status == status, f"{method} {path}: HTTP {response.status}")
                check(response.getheader("Cache-Control") == "no-store", f"{path}: cacheable")
                return response.read(), response.getheader("Location")
            finally:
                connection.close()

        try:
            baseline = json.loads(request("/counts")[0])
            check(
                all(n == 0 for group in baseline.values() for n in group.values()),
                "new server must start with zero counts",
            )
            source = request("/?spa=1", host="localhost")[0]
            check(f'href="http://127.0.0.1:{port}/target.html"'.encode() in source, "source link")
            request("/image.svg", host="localhost")
            check(
                json.loads(request("/counts")[0])["documents"]["GET /target.html"] == 0,
                "source or asset requests must not increment target document count",
            )
            target = request("/target.html")[0]
            check(f'href="http://localhost:{port}/"'.encode() in target, "target link")
            request("/target-image.svg")
            request("/frame")
            request("/frame-image.svg")
            check(request("/redirect", status=302)[1] == "/target.html", "local redirect")
            check(
                request("/redirect-cross-host", status=302)[1]
                == f"http://localhost:{port}/target.html",
                "cross-host redirect",
            )
            check(
                request("/submit", method="POST", body=b"fixture=accepted")[0]
                == b"POST accepted.\n",
                "form submission",
            )
            request("/submit", status=405)
            start = monotonic()
            request("/slow")
            check(monotonic() - start >= SLOW_SECONDS, "slow document did not wait")
            expected = {
                "documents": {"GET /": 1, "GET /target.html": 1, "GET /frame": 1, "GET /slow": 1},
                "resources": {"GET /image.svg": 1, "GET /target-image.svg": 1, "GET /frame-image.svg": 1},
                "actions": {
                    "GET /redirect": 1, "GET /redirect-cross-host": 1,
                    "POST /submit": 1, "GET /submit": 1,
                },
            }
            check(json.loads(request("/counts")[0]) == expected, "counter mismatch")
            check(json.loads(request("/counts")[0]) == expected, "reading /counts changed counts")
        finally:
            server.shutdown()
            thread.join()
    check(server.fileno() == -1, "listening socket was not closed")
    print("Fixture self-test passed.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8000, help="loopback port (0 picks a free port)")
    parser.add_argument("--self-test", action="store_true", help="run HTTP checks on a free port")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    with FixtureServer(args.port) as server:
        port = server.server_port
        print(f"Fixture: http://localhost:{port}/ or http://127.0.0.1:{port}/", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
