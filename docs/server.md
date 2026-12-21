# Running the farm server

The server runs in Docker next to `cloudflared`, which connects it to a
Cloudflare Tunnel; nothing on the host is opened to the network.

1. **Cloudflare.** Create a tunnel (Zero Trust → Networks → Tunnels) and copy
   its token. Give it a public hostname, e.g. `farm.example.org`, pointing at
   `http://ironfarm:8080`. Create a Turnstile widget for the same hostname
   (mode Managed) for the login page.
2. **A folder on the server:**
   ```sh
   mkdir ironfarm && cd ironfarm
   git clone https://github.com/ahutlet/ironfarm src
   cp src/deploy/docker-compose.yml .
   cp src/deploy/ironfarm.toml.example ironfarm.toml     # set public_url and turnstile_site_key
   cp src/deploy/env.example .env && chmod 600 .env       # fill in the secrets
   mkdir data
   docker compose up -d --build
   ```
3. **First start.** The server prints the admin key once:
   `docker compose logs ironfarm | grep ifa_`. Open the farm's address, create
   your account with it, and keep the key somewhere safe (it resets forgotten
   passwords: `ironfarm admin users passwd <name>`).
4. **Updating:** `git -C src pull && docker compose up -d --build`. The data
   folder and the database are kept.
