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
2. Allow TCP 8743 (HTTPS/WSS) on each NAS from the other NAS. Browsers do not
   need access to that port. The `.sc` entry advertises the default in the DSM firewall;
   it does not open the port or configure a router. For a custom port use the
   same value in the service address and firewall rules; check for collisions.
   No public port forwarding. Use direct hostnames reachable from both sides.
3. Open DSM as a member of the local `administrators` group and select TwinSync.
   Use HTTPS at the browser, particularly when pairing. The UI follows DSM's
   scheme, hostname and port. Plain HTTP does not protect login or pairing
   data in transit. Verify peer identity via an independent trusted channel.
   Never send pairing or login tokens in issue reports.

The [DSM desktop app](https://help.synology.com/developer-guide/synology_package/package_tgz/launch_app.html)
loads `/twinsync/` directly on the signed-in DSM origin. Open that path directly
for the standalone view. The old launcher URL redirects there. The UI requests
the current DSM anti-forgery token from `SYNO.API.Auth`, falling back to
`/webman/login.cgi?enable_syno_token=yes` when the API does not issue one.
It sends the token only in the `X-Syno-Token` header to the local sign-in
endpoint. The package's `bin/check-admin` runs Synology's
[authenticate.cgi](https://help.synology.com/developer-guide/integrate_dsm/web_authentication.html)
with the DSM request environment and compares the user's numeric groups to the local
`administrators` GID. The menu visibility setting alone is not authorization.
No third-party CGI has to write a ticket in the package's private directory.
If authentication fails, do not relax permissions or run the package as root.

Service contract: cwd and `TWINSYNC_DATA` are the absolute path to
`/var/packages/TwinSync/var/data` (0700, on the package's persistent volume).
`TWINSYNC_PORT` defaults to 8743 for peer connections. Reloading the UI requests
a new administrator check. The app session stays in page memory.

### Reverse proxies (build 0.1.0-3 and later)

The package registers `/twinsync/` through DSM's
[web-config worker](https://help.synology.com/developer-guide/resource_acquisition/web_config.html).
DSM nginx forwards only browser routes to the package's `var/ui.sock` Unix
socket. It strips DSM cookies except on the exact `/twinsync/api/dsm-login`
route, which is unavailable on the peer listener. The service allows only same-origin framing.
If the external proxy already forwards the whole host to DSM with WebSocket
support, no new public port is needed. Otherwise forward `/twinsync/` unchanged
to **DSM**, including WebSocket upgrades for `/twinsync/api/ws`. Preserve the
usual `/webman/` and `/webapi/` routes. Do not proxy the peer port as the UI.

For a sign-in error, log into DSM on the same hostname. `DSM-11` means the
DSM session validator failed, `DSM-12` means local group verification failed,
and `DSM-13` means the account is not an administrator. `DSM-14` means neither
DSM endpoint issued a token; `DSM-15` means the proxy did not deliver the
token header; `DSM-16` means the package cannot execute DSM's validator.
Share only the error code, not raw browser captures containing cookies.
For 404 on `/twinsync/`, check DSM nginx registration and the
external proxy path. For 502, check package status, `service.log`, socket
access and the private `logs/` directory.

## Upgrade and recovery

For a staging permission error, inspect the affected NAS **as the package user**,
not just as root. From the mapped directory run:

```sh
sudo -u TwinSync stat -c '%n uid=%u mode=%a device=%d' "$PWD" "$PWD/.twinsync"
sudo -u TwinSync /usr/syno/bin/synoacltool -get "$PWD/.twinsync"
```

Build `0.1.0-14` and later check DSM ACLs when group or other mode bits are set.
The ACL must identify the TwinSync owner and grant it read, write and traverse
access. From `0.1.0-18`, grants to other named users and groups are allowed
when inherited (`level` greater than zero), including PhotoStation. A direct
grant to another account or an `everyone` grant is still rejected. An inherited
grant may expose staged files and recovery copies to that user or group.
The check accepts the optional dashed separator after `Owner:`. For an ACL entry
error, compare the line number in **Logs** on the receiver with the command
output. TwinSync does not include account names or raw ACL entries in the log.
If the tool fails or its output is ambiguous, the package stops the
operation and reports why. Do not grant the package root access or recursively
change the share's permissions.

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
  sign-in accepts administrators, rejects ordinary users and anonymous requests,
  and rejects expired DSM sessions when the page reloads.
- Check UI availability and certificates, ACL allow/deny, creation timestamps,
  live watches and recovery after watcher loss, safe file replacement, trash
  placement and restoration on disposable shares. Verify originals survive failures.
- In the disposable environment only, update through the source during an active
  copy. Verify persisted identities, queue state, resumed work, matching hashes,
  no duplicate writes and no unintended loss. Record DSM-specific gaps before
  considering production use.
