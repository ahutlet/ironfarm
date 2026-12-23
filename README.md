# IronFarm

IronFarm runs [IronRook](https://github.com/ahutlet/IronRook)'s self-play data
generation on many machines and collects the games in one place, so the
engine's nets can be trained on them. It is one program with three roles: a
**client** on every machine that makes data, a **server** that receives and
keeps the games and backs them up to Hugging Face, and **`ironfarm admin`**
for the farm's owner, plus a dashboard in the browser that also works as a
phone app with notifications.

Version 1.1. The client runs on Linux, Windows and macOS, or in Docker; the
server runs on Linux, usually in Docker behind a Cloudflare Tunnel, so it
needs no open ports.

## Adding a machine

IronRook's farm is at [farm.ironrook.dev](https://farm.ironrook.dev). Its
owner makes a key on the dashboard (**Keys**) or with
`ironfarm admin keys new <name>`, which prints these lines with the key
filled in (another farm prints its own address):

```sh
# Linux and macOS: installs ironfarm, joins, and starts it with the computer
curl -fsSL https://farm.ironrook.dev/install.sh | sh -s -- join if_...

# Windows (PowerShell)
irm https://farm.ironrook.dev/install.ps1 | iex; ironfarm join if_... --server https://farm.ironrook.dev; ironfarm service install

# Docker
docker run -d --name ironfarm --restart unless-stopped --stop-timeout 300 -e IRONFARM_KEY=if_... \
  -e IRONFARM_SERVER=https://farm.ironrook.dev -v ironfarm:/data ghcr.io/ahutlet/ironfarm:1
```

The installers download the newest release from GitHub and check its SHA-256
before installing it. The builds are also on the
[releases page](https://github.com/ahutlet/ironfarm/releases).

The client uses every CPU thread it finds, at low priority, unless you set a
limit (`ironfarm limit --threads 6`; in Docker `--cpus`, or
`-e IRONFARM_MAX_THREADS=6`).

On machines of your own you may want to change the limits from the dashboard:
join with `--remote-limits`, or run `ironfarm limit --remote allow` (in Docker
`-e IRONFARM_REMOTE_LIMITS=allow`). Then the Machines page has a Limits button
for it, and `ironfarm admin limit <machine> --threads 6` works. It covers
threads, hours and battery, nothing else, and only the machine itself can turn
it on.

On the machine:

| Command | What it does |
|---|---|
| `ironfarm status` | what it is running, its rate, what is waiting to be sent |
| `ironfarm limit --threads 6 --hours 22:00-08:00` | the most it may use (also `--on-battery pause`) |
| `ironfarm limit --remote allow` | let the farm's owner change these limits too (off unless you turn it on; `refuse` turns it off) |
| `ironfarm pause --for 2h`, `ironfarm resume` | stop and start again (games in progress are finished first) |
| `ironfarm ui` | the same in a browser page, on this computer only (on a server it prints the SSH tunnel command to see it from your own computer) |
| `ironfarm service install` | start with the computer (systemd, launchd or Task Scheduler) |
| `ironfarm logs` | what it did and when |
| `ironfarm update` | install the newest release from GitHub |
| `ironfarm leave` | send what is waiting, disconnect and forget the key |

Every command explains itself: `ironfarm <command> --help`.

### In a sandbox

The Docker client also runs in [gVisor](https://gvisor.dev), which keeps a
program away from the computer's own kernel (Linux only). Install gVisor
([its guide](https://gvisor.dev/docs/user_guide/install/)), add it to Docker
once, and start the client with `--runtime=runsc`:

```sh
sudo runsc install && sudo systemctl reload docker

docker run -d --name ironfarm --runtime=runsc --cpus=4 --restart unless-stopped --stop-timeout 300 \
  -e IRONFARM_KEY=if_... -e IRONFARM_SERVER=https://farm.ironrook.dev \
  -v ironfarm:/data ghcr.io/ahutlet/ironfarm:1
```

It plays the same games about 6% slower (measured on an AMD EPYC with 4
threads). `--cpus` is the most it may use, and it uses all of them. gVisor
hides the battery, so on a laptop the client does not pause when unplugged,
and the farm shows the processor as "unknown".

## How it works

- **Joining.** A machine joins with a key. Without one the program does
  nothing; a revoked key stops its machines at their next contact, and can be
  deleted if no machine ever used it. The farm can only start IronRook's own
  self-play, within the limits set on the machine: the client checks with
  GitHub that an engine build is part of a published IronRook release, and
  refuses run options that would change its owner's limits or write elsewhere.
  (For a farm's own test builds, a machine's owner can allow them: `ironfarm
  limit --custom-builds allow`.) Each installation has a random id, so
  computers with the same name stay apart and a machine that joins again with
  a new key continues where it was.
- **Working.** Every minute the client tells the server what it is doing and
  gets back what to run: an IronRook release, a net and the run's settings.
  It downloads the build for its CPU and the net from IronRook's GitHub
  releases (the farm keeps a copy, used when GitHub cannot be reached),
  checks their SHA-256 and that `ironrook bench` prints the expected node
  count, then runs `ironrook datagen` at low priority. Moving the farm to a
  new release or net is one change on the dashboard; the farm downloads the
  files and measures the bench itself, then every machine switches after its
  current games.
- **Sending.** Finished games go to the server every few minutes in
  checksummed batches of whole games over HTTPS. The games stay on the
  machine, so a dropped connection or a farm that is down only delays them:
  the machine works on and sends them later. After a power cut on either side
  both files are cut back to whole games and compared before sending goes on;
  at most the games in progress are lost.
- **Keeping.** Every night the server pushes new games to a Hugging Face
  dataset (IronRook's is
  [alexhutlet/ironrook-data](https://huggingface.co/datasets/alexhutlet/ironrook-data)),
  reads the dataset's manifest back, and records a part as backed up only when
  its size and SHA-256 match the farm's own copy. Nothing is deleted
  automatically unless a disk is nearly full (the server's at 90% by default,
  a machine's with less than 3 GB free), and then only games already verified
  on Hugging Face. Everything else is deleted by hand, on the dashboard's
  **Data** page or with `ironfarm admin data`.
- **Watching.** The dashboard shows the farm's rate, each machine, each run
  and the data. Added to a phone's home screen, it sends notifications when a
  machine goes quiet or offline or reports a problem, the disk fills up or a
  backup fails, and a summary each morning.

## Running a farm

See [docs/server.md](docs/server.md): a folder with `docker-compose.yml`, a
settings file and a `.env` with the secrets, then `docker compose up -d`. The
image is `ghcr.io/ahutlet/ironfarm` (amd64 and arm64).

The owner's commands work from any computer (`ironfarm admin login` once):

```sh
ironfarm admin status                     # the farm at a glance
ironfarm admin runs new gen18 --engine v1.2.3 --net TF16-1024 --options "unique_starts=1 shard=auto"
ironfarm admin keys new desktop-2         # a key, with its install lines
ironfarm admin machines                   # every machine, its state and rate
ironfarm admin data list                  # what is on disk and on Hugging Face
ironfarm admin backups status             # and: ironfarm admin backups push-now
```

How the client and the server talk is in [docs/protocol.md](docs/protocol.md).

## Building

```sh
cargo build --release      # target/release/ironfarm
cargo test --release       # with a whole farm in a temporary folder (tests/farm.rs)
```

Pushing a tag `vX.Y.Z` runs `.github/workflows/release.yml`: static Linux
builds (x86-64 and arm64), macOS (Apple silicon and Intel) and Windows with a
`SHA256SUMS` file as a draft release, and the Docker image under its full
version. Publishing the release moves the image's tags `1.x`, `1` and `latest`.

## How this was built

IronFarm is written with AI coding agents, mostly Anthropic's Claude (Claude
Code). I direct the work: what it should do, how it is tested and what ships.

## Licence

Copyright © 2026 Alexander Hutlet.

IronFarm is free software under the GNU Affero General Public License v3.0 or
later: see [LICENSE](LICENSE).
