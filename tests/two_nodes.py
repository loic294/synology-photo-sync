"""Run the native service twice against isolated temporary shares."""
import json
import os
import re
from pathlib import Path
import secrets
import signal
import socket
import ssl
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen
from urllib.error import HTTPError, URLError


def wait(predicate, timeout=35):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return
        time.sleep(.2)
    raise AssertionError(f"Condition timed out at line {predicate.__code__.co_firstlineno}")


class Node:
    def __init__(self, base, name):
        # DSM stores package data and user shares on the same volume.
        self.data = base / "volume" / ("@" + name)
        self.data.mkdir(parents=True)
        self.share = base / "volume" / name
        self.share.mkdir(parents=True)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            self.port = sock.getsockname()[1]
        self.address = f"https://127.0.0.1:{self.port}"
        helper = self.data / "test-admin"
        helper.write_text("""#!/bin/sh
test "$HTTP_COOKIE" = "id=test-session" || exit 10
test "$HTTP_X_SYNO_TOKEN" = "test-csrf" || exit 11
test "$REMOTE_ADDR" = "127.0.0.1" || exit 12
""")
        helper.chmod(0o700)
        self.start()
        address = self.address.replace("https://", "http://") if name == "alpha" else self.address
        self.invite = self.action("setup", name=name, address=address, port=self.port)["token"]
        assert self.api("state")["address"] == self.address

    def start(self):
        self.proc = subprocess.Popen([os.getenv("TWINSYNC_TEST_BIN","target/debug/twinsync")], env=dict(
            os.environ, TWINSYNC_DATA=str(self.data), TWINSYNC_PORT=str(self.port),
            TWINSYNC_UI_SOCKET=str(self.data / "ui.sock"),
            TWINSYNC_AUTH_HELPER=str(self.data / "test-admin"),
            TWINSYNC_VOLUME=str(self.data.parent)))
        self.token = ""
        ticket = secrets.token_hex(32)
        (self.data / ("login-" + ticket)).write_text("test-admin\n")

        def login():
            assert self.proc.poll() is None
            try:
                self.token = self.api("login", {"token": ticket})["token"]
                return True
            except URLError:
                return False
        wait(login)

    def stop(self):
        self.proc.terminate()
        self.proc.wait(timeout=10)

    def api(self, path, data=None, timeout=15):
        req = Request(self.address + "/api/" + path, None if data is None else json.dumps(data).encode(),
                      {"Authorization": "Bearer " + self.token, "Content-Type": "application/json"})
        try:
            with urlopen(req, context=ssl._create_unverified_context(), timeout=timeout) as response:
                return json.load(response)
        except HTTPError as e:
            raise AssertionError((path, e.read())) from e

    def action(self, action, **params):
        return self.api("action", dict(action=action, **params))


def proxy_browser(node):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    desktop = f"http://127.0.0.1:{port}"
    work = node.data
    proxy = Path("packaging/twinsync.conf").read_text().replace(
        "/var/packages/TwinSync/var/ui.sock", str(work / "ui.sock"))
    (work / "desktop").write_text('<!doctype html><style>v-app-window{display:block;height:700px}</style><body></body>')
    (work / "nginx.conf").write_text(f"""
        daemon off; master_process off; pid nginx.pid; error_log stderr;
        events {{}}
        http {{
          access_log off;
          server {{
            listen 127.0.0.1:{port};
            root {work}; default_type text/html;
            location = / {{ try_files /desktop =404; }}
            location = /webapi/entry.cgi {{
              default_type application/json;
              return 200 '{{"success":false,"error":{{"code":400}}}}';
            }}
            location = /webman/login.cgi {{
              default_type application/json;
              if ($arg_enable_syno_token != yes) {{ return 400; }}
              if ($cookie_id != test-session) {{ return 200 '{{"result":"error"}}'; }}
              return 200 '{{"result":"success","SynoToken":"test-csrf"}}';
            }}
            location /webman/ {{ return 403; }}
            {proxy}
            location / {{ return 404; }}
          }}
        }}
    """)
    server = subprocess.Popen(["nginx","-p",str(work),"-c",str(work / "nginx.conf")])
    try:
        def ready():
            assert server.poll() is None
            try:
                with urlopen(desktop, timeout=1) as response:
                    return response.status == 200
            except URLError:
                return False
        wait(ready, 5)
        subprocess.run(["node", "ui/test/live.mjs"], check=True, timeout=35,
                       env=dict(os.environ, TEST_DESKTOP=desktop))
    finally:
        server.terminate()
        server.wait(timeout=5)


