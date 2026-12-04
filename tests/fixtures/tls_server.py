#!/usr/bin/env python3
"""HTTPS server requiring a client certificate (mTLS) for bru-rs tests.

Usage: python3 tls_server.py <port> <certdir>

Expects in <certdir>: ca.crt, server.crt, server.key (server cert signed
by the CA, SAN for 127.0.0.1). Any request with a valid client cert gets
{"ok": true, "clientVerified": true}; the TLS handshake itself fails
without one.
"""
import json
import ssl
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def _handle(self):
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)
        data = json.dumps({"ok": True, "clientVerified": True}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = _handle
    do_POST = _handle


if __name__ == "__main__":
    port = int(sys.argv[1])
    certdir = sys.argv[2]
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(
        os.path.join(certdir, "server.crt"), os.path.join(certdir, "server.key")
    )
    ctx.verify_mode = ssl.CERT_REQUIRED
    ctx.load_verify_locations(os.path.join(certdir, "ca.crt"))
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.socket = ctx.wrap_socket(server.socket, server_side=True)
    server.serve_forever()
