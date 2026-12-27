# Quark Cloud's image (quark-control, and the admin console it serves at /console/), for ECS
# Fargate on Arm and for the local Quark Cluster. Build from the repository root:
#   docker build --platform linux/arm64 -f deploy/aws/control/Dockerfile -t quark-control .

# The admin console: a web app in app/ (vite.console.config.ts). CI typechecks it, so this only bundles.
FROM node:25-bookworm-slim@sha256:81db02c4b671288a03915da9534dbd54f96d0e7c24d80ccc54f5b36b2e684370 AS console
WORKDIR /src/app
COPY app/package.json app/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY docs/design-system /src/docs/design-system
# What this build is (app/buildInfo.ts): the release from Cargo.toml, the commit from .quark-build, which the deploy
# scripts write into their source copy (the bracket lets a plain checkout without it build too).
COPY Cargo.toml .quark-buil[d] /src/
COPY app ./
RUN npx vite build -c vite.console.config.ts

FROM rust:1-bookworm@sha256:348bbd81d9ca743b08e1093f830fb4c0460cedbf34e99689bb8f68872a33efd8 AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p quark-control \
 && cp target/release/quark-control /quark-control

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && curl -fsSL -o /etc/ssl/rds-global-bundle.pem https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem \
 && apt-get purge -y curl && apt-get autoremove -y && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 quark
COPY --from=build /quark-control /usr/local/bin/quark-control
COPY --from=console /src/app/dist-console /usr/share/quark-control/console
USER quark
ENV QUARK_CONTROL_DATABASE_CA=/etc/ssl/rds-global-bundle.pem
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/quark-control"]
