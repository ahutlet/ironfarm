# IronFarm from source: one image for the server and the client.
#   server:  docker compose (see deploy/docker-compose.yml)
#   client:  docker run -e IRONFARM_KEY=if_... -v ironfarm:/data <image>
# Releases publish the same image, built from the release binaries
# (deploy/Dockerfile.release), as ghcr.io/ahutlet/ironfarm.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM debian:bookworm-slim
# Python with huggingface_hub and zstandard: the server's backups use them.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates python3 python3-venv \
 && rm -rf /var/lib/apt/lists/* \
 && python3 -m venv /opt/hf && /opt/hf/bin/pip install --no-cache-dir "huggingface_hub>=1,<3" zstandard
ENV PATH=/opt/hf/bin:$PATH IRONFARM_DATA=/data
COPY tools/hf_push.py /usr/local/share/ironfarm/hf_push.py
COPY --from=build /src/target/release/ironfarm /usr/local/bin/ironfarm
VOLUME /data
ENTRYPOINT ["ironfarm"]
CMD ["run"]
