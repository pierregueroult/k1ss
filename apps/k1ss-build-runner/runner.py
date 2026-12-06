import hmac
import json
import os
import pathlib
import re
import ssl
import subprocess
import tarfile
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CAPACITY = 16 * 1024 * 1024
TOKEN = os.environ["K1SS_BUILD_RUNNER_TOKEN"]
IMAGE = os.environ["K1SS_BUILD_IMAGE"]
CACHE = pathlib.Path(os.environ["K1SS_BUILD_CACHE"])
if not TOKEN or not re.fullmatch(r"docker\.io/[a-z0-9][a-z0-9_.-]*/[a-z0-9][a-z0-9_.-]*", IMAGE):
    raise ValueError("A runner token and a Docker Hub image repository are required")
CACHE.mkdir(mode=0o700, parents=True, exist_ok=True)
SLOT = threading.BoundedSemaphore(1)


def resolve_path(root, value, directory):
    path = (root / value).resolve(strict=True)
    if not path.is_relative_to(root) or (not path.is_dir() if directory else not path.is_file()):
        raise ValueError("Invalid source path")
    return path


def build(body, identity, context, dockerfile):
    cached = CACHE / identity
    if cached.is_file():
        return cached.read_text()
    with tempfile.TemporaryDirectory() as work:
        root = pathlib.Path(work).resolve()
        source = root / "source"
        source.mkdir()
        archive = root / "source.tar"
        archive.write_bytes(body)
        with tarfile.open(archive, mode="r:") as contents:
            contents.extractall(path=source, filter="data")
        context = resolve_path(source, context, True)
        dockerfile = resolve_path(source, dockerfile, False)
        metadata = root / "metadata.json"
        subprocess.run(
            [
                "buildctl", "build", "--frontend", "dockerfile.v0",
                "--local", f"context={context}", "--local", f"dockerfile={dockerfile.parent}",
                "--opt", f"filename={dockerfile.name}", "--opt", "force-network-mode=none",
                "--output", f"type=image,name={IMAGE}:k1ss-{identity},push=true",
                "--metadata-file", str(metadata),
            ],
            check=True, timeout=165, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        digest = json.loads(metadata.read_text())["containerimage.digest"]
        if not re.fullmatch(r"sha256:[a-f0-9]{64}", digest):
            raise ValueError("Invalid published digest")
        image = f"{IMAGE}@{digest}"
        with tempfile.NamedTemporaryFile(mode="w", dir=CACHE, delete=False) as file:
            file.write(image)
        os.replace(file.name, cached)
        return image


class Handler(BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        self.connection.settimeout(20)

    def log_message(self, *_):
        return

    def do_POST(self):
        if self.path != "/build":
            return self.send_error(404)
        if not hmac.compare_digest(self.headers.get("Authorization", ""), f"Bearer {TOKEN}"):
            return self.send_error(401)
        identity = self.headers.get("Idempotency-Key", "")
        commit = self.headers.get("X-K1ss-Commit", "")
        if not re.fullmatch(r"[a-f0-9]{64}", identity) or not re.fullmatch(r"([a-f0-9]{40}|[a-f0-9]{64})", commit):
            return self.send_error(400)
        size = self.headers.get("Content-Length", "")
        if not size.isdecimal() or len(size) > 8 or not 1 <= int(size) <= CAPACITY:
            return self.send_error(413)
        if not SLOT.acquire(blocking=False):
            return self.send_error(503)
        try:
            image = build(
                self.rfile.read(int(size)), identity, self.headers["X-K1ss-Context"],
                self.headers["X-K1ss-Dockerfile"],
            )
        except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.SubprocessError):
            return self.send_error(422, "Build or publication failed")
        finally:
            SLOT.release()
        result = json.dumps({"image": image}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(result)))
        self.end_headers()
        self.wfile.write(result)


if __name__ == "__main__":
    server = ThreadingHTTPServer((os.environ.get("K1SS_BUILD_BIND", "127.0.0.1"), 8443), Handler)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(os.environ["K1SS_BUILD_TLS_CERT"], os.environ["K1SS_BUILD_TLS_KEY"])
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    server.serve_forever()