def pause_folder(a,b):
    a.action("pair",address=b.address,token=b.invite,coordinator=True)
    wait(lambda:a.api("state")["online"])
    other = [n.share.parent / ("other-" + n.share.name) for n in (a,b)]
    for folder in other:
        folder.mkdir()
    a.action("root",local=str(a.share),remote=str(b.share),hours=24)
    wait(lambda:a.api("state")["online"])
    root=a.api("state")["roots"][0]["id"]
    a.action("root",local=str(other[0]),remote=str(other[1]),hours=24)
    wait(lambda:a.api("state")["online"])

    def status(node):
        return next(r for r in node.api("state")["roots"] if r["id"]==root)

    def stopped():
        state=status(a)
        return state["paused"] and not any(q["active"] for q in state["queues"])

    try:
        b.action("pause",root=root)
    except AssertionError as e:
        assert "Coordinator only" in str(e)
    else:
        raise AssertionError("Replica paused the folder")
    with (b.share/"large").open("wb") as file:
        file.truncate(256*1024*1024)
        file.seek(-4,2)
        file.write(b"done")
    def partial():
        return any(p.stat().st_size>0 for p in (a.share/".twinsync").glob("*.part"))
    wait(partial)
    a.action("pause",root=root)
    wait(stopped)
    assert status(b)["paused"]
    stage=next((a.share/".twinsync").glob("*.part"))
    offset=stage.stat().st_size
    assert 0<offset<(b.share/"large").stat().st_size
    def queued():
        return next(i for i in a.api(f"list?queue=sync&root={root}")["items"] if i["path"]=="large")
    job=queued()
    assert job["bytes"]==offset
    for node in a,b:
        item=next(i for i in node.api(f"list?queue=sync&root={root}")["items"] if i["path"]=="large")
        assert item["sourceLocal"] == (node is b)
        summary=node.api(f"list?queue=sync&root={root}&offset=50&limit=1")["transfer"]
        assert summary["done"]==offset and summary["total"]==256*1024*1024,summary
    (a.share/"local").write_text("a")
    (b.share/"remote").write_text("b")
    (other[1]/"unaffected").write_text("other")
    wait(lambda:(other[0]/"unaffected").exists())
    assert not (a.share/"remote").exists() and not (b.share/"local").exists()
    assert stage.stat().st_size==offset
    a.stop()
    a.start()
    wait(lambda:a.api("state")["online"])
    assert stopped() and queued()["id"]==job["id"] and stage.stat().st_size==offset
    a.action("resume",root=root)
    wait(lambda:(a.share/"large").exists() and (b.share/"local").exists() and (a.share/"remote").exists())
    assert not status(b)["paused"] and not status(a)["conflicts"]
    with (a.share/"large").open("rb") as file:
        file.seek(-4,2)
        assert file.read()==b"done"


