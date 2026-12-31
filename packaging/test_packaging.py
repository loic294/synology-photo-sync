import hashlib
import io
import json
import os
import re
import shutil
import ssl
import subprocess
import sys
import tarfile
import threading
import unittest
import urllib.error
import urllib.request
from pathlib import Path

from feed import select, serve
from spk import DIST, HERE, TARGETS, validate_elf


class Workspace(unittest.TestCase):
    def setUp(self):
        self.work = HERE / ".tools" / f"check-{os.getpid()}"
        self.work.mkdir(parents=True, mode=0o700)
        self.addCleanup(shutil.rmtree, self.work)


class Launcher(Workspace):
    def setUp(self):
        super().setUp()
        self.env = {"HTTPS": "on", "REQUEST_METHOD": "GET", "HTTP_HOST": "untrusted.local"}
        self.script = ((HERE / "ui/launch.cgi").read_text()
                       .replace("/var/packages/TwinSync/var/data", ".")
                       .replace("/usr/syno/synoman/webman/modules/authenticate.cgi", "./authenticate")
                       .replace("/etc/group", "./groups")
                       .replace('id -un "$user"', 'printf %s "$user"')
                       .replace("id -G", "./membership -G"))
        (self.work / "groups").write_text("administrators:x:101:\n")

    def launch(self, user="Admin Name", groups="100 101 200"):
        for name, value in (("authenticate", user), ("membership", groups)):
            file = self.work / name
            file.write_text(f"#!/bin/sh\nprintf '%s\\n' '{value}'\n")
            file.chmod(0o700)
        return subprocess.check_output(["/bin/sh", "-c", self.script], env=self.env,
                                       cwd=self.work, text=True)

    def test_admin_handoff(self):
        response = self.launch()
        token = re.search(r"/twinsync/#login=([a-f0-9]{64})", response)[1]
        self.assertNotIn("untrusted.local", response)
        self.assertNotIn(token, response.split("\n\n")[0])
        file = self.work / f"login-{token}"
        self.assertEqual(file.read_text(), "Admin Name\n")
        self.assertEqual(file.stat().st_mode & 0o777, 0o600)
        (self.work / "port").write_text("9843\n")
        self.assertNotIn(":9843", self.launch())

    def test_proxy_handoff(self):
        self.env.pop("HTTPS")
        self.env.update(HTTP_HOST="nas.example", HTTP_X_FORWARDED_HOST="other.example")
        for query in ("", "window=1"):
            self.env["QUERY_STRING"] = query
            response = self.launch()
            self.assertNotIn("403 Forbidden", response)
            self.assertIn("frame-ancestors 'self'", response)
            self.assertRegex(response, r'location.replace\("/twinsync/#login=[a-f0-9]{64}"\)')
            self.assertNotIn(".example", response)
            self.assertNotIn("8743", response)

    def test_fail_closed(self):
        self.assertIn("403", self.launch(user=""))
        self.assertIn("403", self.launch(groups="1101 1010"))
        self.assertIn("403", self.launch(user="-u"))
        self.env.pop("HTTPS")
        self.assertIn("403", self.launch(user=""))
        self.assertIn("403", self.launch(groups="100"))
        self.env["REQUEST_METHOD"] = "POST"
        self.assertIn("403", self.launch())
        self.assertFalse(list(self.work.glob("login-*")))

    def test_upgrade_preserves_private_state(self):
        def prepare():
            subprocess.run(["sh", HERE / "scripts/prepare"],
                           env={"SYNOPKG_PKGVAR": str(self.work)}, check=True)
        prepare()
        data = self.work / "data"
        (data / "state").write_text("existing")
        prepare()
        self.assertEqual((data / "state").read_text(), "existing")
        self.assertEqual(data.stat().st_mode & 0o777, 0o700)

    @unittest.skipUnless(sys.platform.startswith("linux") and os.getuid() != 0,
                         "DSM-style procfs and non-root identity required")
    def test_service_lifecycle(self):
        bindir = self.work / "bin"
        bindir.mkdir()
        env = dict(os.environ, SYNOPKG_PKGVAR=str(self.work), SYNOPKG_PKGDEST=str(self.work))
        subprocess.run(["sh", HERE / "scripts/prepare"], env=env, check=True)
        subprocess.run(["cc", "-x", "c", "-", "-o", bindir / "twinsync"], check=True,
                       env=dict(env, TMPDIR=str(self.work)), text=True, input="""
            #include <stdlib.h>
            #include <stdio.h>
            #include <unistd.h>
            int main(void) {
                char cwd[4096];
                printf("%s\\n%s\\n%s\\n", getcwd(cwd, sizeof(cwd)),
                       getenv("TWINSYNC_DATA"), getenv("TWINSYNC_PORT"));
                fflush(stdout);
                pause();
            }
        """)

        def control(action, expected=0):
            result = subprocess.run(["sh", HERE / "scripts/start-stop-status", action], env=env)
            self.assertEqual(result.returncode, expected)

        data = self.work / "data"
        (data / "service.pid").write_text(str(os.getpid()))
        control("status", 3)
        control("stop")
        (data / "port").write_text("9345")
        try:
            control("start")
            control("status")
            self.assertEqual((data / "service.log").read_text().splitlines(),
                             [str(data.resolve()), str(data.resolve()), "9345"])
            pid = (data / "service.pid").read_text()
            control("start")
            self.assertEqual((data / "service.pid").read_text(), pid)
        finally:
            control("stop")
        control("status", 3)


