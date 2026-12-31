# TwinSync for DSM 7

**Public prerelease.** Target firmware: **DSM 7.4.1-90080 Update 2**.
These packages have not been installed or tested on physical NAS. Use only disposable
shares until the on-device checklist below is complete. Do not use this as your backup.

| Device | SPK architecture | Statically linked Rust target |
| --- | --- | --- |
| DS1522+ | `r1000` | `x86_64-unknown-linux-musl` |
| DS418 | `rtd1296` | `aarch64-unknown-linux-musl` |

## Build and verify

From the repository root, with current stable Rust via rustup, Node 24/npm, Python
3.11+ with venv/pip and OpenSSL:

```sh
./packaging/build.sh
(cd dist && shasum -a 256 -c SHA256SUMS)  # Linux: sha256sum -c SHA256SUMS
```

The script installs the two Rust standard libraries and installs Zig 0.14.1 and
cargo-zigbuild 0.20.1 under `packaging/.tools`, rebuilds the embedded UI, and builds
the Rust service from the lockfile. It creates versioned `dist/TwinSync-<arch>-<version>.spk`
files and a standalone feed in `dist/`, then runs packaging tests. `python3 -m
unittest discover -s packaging -v` reruns them. The workflow is manual, validation
only, without release or upload steps.

For every update increment `BUILD` in `packaging/spk.py`; the feature version comes
from Cargo.toml. Rebuild from current sources. Never reuse an already distributed
version for different contents. No Synology signature is provided. DSM 7 may warn or
reject third-party packages according to policy. Verify the SHA-256 digest against
the trusted build host over an independent channel. The MD5 fields are only for
Package Center compatibility. Do not weaken DSM trust policy or accept an unknown
publisher to resolve a failure.

## GitHub distribution