def exercise(a, b):
    a.action("pair", address=b.address.replace("https://", "http://"), token=b.invite, coordinator=True)
    wait(lambda: a.api("state")["online"] and b.api("state")["online"])
    for side,node in (("local",a),("remote",b)):
        listing = a.api(f"browse?side={side}&path={node.share.parent}")
        assert not listing["selectable"] and str(node.share) in listing["paths"]
        assert str(node.data) not in listing["paths"]
        assert a.api(f"browse?side={side}&path={node.share}")["selectable"]

    def reject(local, remote, reason):
        try:
            a.action("root",local=str(local),remote=str(remote),hours=24)
        except AssertionError as e:
            assert reason in str(e), e
        else:
            raise AssertionError("Unsafe folder accepted")
    reject(a.share.parent,b.share,"Select a share")
    reject(a.data,b.share,"package data")
    reject(a.share,b.share / "missing","Remote NAS")
    reject(a.share / "missing",b.share,"not found")
    link = a.share / "link"
    link.symlink_to(b.share)
    reject(link,b.share,"symbolic link")
    link.unlink()
    if os.geteuid()!=0:
        a.share.chmod(0o500)
        try:
            reject(a.share,b.share,"Read/Write")
        finally:
            a.share.chmod(0o700)
    a.share = a.share / "Album - Numérisations"
    b.share = b.share / "Photo Library"
    a.share.mkdir()
    b.share.mkdir()
    for n, body in [(a, "alpha"), (b, "beta")]:
        (n.share / "conflict.txt").write_text(body)
    # The initial matching file has exactly the same creation timestamp on both sides.
    (a.share / "identical").write_text("same")
    os.link(a.share / "identical", b.share / "identical")
    (a.share / "album").mkdir()
    (a.share / "album/empty").mkdir()
    payload = os.urandom(25_500_000)
    (a.share / "album/file.bin").write_bytes(payload)
    (b.share / "other.txt").write_text("peer")
    a.action("root", local=str(a.share), remote=str(b.share), hours=24)
    root = a.api("state")["roots"][0]["id"]
    wait(lambda: (b.share / "album/file.bin").exists() and (a.share / "other.txt").exists())
    assert (b.share / "album/file.bin").read_bytes() == payload
    wait(lambda: (b.share / "album/empty").is_dir())
    wait(lambda: a.api("state")["roots"][0]["done"] == 3)
    status = b.api("state")["roots"][0]
    assert (status["done"],status["syncing"],status["conflicts"]) == (3,0,1),status
    def logs(node):
        return "\n".join(p.read_text() for p in (node.data / "logs").glob("sync.*"))
    for direction, receiver, size, chunks in [("push", b, len(payload), 7), ("pull", a, 4, 1)]:
        line = next(line for line in logs(a).splitlines()
                    if "Transfer timing" in line and f'direction="{direction}"' in line)
        assert f"bytes={size} chunks={chunks} " in line and "missing_peer_samples=0" in line, line
        assert f"batch_limit=4 batches={(chunks+3)//4} " in line, line
        assert float(re.search(r"copy_mbps=([0-9.e+-]+)", line).group(1)) > 0
        for field in ("read_us", "http_us", "write_us", "flush_us", "commit_us"):
            assert re.search(rf"\b{field}=\d+", line), line
        job = re.search(r'job="[^"]+"', line).group()
        verification = next(row for row in logs(receiver).splitlines()
                            if "Destination verification" in row and job in row)
        assert "verify_us=" in verification and "final_flush_us=" in verification
        assert "file.bin" not in line + verification and "other.txt" not in line + verification
    conflicts = b.api("list?queue=conflicts")
    assert conflicts["total"] == 1, conflicts
    if os.getenv("TWINSYNC_BROWSER_TEST"):
        proxy_browser(b)
    b.action("resolve", choice="both", ids=[conflicts["items"][0]["id"]])
    wait(lambda: len(list(a.share.glob("conflict*.txt"))) == 2)
    for node in a, b:
        assert (node.share / "conflict.txt").read_text() == "alpha"
        assert next(node.share.glob("conflict (*")).read_text() == "beta"
    (a.share / "other.txt").write_text("edited")
    wait(lambda: (b.share / "other.txt").read_text() == "edited")
    (a.share / "other.txt").unlink()
    wait(lambda: not (b.share / "other.txt").exists())
    assert b.api("list?queue=trash")["total"] >= 2
    original = (b.share / "album/file.bin").stat().st_mtime_ns
    os.utime(a.share / "album/file.bin", (1_700_000_000, 1_700_000_000))
    (a.share / "album/new.txt").write_text("new")
    wait(lambda: (b.share / "album/new.txt").exists())
    assert (b.share / "album/file.bin").stat().st_mtime_ns == original
    b.stop()
    (a.share / "offline.txt").write_text("pending")
    (a.share / "album/new.txt").unlink()
    (b.share / "album/new.txt").write_text("surviving edit")
    b.start()
    wait(lambda: (b.share / "offline.txt").exists())
    wait(lambda: a.api("list?queue=conflicts")["total"] == 1)
    conflict = a.api("list?queue=conflicts")["items"][0]
    assert conflict["path"] == "album/new.txt" and conflict["local"] is None
    a.action("resolve", choice="both", ids=[conflict["id"]])
    wait(lambda: (a.share / "album/new.txt").exists())
    assert (a.share / "album/new.txt").read_text() == "surviving edit"
    rules = ["@eaDir", "#recycle", "#snapshot", ".DS_Store", "Thumbs.db", "desktop.ini",
             "$RECYCLE.BIN", "System Volume Information", "*.myliobak", "*.tmp", "._*", ".MYLock_*"]
    # Hold a scan open on the disposable peer while the coordinator saves.
    wait(lambda: not any(q["total"] > q["done"] for q in a.api("state")["roots"][0]["queues"]))
    b.proc.send_signal(signal.SIGSTOP)
    try:
        a.action("verify", root=root)
        wait(lambda: any(q["active"] for q in a.api("state")["roots"][0]["queues"]), 5)
        started = time.monotonic()
        a.api("action", {"action":"ignore", "ignore":rules}, timeout=2)
        assert time.monotonic() - started < 2
        pending = a.api("state")
        assert pending["ignorePending"] and pending["ignore"] == rules
    finally:
        b.proc.send_signal(signal.SIGCONT)
    wait(lambda: not a.api("state")["ignorePending"] and a.api("state")["online"])
    wait(lambda: b.api("state")["online"] and b.api("state")["ignore"] == rules)
    (a.share / "hidden.TMP").write_text("ignored")
    (a.share / "included").write_text("included")
    wait(lambda: (b.share / "included").exists())
    assert not (b.share / "hidden.TMP").exists()
    wait(lambda: a.api("state")["roots"][0]["done"] == 7)
    a.action("verify", root=root)
    wait(lambda: not any(q["active"] for q in a.api("state")["roots"][0]["queues"]))
    a.action("handover")
    wait(lambda: b.api("state")["coordinator"] and b.api("state")["online"])
    (b.share / "new.txt").write_text("coordinator")
    wait(lambda: (a.share / "new.txt").exists())
    wait(lambda: b.api("state")["roots"][0]["done"] == 8)
    assert b.api("list?queue=conflicts")["total"] == 0


