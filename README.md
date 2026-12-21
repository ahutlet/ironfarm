# IronFarm

IronFarm runs [IronRook](https://github.com/ahutlet/IronRook)'s self-play data
generation on many machines and collects the games in one place, so the
engine's nets can be trained on them. It is one program with three roles: a
**client** on every machine that makes data, a **server** that receives and
keeps the games, and **`ironfarm admin`** for the farm's owner, plus a
dashboard in the browser.

**Status: in development.** Version 0.1 (data generation) is being built; the
page designs are in [design/mockups](design/mockups).

## How it works

- **Joining.** A machine joins with a key made on the dashboard
  (`ironfarm join <key>`). Without a key the program does nothing; a revoked
  key stops its machines at their next contact.
- **Working.** The client asks the server what to run (which net, which
  settings), downloads that IronRook build and net, checks their checksums and
  bench count, and runs `ironrook datagen` at low priority. Moving the farm to
  a new net is one change on the dashboard; every machine switches after its
  current games.
- **Limits.** Each machine's owner sets the most threads and the hours the farm
  may use (`ironfarm limit`). The farm decides what runs within them and cannot
  run anything other than IronRook's own jobs.
- **Sending.** Finished games go to the server every few minutes in
  checksummed batches over HTTPS. A batch stays on the machine until the server
  confirms it; a dropped connection only delays it.
- **Keeping.** Every night the server pushes new data to the
  [IronRook dataset](https://huggingface.co/datasets/alexhutlet/ironrook-data)
  on Hugging Face and checks each part's size and checksum against the hub.
  Data is never deleted automatically unless a disk is nearly full, and then
  only data already verified on Hugging Face.
- **Watching.** The dashboard shows the farm's rate, each machine and each run;
  the server can also send messages to a Matrix room when a machine goes quiet,
  a disk fills up or a check fails.

The client runs on Linux, Windows and macOS, or in Docker; the server runs on
Linux, usually in Docker behind a Cloudflare Tunnel, so it needs no open ports.

## Building

```sh
cargo build --release      # target/release/ironfarm
```

## How this was built

IronFarm is written with AI coding agents, mostly Anthropic's Claude (Claude
Code). I direct the work: what it should do, how it is tested and what ships.

## Licence

Copyright © 2026 Alexander Hutlet.

IronFarm is free software under the GNU Affero General Public License v3.0 or
later: see [LICENSE](LICENSE).
