# Running the farm server

The server runs in Docker next to `cloudflared`, which connects it to a
Cloudflare Tunnel; nothing on the host is opened to the network. It needs
little: 1 GB of memory (a backup compresses up to 256 MB of games at a time)
and disk space for the games it holds between backups.

1. **Cloudflare.** Create a tunnel (Zero Trust → Networks → Tunnels) and copy
   its token. Give it a public hostname, e.g. `farm.example.org`, pointing at
   `http://ironfarm:8080`. Create a Turnstile widget for the same hostname
   (mode Managed) for the login page.
2. **Hugging Face** (for backups). A dataset, and a token with write access
   to it.
3. **A folder on the server:**
   ```sh
   mkdir ironfarm && cd ironfarm
   base=https://raw.githubusercontent.com/ahutlet/ironfarm/main/deploy
   curl -fsSLO $base/docker-compose.yml
   curl -fsSL -o ironfarm.toml $base/ironfarm.toml.example   # set public_url, turnstile_site_key, hf_repo
   curl -fsSL -o .env $base/env.example && chmod 600 .env    # fill in the secrets
   mkdir data
   docker compose up -d
   ```
4. **First start.** The server prints the admin key once:
   `docker compose logs ironfarm | grep ifa_`. Open the farm's address, create
   your account with it, and keep the key somewhere safe (it resets forgotten
   passwords: `ironfarm admin users passwd <name>`).
5. **Updating:** `docker compose pull && docker compose up -d`. The data
   folder and the database are kept. The image tag `1` follows every
   published 1.x release. Machines keep working while the server is down and
   send their games afterwards.

## Settings (`ironfarm.toml`)

| Setting | Default | |
|---|---|---|
| `public_url` | | the farm's address as machines reach it (used in install lines) |
| `listen` | `0.0.0.0:8080` | inside the container |
| `data_dir` | `/data` | the database, the games, the farm's copies of builds and nets |
| `poll_seconds` | `60` | how often machines check in |
| `turnstile_site_key` | none | Turnstile on the login page; its secret is `IRONFARM_TURNSTILE_SECRET` in `.env` |
| `hf_repo` | none | the Hugging Face dataset for backups (`user/name`); the token is `HF_TOKEN` in `.env` |
| `backup_time` | `03:00` | when the nightly backup runs, in the server's time zone |
| `backup_min_bytes` | 64 MB | a machine's file waits until this much is new (an ended run's: any amount) |
| `free_at_percent` | `90` | disk use above which games already verified on Hugging Face are freed |

## Backups

Each night the farm cuts the new whole games from every machine's file into
parts and pushes them, with the dataset's `manifest.json`, in one commit:
`<generation>/<generation>-f<NN>-p<NNN>.games.zst` (for a run called `gen18`,
`gen18/gen18-f01-p001.games.zst`: machine 1's first part). A part counts as
backed up only after the farm has read the manifest back and its size and
SHA-256 match the farm's own copy. If the connection breaks after an upload,
the next backup finds the part on the hub by its checksum and goes on after
it. Trouble with one machine's file does not hold up the others.

A backup that fails (or is refused because someone else changed the dataset
meanwhile) is tried again up to three times, half an hour apart, then the next
night; one that was due while the server was down runs when it is up again.
Failures show on the dashboard and as a notification.

A file `data/hf-card-template.md`, if present, becomes the dataset card
(`README.md` on Hugging Face) with each backup: `{intro}` is replaced by a
paragraph with the totals and `{table}` by one table row per generation.

The dashboard's **Data** page (and `ironfarm admin data`) shows, for every
machine and run, what is on disk, what is on Hugging Face and what exists
only on the farm; **Free** drops the verified part of a file, **Delete**
removes a whole file (if part of it is not on Hugging Face, after you type the
run's name).

Once the disk is `free_at_percent` full, the farm frees the oldest verified
games by itself, whether or not backups are working.

## After a crash or power cut

Nothing needs doing. When it starts, the server cuts a half-written game off
the end of a file, counts games that were written but not yet recorded,
finishes an interrupted freeing of space, and takes up runs that were still
being prepared. The **Overview** page's events say what was put right.

## Runs

`ironfarm admin runs new` refuses the options the client sets itself (`out`,
`threads`, `net`, `format`, `positions`, `tree`, `seed`). `shard=auto` gives
every machine its own slice of the openings; machines that are paused or have
not worked for two hours do not count, so their slices are played by others.

Builds uploaded with `ironfarm admin files add --kind engine` run only on
machines whose owner has allowed it: `ironfarm limit --custom-builds allow`.

## Building the image yourself

`docker-compose.yml` has the lines to build from a clone of this repository
instead of pulling the image (`build: ./src`).