def large_transfer(a, b):
    a.action("pair", address=b.address, token=b.invite, coordinator=True)
    wait(lambda: a.api("state")["online"] and b.api("state")["online"])
    size = 10_000_000_000
    with (b.share / "large").open("wb") as file:
        file.truncate(size)
        file.seek(size - 4)
        file.write(b"done")
    start = time.monotonic()
    a.action("root", local=str(a.share), remote=str(b.share), hours=24)
    wait(lambda: any(p.stat().st_size > 50_000_000 for p in (a.share / ".twinsync").glob("*.part")), 300)
    a.stop()
    saved = next((a.share / ".twinsync").glob("*.part")).stat().st_size
    assert 0 < saved < size
    a.start()
    wait(lambda: (a.share / "large").exists(), 900)
    with (a.share / "large").open("rb") as file:
        assert file.seek(-4, 2) == size - 4 and file.read() == b"done"
    assert a.api("list?queue=conflicts")["total"] == 0
    print(f"10 GB transfer resumed after {saved} bytes, elapsed {time.monotonic()-start:.1f}s")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp).resolve()
        nodes = []
        try:
            for name in ("alpha", "beta"):
                nodes.append(Node(base, name))
            if os.getenv("TWINSYNC_PAUSE_TEST"):
                pause_folder(*nodes)
            else:
                (large_transfer if os.getenv("TWINSYNC_LARGE_TEST") else exercise)(*nodes)
            print("Two-node sync passed")
        except Exception:
            for node in nodes:
                if node.proc.poll() is None:
                    print(node.api("state"))
                    for queue in ("folders", "files", "check", "sync", "conflicts"):
                        print(queue, node.api("list?queue=" + queue)["items"][:3])
                for log in (node.data / "logs").glob("sync.*"):
                    print(log.read_text()[-1500:])
            raise
        finally:
            for node in nodes:
                node.stop()
