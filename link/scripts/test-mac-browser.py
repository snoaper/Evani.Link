"""Verify the native Mac default browser with a loopback-only, script-free page."""
import os
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

if os.getenv("GITHUB_ACTIONS") != "true" or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
    raise SystemExit("This browser check runs only on the disposable Mac builder.")

path = "/work%20item?first=a&second=b"
loaded = threading.Event()
section = threading.Event()


class Page(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        body = b""
        if self.path == path:
            loaded.set()
            # A fragment is never part of the HTTP request. Only the matching
            # target gets a background, which lets us observe the page section.
            body = (b'<!doctype html><meta charset="utf-8"><title>Link tab test</title>'
                    b'<style>#detail:target { background-image:url(/exact-anchor-hit) }</style>'
                    b'<div id="detail">Link browser test</div>')
        elif self.path == "/exact-anchor-hit" and loaded.is_set():
            section.set()
        self.send_response(200 if body else 204)
        # Install the sandbox and script restrictions before the first byte
        # of every page. Pointer lock is never allowed in this test context.
        self.send_header("Content-Security-Policy",
                         "sandbox; default-src 'none'; style-src 'unsafe-inline'; "
                         f"img-src http://127.0.0.1:{self.server.server_port}")
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        if body:
            self.wfile.write(body)


with ThreadingHTTPServer(("127.0.0.1", 0), Page) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        address = f"http://127.0.0.1:{server.server_port}{path}#detail"
        subprocess.run([sys.argv[1], sys.argv[2], address], timeout=42, check=True)
        if not loaded.wait(25):
            raise SystemExit("The default browser did not request the exact path and query.")
        if not section.wait(12):
            raise SystemExit("The default browser did not reach the fragment.")
        print("Mac default browser loaded the exact path, query and fragment.")
    finally:
        server.shutdown()
