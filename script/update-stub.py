#!/usr/bin/env python3
"""Stands in for i-ide.dev when a check wants to see I update itself.

  update-stub.py <package file> <port> [version]

Tells any I that asks that <version> (99.0.0 unless given) is the newest,
and hands out <package file> as that version. Every request is printed, so
the check can read what the app asked for.
"""
import http.server
import json
import sys

package, port = sys.argv[1], int(sys.argv[2])
version = sys.argv[3] if len(sys.argv) > 3 else "99.0.0"


class Stub(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/api/releases/stable/latest/asset"):
            body = json.dumps({"version": version, "url": f"http://127.0.0.1:{port}/package"}).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
        elif self.path.startswith("/package"):
            with open(package, "rb") as file:
                body = file.read()
            self.send_response(200)
            self.send_header("content-type", "application/octet-stream")
        else:
            body = b""
            self.send_response(404)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format, *args):
        print(self.path, flush=True)


http.server.ThreadingHTTPServer(("127.0.0.1", port), Stub).serve_forever()
