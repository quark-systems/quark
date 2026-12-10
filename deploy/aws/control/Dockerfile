# The control plane's image (quark-control), for ECS Fargate on Arm.
# Build from the repository root:
#   docker build --platform linux/arm64 -f deploy/aws/control/Dockerfile -t quark-control .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p quark-control \
 && cp target/release/quark-control /quark-control

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && curl -fsSL -o /etc/ssl/rds-global-bundle.pem https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem \
 && apt-get purge -y curl && apt-get autoremove -y && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 quark
COPY --from=build /quark-control /usr/local/bin/quark-control
USER quark
ENV QUARK_CONTROL_DATABASE_CA=/etc/ssl/rds-global-bundle.pem
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/quark-control"]
