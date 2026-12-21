# IronFarm: one image for the server and the client.
#   server:  docker compose (see deploy/docker-compose.yml)
#   client:  docker run -e IRONFARM_KEY=if_... -v ironfarm:/data <image>
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/ironfarm /usr/local/bin/ironfarm
ENV IRONFARM_DATA=/data
VOLUME /data
ENTRYPOINT ["ironfarm"]
CMD ["run"]
