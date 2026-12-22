# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

# The OCI image, the recommended way to run the daemon (CLI-35). It packages a static
# binary the release pipeline has built, never builds one: its build context holds
# `strait`, built for the image's platform, `LICENSE` and `NOTICE`. See
# .github/workflows/release.yml.
#
# Alpine's git is 2.41 or later, which Strait needs, and its git-lfs is packaged with it
# (CLI-A13). tini runs as PID 1: it forwards SIGTERM and SIGHUP (CLI-13) to strait, and
# reaps what git's own children leave behind.
FROM alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc

ARG VERSION=dev

RUN apk add --no-cache ca-certificates git git-lfs tini \
    && addgroup -S -g 10001 strait \
    && adduser -S -D -H -u 10001 -G strait -h /var/lib/strait -s /sbin/nologin strait \
    && mkdir -p /etc/strait /var/lib/strait \
    && chown strait:strait /var/lib/strait

COPY strait /usr/local/bin/strait
COPY LICENSE NOTICE /usr/share/licenses/strait/

# The configuration file is /etc/strait/strait.toml and the data directory
# /var/lib/strait in the image (CLI-2): $XDG_STATE_HOME/strait is the data directory.
ENV STRAIT_CONFIG=/etc/strait/strait.toml \
    XDG_STATE_HOME=/var/lib

USER strait
WORKDIR /var/lib/strait
VOLUME ["/var/lib/strait"]

ENTRYPOINT ["/sbin/tini", "--", "strait"]
# The daemon, which keeps the container up; tini passes it the SIGTERM of `docker stop`.
# `run --once` instead runs one cycle, for a schedule on the host (docs/guide/src/running.md).
CMD ["run"]

LABEL org.opencontainers.image.title="strait" \
      org.opencontainers.image.description="Continuous synchronization between Git forges" \
      org.opencontainers.image.source="https://github.com/strait-sync/strait" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later" \
      org.opencontainers.image.version="${VERSION}"