class Catalog(unittest.TestCase):
    def test_hardware_selection(self):
        catalog = {arch: {"link": arch} for arch in TARGETS}
        for arch, model, expected in (("r1000", "", "r1000"), ("rtd1296", "", "rtd1296"),
                                      ("x64", "DS1522+", "r1000"), ("armv8", "DS418", "rtd1296"),
                                      ("x64", "DS418", None), ("bad", "DS1522+", None)):
            query = {"arch": arch, "model": model, "build": "90080"}
            result = select(catalog, "https://test/", query)["packages"]
            self.assertEqual([x["link"] for x in result], ["https://test/" + expected] if expected else [])
            for build in ("", "90079", "invalid"):
                query["build"] = build
                self.assertFalse(select(catalog, "https://test/", query)["packages"])


@unittest.skipUnless((DIST / "catalog.json").exists(), "Run after packaging")
class Distribution(Workspace):
    def test_artifacts(self):
        for arch, (_, machine) in TARGETS.items():
            entry = json.loads((DIST / "catalog.json").read_text())[arch]
            path = DIST / entry["link"]
            self.assertEqual(entry["size"], path.stat().st_size)
            self.assertEqual(entry["md5"], hashlib.md5(path.read_bytes(), usedforsecurity=False).hexdigest())
            with tarfile.open(path) as outer:
                info = outer.extractfile("INFO").read().decode()
                self.assertIn(f'arch="{arch}"', info)
                self.assertIn(f'version="{entry["version"]}"', info)
                self.assertEqual(json.load(outer.extractfile("conf/privilege"))["defaults"]["run-as"], "package")
                resources = json.load(outer.extractfile("conf/resource"))
                service = resources["port-config"]["protocol-file"]
                proxy, = resources["web-config"]["nginx-static-config"]["enable"]
                self.assertEqual(proxy["type"], "dsm")
                self.assertIn('instuninst_restart_services="nginx.service"', info)
                for script in outer.getmembers():
                    if script.name.startswith("scripts/"):
                        self.assertTrue(script.mode & 0o100)
                        subprocess.run(["sh", "-n"], input=outer.extractfile(script).read(), check=True)
                with tarfile.open(fileobj=io.BytesIO(outer.extractfile("package.tgz").read())) as payload:
                    validate_elf(payload.extractfile("bin/twinsync").read(), machine)
                    self.assertIn(b"8743/tcp", payload.extractfile(service).read())
                    self.assertIn(b"/twinsync/", payload.extractfile(proxy["relpath"]).read())
                    self.assertTrue(payload.getmember("ui/launch.cgi").mode & 0o100)
                    name = re.search(r'dsmappname="([^"]+)"', info)[1]
                    app = json.load(payload.extractfile("ui/config"))["TwinSync.js"][name]
                    self.assertEqual(app["type"], "app")
                    self.assertEqual(app["appWindow"], name)
                    self.assertIn(name.encode(), payload.extractfile("ui/TwinSync.js").read())
                    self.assertFalse(app["allUsers"])

    def test_live_https(self):
        cert, key = self.work / "cert.pem", self.work / "key.pem"
        config = self.work / "openssl.cnf"
        config.write_text("[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n"
                          "[dn]\nCN=localhost\n[ext]\nsubjectAltName=IP:127.0.0.1\n")
        subprocess.run(["openssl", "req", "-newkey", "rsa:2048", "-nodes", "-x509", "-days", "1",
                        "-config", config, "-keyout", key, "-out", cert], check=True, stderr=subprocess.PIPE)
        with serve(DIST, ("127.0.0.1", 0), "https://127.0.0.1", cert, key) as server:
            base = server.base = f"https://127.0.0.1:{server.server_port}/"
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            context = ssl.create_default_context(cafile=str(cert))
            def fetch(url, data=None):
                with urllib.request.urlopen(url, data=data, context=context, timeout=5) as response:
                    return response.read()
            try:
                for params in (None, b"arch=rtd1296&build=90080"):
                    url = base if params else base + "?arch=r1000&build=90080"
                    package, = json.loads(fetch(url, params))["packages"]
                    self.assertEqual(len(fetch(package["link"])), package["size"])
                    self.assertTrue(fetch(package["thumbnail"][0]).startswith(b"\x89PNG"))
                with self.assertRaises(urllib.error.HTTPError) as failed:
                    fetch(base + "catalog.json")
                with failed.exception as error:
                    self.assertEqual(error.code, 404)
            finally:
                server.shutdown()
                thread.join()
