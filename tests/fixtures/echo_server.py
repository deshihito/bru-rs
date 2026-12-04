#!/usr/bin/env python3
"""Deterministic echo server for bru-rs comparison tests.

Usage: python3 echo_server.py [port]   (default 18741)

Endpoints:
  /echo[...]        -> JSON describing the request (method, path, query,
                       lower-cased headers, body, form)
  /protected/bearer -> 200 only for `Authorization: Bearer secret-token-123`
  /protected/basic  -> 200 only for basic auth alice / wonderland
  /token            -> {"token": "chained-value-123", "user": {"id": 7}}
"""
import base64
import hashlib
import json
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

BEARER = "Bearer secret-token-123"
BASIC = "Basic " + base64.b64encode(b"alice:wonderland").decode()

OAUTH_TOKEN_HITS = {"count": 0}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):  # keep stdout clean
        pass

    def _send_json(self, code, obj):
        data = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def _handle(self):
        parsed = urlparse(self.path)
        path = parsed.path
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        headers = {k.lower(): v for k, v in self.headers.items()}

        if path == "/protected/bearer":
            if headers.get("authorization") == BEARER:
                self._send_json(200, {"ok": True})
            else:
                self._send_json(401, {"ok": False})
            return
        if path == "/protected/basic":
            if headers.get("authorization") == BASIC:
                self._send_json(200, {"ok": True})
            else:
                self._send_json(401, {"ok": False})
            return
        if path == "/protected/digest":
            # Fixed-nonce Digest endpoint (RFC 7616, MD5, qop=auth). The
            # expected response is computed independently here from the
            # Authorization header the client sends back.
            realm = "testrealm@host.com"
            nonce = "dcd98b7102dd2f0e8b11d0f600bfb0c093"
            auth = headers.get("authorization", "")
            if not auth.startswith("Digest "):
                data = json.dumps({"ok": False}).encode()
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
                self.send_header(
                    "WWW-Authenticate",
                    f'Digest realm="{realm}", nonce="{nonce}", '
                    f'qop="auth", algorithm=MD5, opaque="op123"',
                )
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                return
            fields = dict(re.findall(r'(\w+)="([^"]*)"', auth))
            fields.update(dict(re.findall(r"(\w+)=([^\s,\"]+)", auth)))
            ha1 = hashlib.md5(
                f"{fields.get('username')}:{realm}:Circle Of Life".encode()
            ).hexdigest()
            ha2 = hashlib.md5(
                f"{self.command}:{fields.get('uri')}".encode()
            ).hexdigest()
            expected = hashlib.md5(
                f"{ha1}:{nonce}:{fields.get('nc')}:{fields.get('cnonce')}"
                f":auth:{ha2}".encode()
            ).hexdigest()
            if (
                fields.get("username") == "Mufasa"
                and fields.get("nonce") == nonce
                and fields.get("response") == expected
            ):
                self._send_json(200, {"ok": True, "user": fields["username"]})
            else:
                self._send_json(403, {"ok": False})
            return
        if path == "/token":
            self._send_json(200, {"token": "chained-value-123", "user": {"id": 7}})
            return
        if path == "/oauth/token":
            OAUTH_TOKEN_HITS["count"] += 1
            self._send_json(200, {
                "access_token": "tok-abc",
                "token_type": "Bearer",
                "expires_in": 3600,
            })
            return
        if path == "/oauth/hits":
            self._send_json(200, {"hits": OAUTH_TOKEN_HITS["count"]})
            return
        if path == "/set-cookie":
            data = json.dumps({"ok": True}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Set-Cookie", "session=abc123; Path=/")
            self.send_header("Set-Cookie", "pref=dark; Path=/")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        if path == "/redirect-to":
            target = parse_qs(parsed.query).get("to", ["/echo"])[0]
            self.send_response(302)
            self.send_header("Location", target)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if path.startswith("/chain/"):
            try:
                n = int(path.rsplit("/", 1)[1])
            except ValueError:
                n = 0
            if n > 0:
                self.send_response(302)
                self.send_header("Location", f"/chain/{n - 1}")
                self.send_header("Content-Length", "0")
                self.end_headers()
            else:
                self._send_json(200, {"done": True})
            return
        if path == "/echo" or path.startswith("/echo/"):
            body = None
            if raw:
                text = raw.decode("utf-8", "replace")
                try:
                    body = json.loads(text)
                except ValueError:
                    body = text
            form = None
            ctype = headers.get("content-type", "")
            if raw and "application/x-www-form-urlencoded" in ctype:
                qs = parse_qs(raw.decode("utf-8", "replace"))
                form = {k: v[0] if len(v) == 1 else v for k, v in qs.items()}
            parts = None
            if raw and "multipart/form-data" in ctype and "boundary=" in ctype:
                boundary = ctype.split("boundary=", 1)[1].strip().encode()
                parts = []
                for segment in raw.split(b"--" + boundary):
                    segment = segment.strip(b"\r\n")
                    if not segment or segment == b"--":
                        continue
                    if segment.endswith(b"--"):
                        segment = segment[:-2].strip(b"\r\n")
                    head, _, content = segment.partition(b"\r\n\r\n")
                    part = {"name": None, "filename": None, "contentType": None,
                            "content": content.decode("utf-8", "replace")}
                    for line in head.decode("utf-8", "replace").split("\r\n"):
                        low = line.lower()
                        if low.startswith("content-disposition:"):
                            for token in line.split(";"):
                                token = token.strip()
                                if token.startswith("name="):
                                    part["name"] = token[6:-1] if token.endswith('"') else token[5:]
                                elif token.startswith("filename="):
                                    part["filename"] = token[10:-1] if token.endswith('"') else token[9:]
                        elif low.startswith("content-type:"):
                            part["contentType"] = line.split(":", 1)[1].strip()
                    parts.append(part)
            query = {k: v[0] if len(v) == 1 else v for k, v in parse_qs(parsed.query).items()}
            self._send_json(200, {
                "method": self.command,
                "path": path,
                "query": query,
                "headers": headers,
                "body": body,
                "form": form,
                "parts": parts,
            })
            return
        self._send_json(404, {"error": "not found"})

    do_GET = _handle
    do_POST = _handle
    do_PUT = _handle
    do_PATCH = _handle
    do_DELETE = _handle


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18741
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
