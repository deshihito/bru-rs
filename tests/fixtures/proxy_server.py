#!/usr/bin/env python3
"""Minimal HTTP forward proxy for bru-rs transport tests.

Usage: python3 proxy_server.py [port]   (default 18742)

Accepts absolute-form request targets, forwards them to the origin with
an extra `X-Proxied: yes` header, and relays the response. Used to prove
that bru-rs actually routes through HTTP_PROXY / collection proxies.
"""
import http.client
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _handle(self):
        parsed = urlparse(self.path)
        if not parsed.hostname:
            body = b'{"error": "proxy requires absolute-form target"}'
            self.send_response(400)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        headers = {
            k: v
            for k, v in self.headers.items()
            if k.lower() not in ("host", "proxy-connection", "connection", "content-length")
        }
        headers["X-Proxied"] = "yes"
        if length:
            headers["Content-Length"] = str(length)
        target = parsed.path or "/"
        if parsed.query:
            target += "?" + parsed.query
        conn = http.client.HTTPConnection(parsed.hostname, parsed.port or 80, timeout=10)
        try:
            conn.request(self.command, target, body=raw if length else None, headers=headers)
            resp = conn.getresponse()
            data = resp.read()
        finally:
            conn.close()
        self.send_response(resp.status, resp.reason)
        for k, v in resp.getheaders():
            if k.lower() in ("connection", "transfer-encoding", "content-length"):
                continue
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = _handle
    do_POST = _handle
    do_PUT = _handle
    do_PATCH = _handle
    do_DELETE = _handle


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18742
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
