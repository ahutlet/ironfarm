# How the client and the server talk

Everything is HTTPS with JSON, started by the client; the server never connects
to a machine. A machine's key goes in every request as
`Authorization: Bearer if_…`; the owner's admin key (`ifa_…`) is used the same
way for the admin API and the dashboard. The server stores only SHA-256 hashes
of keys.

## Machine API

### `POST /api/v1/hello`

Sent at start and every `poll_seconds` (60 by default). The client reports what
it is and what it is doing; the server answers with what it should run.

```json
{
  "name": "desktop-2", "version": "1.1.2", "install": "im_…",
  "os": "windows", "arch": "x86_64", "cpu": "AMD Ryzen 7 5800X", "flags": ["avx2", "bmi2"],
  "threads_total": 16,
  "limits": { "threads": 12, "hours": "17:00-08:00", "on_battery": "pause", "remote": false }, "limits_id": 0,
  "state": { "working": true, "run": "gen18", "threads": 12, "paused_until": null,
             "positions_per_hour": 2900000, "disk_free_bytes": 182000000000,
             "why_idle": null, "problem": null }
}
```

`install` is the installation's random id, kept when the machine leaves or
joins again. The server finds the machine by it, so a new key or name keeps
its place and its games; another installation that uses a taken name under the
same key is called `name-2` (the answer's `machine` says so). Clients before
1.1 send no id and are found by key and name. `problem` is something the
farm's owner should know: a failed engine check, a full disk.

Answer:

```json
{
  "machine": "desktop-2",
  "poll_seconds": 60,
  "job": {
    "run": "gen18", "nodes": 5000, "options": "unique_starts=1 plausible=50",
    "engine": { "version": "v1.3.0", "sha256": "…", "bytes": 92626168, "bench": 811204,
                "url": "https://github.com/ahutlet/IronRook/releases/download/v1.3.0/ironrook-v1.3.0-linux-x86-64-avx2" },
    "net": { "name": "TF17-1024", "sha256": "…", "bytes": 91241608,
             "url": "https://github.com/ahutlet/IronRook/releases/download/nets/TF17-1024.nnue" }
  },
  "sent": { "gen18": 4813904224 },
  "safe": { "gen18": 4513904224 }
}
```

`limits` (absent unless something is to change) holds new limits from the farm's
owner: `{ "id": 1798065000, "threads": 6, "hours": null, "on_battery": null }`,
`null` for what stays. The server sends it only to a machine whose own
`limits.remote` is true, and the client takes it over only then, each `id` once,
after checking the values; its next hello confirms with `limits_id`. So a later
change on the machine itself counts, and nothing sent by the farm can turn
`remote` on.

`job` is `null` when there is nothing to run (the run is paused, or no run has
started). `sent` gives, per run, how many bytes of this machine's file the
server holds: the client resumes uploading from there. `safe` is how many of
those bytes are verified on Hugging Face: with less than 3 GB of disk free the
client clears these games, keeping only each game's 34-byte header (which
`unique_starts` needs). The engine is the
build for this machine's platform and CPU; `bench` is the node count
`ironrook bench EvalFile=<net>` must print before the client trusts it (the
server measured it when the run started). Unless the machine's owner allows
custom builds, the client also asks GitHub whether `sha256` is in IronRook's
published release `version`, and refuses the job when it is not. `url` says where to download the
file; it is absent for files uploaded to the farm by hand.

### `GET /api/v1/files/<sha256>`

Downloads an engine build or a net from the farm: for uploaded files, and as
the fallback when the `url` cannot be reached (the farm fetches a GitHub file
on first request and keeps a copy). The client checks the SHA-256 before using
any download and keeps it in its cache.

### `POST /api/v1/upload?run=<run>&offset=<n>&name=<machine>&install=<id>&tail=<bytes>-<sha256>`

The body is a slice of the machine's games file for that run, starting at byte
`offset`; header `X-Sha256` is its checksum, and `tail` that of the (up to
64 KB of) games just before it. The server accepts it only if `offset` equals
what it already holds (so a retried upload is never appended twice), its own
file ends with the same tail, the checksum matches and the slice is made of
whole, sensible games. The games are on its disk before it answers with the
new size. Otherwise it answers `409` with the size it holds and the client
continues from there; `"differs": true` says that the tails do not match (the
two files are not the same games), and then only games made from now on are
sent, after what the server has.

The client flushes games to its own disk before sending them. If a power cut
still leaves its file shorter than the server's, it notes where the two line
up from then on (`<run>.at` next to the file) and new games follow what the
server has.

```json
{ "run": "gen18", "size": 4815512092 }
```

## Data on the server

Each machine's games for each run are one append-only file,
`runs/<run>/<machine id>.games`, in the same format `ironrook datagen` writes
(`format=games`). Nightly backups cut new whole games from these files into
parts, push them to the Hugging Face dataset as
`<generation>/<generation>-f<NN>-p<NNN>.games.zst` (machine numbers, never
names) with the dataset's `manifest.json`, and check every part's size and
checksum against the hub before recording it as backed up.

Offsets are counted from the start of a machine's games for the run, whatever
has been freed since: when verified games are freed from the front of a file,
the server remembers how many bytes it dropped, and uploads continue at the
same offsets.

## Admin API

`/api/admin/…`: status, machines, runs (and `github`: IronRook's releases and
nets), keys, files, data, backups, users, push devices. The dashboard and
`ironfarm admin` both use it; `--json` on the CLI prints its answers as they
are.
