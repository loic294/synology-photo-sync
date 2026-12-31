"""Read-only HTTPS endpoint for a private DSM Package Center source."""

import argparse
import json
import shutil
import ssl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit


def select(catalog, base, query):
    arch = query.get("arch", "").lower()
    model = query.get("model", "").strip().lower()
    if arch in {"x64", "x86_64"} and model == "ds1522+":
        arch = "r1000"
    if arch in {"armv8", "aarch64"} and model == "ds418":
        arch = "rtd1296"
    build = query.get("build", "")
    if (arch not in catalog or not build.isdecimal() or len(build) > 9
            or int(build) < 90080 or query.get("major", "7") != "7"):
        return {"packages": []}
    package = catalog[arch].copy()
    package["link"] = base + package["link"]
    package["thumbnail"] = [base + "icon_72.png", base + "icon_256.png"]
    package["thumbnail_retina"] = [base + "icon_256.png"] * 2
    return {"packages": [package]}


class Feed(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        self.connection.settimeout(15)

    def log_request(self, code="-", size="-"):
        # Do not retain device identifiers in Package Center query strings.
        self.log_message("%s %s", self.command, code)

    def headers_for(self, kind, length):
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(length))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

    def do_GET(self):
        url = urlsplit(self.path)
        if url.path == "/":
            try:
                request = url.query
                if self.command == "POST":
                    length = int(self.headers.get("Content-Length", "0"))
                    if not 0 <= length <= 65536:
                        return self.send_error(413)
                    request += "&" + self.rfile.read(length).decode()
                params = parse_qs(request, max_num_fields=128)
            except ValueError:
                return self.send_error(400)
            query = {k: v[0] for k, v in params.items()}
            data = json.dumps(select(self.server.catalog, self.server.base, query)).encode()
            self.headers_for("application/json", len(data))
            if self.command != "HEAD":
                self.wfile.write(data)
            return
        file = self.server.assets.get(url.path)
        if not file or self.command == "POST":
            return self.send_error(404)
        kind = "image/png" if file.suffix == ".png" else "application/octet-stream"
        with file.open("rb") as stream:
            self.headers_for(kind, file.stat().st_size)
            if self.command != "HEAD":
                shutil.copyfileobj(stream, self.wfile)

    do_HEAD = do_POST = do_GET


def serve(root, address, base, cert, key):
    url = urlsplit(base)
    if (url.scheme != "https" or not url.hostname or url.path not in {"", "/"}
            or url.query or url.fragment or url.username is not None):
        raise ValueError("Use the HTTPS origin of this feed, e.g. https://packages.lan:9443/")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(cert, key)
    catalog = json.loads((root / "catalog.json").read_text())
    names = [entry["link"] for entry in catalog.values()] + ["icon_72.png", "icon_256.png"]
    assets = {}
    for name in names:
        path = root / name
        if path.name != name or not path.is_file() or path.is_symlink():
            raise ValueError(f"Invalid feed asset: {name}")
        assets["/" + name] = path
    server = ThreadingHTTPServer(address, Feed)
    server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    server.catalog, server.assets, server.base = catalog, assets, base.rstrip("/") + "/"
    return server


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True)
    parser.add_argument("--bind", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=9443)
    parser.add_argument("--cert", required=True)
    parser.add_argument("--key", required=True)
    args = parser.parse_args()
    with serve(Path(__file__).resolve().parent, (args.bind, args.port),
               args.base, args.cert, args.key) as server:
        server.serve_forever()