Use the [model-specific URLs](../README.md#install-the-prerelease) for GitHub Pages.
The two static feeds support GET, not DSM clients that require POST. For those
clients use the HTTPS server below or install the matching release manually.

Publish every new verified TwinSync build as a GitHub prerelease and update
both Package Center feeds as part of the same delivery. Do not publish test
compilations or reuse a version. Upload both SPKs, both icons, `SHA256SUMS`, `catalog.json`
and `feed.py` from the same verified build to the GitHub release tagged
`v<version>-<build>`. Run `python3 packaging/pages.py` against those same assets,
then publish `docs/` from `main` via Pages. Check both catalog links and SHA-256
digests before announcing an update.

## Optional private Package Center source

Copy `dist/` as a unit to a trusted LAN host with Python 3.11+. Run as an
unprivileged account. Keep the TLS key outside `dist/`. Use a DNS name and full
certificate chain trusted by both NAS; restrict access to the two NAS by firewall.
This small, read-only server is not intended for the public internet.

```sh
cd dist
python3 feed.py --bind 192.168.1.20 --port 9443 \
  --base https://packages.example.lan:9443/ \
  --cert /etc/twinsync-feed/fullchain.pem --key /etc/twinsync-feed/key.pem
```

Replace the example IP, name and paths. `--base` is the HTTPS origin reachable by
the NAS, not a directory. From a client that trusts the issuing CA, check both:

```sh
curl -fsS 'https://packages.example.lan:9443/?arch=r1000&build=90080&major=7'
curl -fsS -d 'arch=rtd1296&build=90080&major=7' https://packages.example.lan:9443/
```

Each response must contain just the matching SPK. Older builds, missing build
numbers and unidentified architectures receive an empty list. Generic CPU codes
require the exact supported model too. Only the two current SPKs and icons are
served, not arbitrary files. Restart the server after replacing the distribution.

On each NAS, **Package Center → Settings → Package Sources → Add**: name it
TwinSync and enter the base URL including `/`. Refresh the community catalog,
verify the version and install. Alternatively use **Manual Install** and choose
only that device's verified SPK. No Docker, Python or Node runtime is needed to run
the package on the NAS.

## First launch and permissions

1. In **Control Panel → Shared Folder → Edit → Permissions → System internal user**,
   give `TwinSync` read/write on only the disposable shares it must synchronize.
   Check inherited ACLs including traversal, rename and delete. No administrator
   group, root execution or shared-folder access is automatically granted.
2. Allow TCP 8743 (HTTPS/WSS) on each NAS from the other NAS and authorized admin
   workstations only. The `.sc` entry advertises the default in the DSM firewall;
   it does not open the port or configure a router. For a custom port use the
   same value in the service address and firewall rules; check for collisions.
   No public port forwarding. Use direct hostnames reachable from both sides.
3. Open **DSM via HTTPS** as a member of the local `administrators` group and select
   TwinSync in the DSM menu. The browser needs to reach that same hostname on the
   service port. Verify the TwinSync server certificate independently before trusting
   it; DSM's management certificate is not automatically reused. The generated
   identity is self-signed for `twinsync.invalid`, so expect a browser certificate
   mismatch. Compare the browser's SHA-256 certificate fingerprint against
   `openssl x509 -inform DER -in /var/packages/TwinSync/var/data/identity.der -noout -fingerprint -sha256`
   obtained independently on the NAS. Do not proceed if verification is unavailable.
   Verify peer identity
   via an independent trusted channel at pairing. Never send pairing or login tokens
   in issue reports. If the handoff expires, relaunch from DSM.

The [DSM desktop app](https://help.synology.com/developer-guide/synology_package/package_tgz/launch_app.html)
uses DSM's Vue `v-app-window` and loads `ui/launch.cgi` inside it. If the browser
blocks the embedded service (for example, an untrusted certificate), choose
**Open in browser** in the window or visit `/webman/3rdparty/TwinSync/launch.cgi`
on the DSM HTTPS origin. Verify the certificate as described above.
The CGI requires HTTPS, runs Synology's
[authenticate.cgi](https://help.synology.com/developer-guide/integrate_dsm/web_authentication.html)
with the DSM request environment and compares the user's numeric groups to the local
`administrators` GID. The menu visibility setting alone is not authorization.
The CGI must have access to package-private state; if DSM runs it under another
identity or cannot authenticate, **do not** relax the directory mode or add a
password bypass. Check the DSM integration first.

Service contract: cwd and `TWINSYNC_DATA` are the absolute path to
`/var/packages/TwinSync/var/data` (0700, on the package's persistent volume).
`TWINSYNC_PORT` defaults to 8743. The launcher reads decimal `port` there for
custom listeners. The CGI creates `login-<64 lowercase hex digits>` with mode
0600 and DSM username plus newline, then redirects using `#login=<token>`.
An embedded launch also creates a separate short-lived `frame-<nonce>` grant for
the DSM HTTPS port. The service permits framing only by that port on the same
hostname. Standalone pages deny framing. A proxy must preserve the external DSM
host and port. Reopen the DSM window rather than reloading a consumed grant.
The service must accept it only once, within 60 seconds. The URL fragment must
not be logged. Check `service.log` and private `logs/` for startup errors.

## Upgrade and recovery

Back up both NAS independently. Stop both packages before taking consistent
snapshots of each NAS's **own** entire private data directory and mapped shares,
including any private recovery folders. Keep permissions and ownership; these
snapshots contain credentials and private keys. Never copy the identity or
database of one NAS onto the other. Keep the previous SPKs offline.

Install higher versions through Package Center **Update**, not uninstall/reinstall.
DSM replaces `target` but retains package `var` on upgrade; post-install/upgrade
only prepares the private directory. Do not uninstall unless state loss is
acceptable. Check identities, mappings, pending jobs, conflicts, connectivity and
final file hashes on both sides before resuming regular use. For recovery, stop
both packages first, preserve failed state for diagnosis, and restore a matched
snapshot with its compatible application version using supported DSM recovery
procedures. Do not run older binaries against a newer database. For file recovery
inspect the application's retained versions and independent backups; a filesystem
unlink is **not** proof of placement in the DSM Recycle Bin.

## Required on-device acceptance (not performed)

On **each** named NAS and target DSM build, with authorization:

- Check catalog selection, install, non-root UID, executable ABI, firewall entry,
  service start/stop/reboot and package-private permissions. Check that the DSM
  CGI receives HTTPS and authenticated administrator identity, rejects ordinary
  users and direct anonymous requests, and that expired/replayed tokens fail.
- Check UI availability and certificates, ACL allow/deny, creation timestamps,
  live watches and recovery after watcher loss, safe file replacement, trash
  placement and restoration on disposable shares. Verify originals survive failures.
- In the disposable environment only, update through the source during an active
  copy. Verify persisted identities, queue state, resumed work, matching hashes,
  no duplicate writes and no unintended loss. Record DSM-specific gaps before
  considering production use.
