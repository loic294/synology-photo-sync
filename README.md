# TwinSync

TwinSync synchronizes files between two Synology NAS. The Rust service and embedded web UI
run on each NAS, without Docker or a Node runtime. See the
[installation and upgrade guide](packaging/README.md) for the two SPKs,
HTTPS Package Center source and required DSM acceptance checks. Start with
disposable shares and independent backups. Physical NAS compatibility is not
verified.

## Install the prerelease

In **Package Center → Settings → Package Sources → Add**, enter `TwinSync`
and the URL for **that NAS only**. Refresh the Community tab and select TwinSync.

| NAS | Package source URL |
| --- | --- |
| DS1522+ | `https://loic294.github.io/synology-photo-sync/r1000.json` |
| DS418 | `https://loic294.github.io/synology-photo-sync/rtd1296.json` |

These static catalogs track prereleases and do not detect your model. Packages
are unsigned. If DSM cannot load the static source, use **Manual Install** with
the matching `.spk` from [GitHub Releases](https://github.com/loic294/synology-photo-sync/releases).
Do not lower DSM's trust settings.

## Pairing and operation

1. Open TwinSync from DSM as an administrator on each NAS. Starting with build
   `0.1.0-2`, TwinSync opens in a resizable DSM window. For the standalone view,
   visit `/twinsync/` on the same host. Build `0.1.0-3` keeps both views on the
   [DSM origin behind a reverse proxy](packaging/README.md#reverse-proxies-build-010-3-and-later).
   Use HTTPS to protect browser traffic. Give each NAS a distinct
   name and its own reachable HTTPS origin, including the port (default 8743).
   Both setup fields accept `http://` prefixes and change them to `https://`
   before connecting. Use the TwinSync port, not the DSM web interface port.
   If changing the port, restart before pairing. Allow both directions.
2. Copy the second NAS's one-use invitation to the first over a trusted channel.
   Invitations expire after ten minutes. Enter the second address on the first
   NAS, select the coordinator and pair once. The token includes the TLS identity.
   Before pairing, select **Back** or **1. This NAS** to correct the saved name,
   address or port. **Continue** saves the changes and issues a fresh token.
3. On the coordinator, browse into the volume on each NAS and select an existing
   share or subfolder, or enter its absolute path, such as `/volume1/photo/Albums`.
   The `TwinSync` system internal user needs Read/Write on both destinations;
   your DSM administrator permissions do not transfer to the package. Initial sync merges
   missing files in both directions. Same-path differences require review.
   New changes are detected by filesystem watches; the default reconciliation
   interval is 24 hours. **Verify all files** bypasses the local hash cache.
4. Set case-insensitive ignore globs on the coordinator. Saves persist immediately;
   active work finishes before the new rules apply and both NAS rescan.
   `*.tmp` matches basenames at any
   depth and `exports/**` matches descendants of `exports`. Reserved DSM folders,
   `.twinsync`, symlinks and special files are excluded. Changing mapping paths
   establishes a new baseline, not a request to delete the previous trees.
5. Either administrator can resolve conflicts. Local and remote refer to the
   viewing NAS. Keeping both retains the coordinator's original filename and
   adds a peer-named copy, or retains the survivor for delete versus edit.
   Coordinator handover requires both instances online; never force a second
   coordinator during an outage.

**Home** sums each folder's current run. **Completed** counts each matching
file path once, including files that were already identical. **Syncing** counts
queued and running file actions, not directories or scan jobs. Conflicts are
separate. A scheduled scan resets only its folder's completed count. Manual
checks, reconnections and restarts do not start a new counting period.

**Queues** shows progress in files. Scans count each copy on each NAS, while
checks count each relative file path once. Folder discovery shows how many files
it has found until the total is known. **Syncing** shows the whole folder's
file and byte progress across all pages, including files already in sync.
Speed averages acknowledged bytes in both directions over the last 5 seconds.
Time remaining refreshes every 15 seconds during active transfers using that
rate and the remaining bytes, excluding metadata-only
operations. Each file has its own progress bar and shows the source → destination
instance names beside its status.

Up to five files can transfer while up to five others await destination
verification. For each file TwinSync transfers up to four 4 MiB chunks
concurrently, writes them in offset order, then flushes the batch once before
saving the offset in SQLite. The UI shows received bytes, including data still
in memory. After interruption the unconfirmed batch (at most 16 MiB per file)
can be retransmitted. Uploads to older receivers use one chunk at a time.
A full byte bar means the bytes have arrived, not that the file
is complete. TwinSync waits for a matching hash receipt before counting it
as completed or starting another operation on an overlapping path.

### Pause a shared folder

On the coordinator, select the folder and choose **Pause** beside **Scan now**.
Both NAS stop processing that folder's queues at safe boundaries. An in-flight
batch or atomic file operation may finish. Changes are still recorded, but no
new jobs run for that folder. Other folders continue normally. **Restart**
resumes the saved queue and staged transfers without resetting progress or
resolving conflicts. The pause survives package restarts and coordinator
handover. An offline peer receives the current state when it reconnects.

One-sided changes propagate after initial agreement. Modification time is a
cache hint, not a conflict. Creation time uses a logical override when a copy has
a new filesystem birth time. Files removed or replaced by TwinSync go first
to `.twinsync` in the mapped root. When the share's existing `#recycle` is
accessible, look there for `TwinSync-<operation-id>-<name>`; otherwise use
**Recovery** on the receiving NAS. Retained copies have no automatic expiry.
Restore refuses to overwrite an existing path. Only purge copies you no longer
need. Deletions by other applications are outside TwinSync's control.

TwinSync requires `.twinsync` to belong to the package account and be on the
mapped filesystem. DSM controls who else can access this folder. TwinSync
does not inspect or change ACLs or reject shared permission modes such as
`777`. Only map trusted shares: other users or services with access may read
or modify partial transfers and recovery copies. Existing conflicts need manual
resolution; retry one known missing file from the NAS with the original first.

## Development and diagnostics

```sh
npm --prefix ui ci
npm --prefix ui run build
cargo test
cargo build
python3 tests/two_nodes.py
```

The integration runner uses two temporary data directories, loopback clients
and disposable folders, not DSM accounts. With Playwright Chromium and nginx installed,
run `npm --prefix ui test` and `TWINSYNC_BROWSER_TEST=1 python3 tests/two_nodes.py`.
For separate scale checks, use `cargo test --release library_scale -- --ignored --nocapture`
and `cargo build --release` followed by
`TWINSYNC_TEST_BIN=target/release/twinsync TWINSYNC_LARGE_TEST=1 python3 tests/two_nodes.py`.
The latter transfers a sparse 10 GB source to a real staged copy; allow disk
space for both. Local results do not predict NAS throughput.

Open **Logs** on either NAS to see its own latest 100, 500, 1,000 or 5,000
lines, newest at the bottom. **Refresh** reloads the selected tail. **Export**
downloads the displayed snapshot as UTF-8 text without fetching newer lines.
Review paths and addresses before sharing. The viewer is available only to
signed-in DSM administrators and limits each snapshot to 16 MiB.

For throughput diagnostics, match **Transfer timing** on the coordinator with
**Destination verification** on the receiver by `job`. `push` sends from the
coordinator; `pull` receives there. Times ending in `_us` are microseconds.
`bytes` and `chunks` count only data copied in this attempt, excluding resumed
bytes. `elapsed_us` measures wall time through the commit response.

- **Transfer throughput** on the coordinator reports aggregate `mbps` per folder
  at the first durable checkpoint after 30 seconds. Compare several consecutive
  windows under similar load. A gap of 30 seconds without a batch in progress
  resets the sample.
- `batch_limit` is the negotiated maximum chunks per batch. `batches` counts
  completed data flushes and corresponding SQLite checkpoints. Compare it
  with `chunks` to see the savings. `copy_us` and `copy_mbps` measure a single
  file's copy phase including checkpoints, not setup or final verification.
  Do not add rates from concurrent files.
- `resume_us` checks the staged offset. `read_us`, `write_us` and `flush_us`
  total source reads, destination writes and chunk disk flushes. `checkpoint_us`
  tracks saving progress in SQLite.
- `http_us` totals chunk request times **including** the peer's disk work.
  Concurrent requests overlap, so do not add these values to get elapsed time.
  `missing_peer_samples` counts chunks without peer disk timings (e.g. an older
  peer); those disk totals are incomplete.
- `confirm_wait_us` measures waiting for a verification slot. `commit_us` includes
  the destination's hash check (`verify_us`), final file flush (`final_flush_us`),
  any replaced file's hash check (`old_verify_us`) and publication. A replayed
  receipt may not produce another verification entry.

Logs rotate daily under the package data directory (`logs/`, seven files).
Local agents can read `GET /api/logs?filter=<text>` on the service HTTPS port
from loopback with the private `diagnostics.token` as a bearer credential.
Verify the service certificate; do not log or share the token. Results are
newest first, up to 1,000 matching lines from the latest 256 KiB.

Previews are generated on the NAS holding the file. Only a complete JPEG up
to 192 pixels on its longest edge and 16 KiB is returned. TwinSync prefers
current DSM thumbnails, otherwise it downsizes supported photos locally or
extracts a video frame if FFmpeg is installed. Unsupported media shows an icon;
preview requests never fall back to streaming the original file.

When the destination filesystem rejects atomic file exchange, TwinSync uses
the recovery journal and separate no-overwrite renames. The destination name
can briefly be absent between moves. An interrupted job resumes from the
journal and refuses to overwrite a file recreated by another application.
Do not remove staging files or purge recovery copies during an interrupted
replacement. Inaccessible folders and filesystems without atomic no-overwrite
rename support can still require manual intervention.
Use **Queues** to inspect and restart failed work. Removing queued work does
not undo completed writes or permanently exclude files from subsequent scans.
