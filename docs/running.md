# Installing and running Strait

A deployment is one long-running process, `strait run`, with one configuration file and one data directory ([ADR 0010](adr/0010-running-strait.md)). Strait ships three ways (CLI-35):

- **An OCI image**, `ghcr.io/strait-sync/strait`, for `linux/amd64` and `linux/arm64`. It is the recommended way to run the daemon: it carries the `git` and `git-lfs` Strait needs.
- **Static Linux binaries** (x86_64, aarch64) and **macOS binaries** (Apple silicon, Intel), on [GitHub Releases](https://github.com/strait-sync/strait/releases).
- **`cargo install strait`**, which builds the binary from crates.io.

Windows is not supported in the first milestone.

Until the daemon lands, `strait run` is not built: `strait run --once` sweeps every source once, drains the write queues and exits, and a timer or cron reruns it. That is what the image runs by default, and what the examples below schedule. A run started while another still holds the data directory exits at once and writes nothing (ST-3), so an overrun can't overlap.

Once the daemon lands (#13), `strait run` keeps running: the image's default command becomes `run`, the container runs with `--restart unless-stopped`, and the service below becomes `Type=exec` with `Restart=on-failure` and `ExecReload=kill -HUP $MAINPID`, a reload re-reading the file (CLI-13). Neither needs a timer then.

## What Strait needs

Outside the image, Strait runs the `git` it finds on `PATH`, which must be 2.41 or later, and `git-lfs`. The data directory must be on a local filesystem: `strait config check` warns when it is on a network one (CLI-11).

The configuration file is `--config <path>`, else `$STRAIT_CONFIG`, else `$XDG_CONFIG_HOME/strait/strait.toml`. The data directory is `--data-dir <path>`, else `$XDG_STATE_HOME/strait` (CLI-2). Tokens are never in the file: each credential names a `token_file` or a `token_env` (CLI-7).

## The OCI image

In the image, the configuration file is `/etc/strait/strait.toml` and the data directory `/var/lib/strait`. Strait runs as user `strait` (uid 10001), which must be able to read the file and the secrets. The image's default command is `strait run --once`.

Create the container once, and run it a first time:

```sh
docker create --name strait \
  --volume /srv/strait/strait.toml:/etc/strait/strait.toml:ro \
  --volume /srv/strait/secrets:/run/secrets:ro \
  --volume strait-data:/var/lib/strait \
  ghcr.io/strait-sync/strait:latest
docker start --attach strait
```

with credentials such as:

```toml
[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/run/secrets/github-acme"
```

Then rerun it on a schedule from the host, with cron every 15 minutes:

```cron
*/15 * * * * docker start --attach strait >> /var/log/strait.log 2>&1
```

or with a systemd timer as below, its service running `docker start --attach strait`. Each run reads the configuration file afresh. Other commands run in a container of their own on the same volumes: `docker run --rm --volumes-from strait ghcr.io/strait-sync/strait:latest <command>`.

## Binaries from GitHub Releases

Each release has one archive per platform, `strait-<version>-<target>.tar.gz`, and `SHA256SUMS`:

```sh
version=0.1.0
target=x86_64-unknown-linux-musl   # or aarch64-unknown-linux-musl, aarch64-apple-darwin, x86_64-apple-darwin
curl --fail --location --remote-name-all \
  "https://github.com/strait-sync/strait/releases/download/v$version/strait-$version-$target.tar.gz" \
  "https://github.com/strait-sync/strait/releases/download/v$version/SHA256SUMS"
sha256sum --check --ignore-missing SHA256SUMS
tar -xzf "strait-$version-$target.tar.gz"
sudo install -m 0755 "strait-$version-$target/strait" /usr/local/bin/strait
```

On macOS, check the archive with `shasum -a 256 --check --ignore-missing SHA256SUMS`.

## A systemd unit and its timer

An example service for a binary installed as `/usr/local/bin/strait`, running as a system user of its own, and a timer that starts it 15 minutes after its last run ended:

```sh
sudo useradd --system --home-dir /var/lib/strait --shell /usr/sbin/nologin strait
```

`/etc/systemd/system/strait.service`:

```ini
[Unit]
Description=Strait, continuous synchronization between Git forges
Documentation=https://github.com/strait-sync/strait/blob/main/docs/running.md
Wants=network-online.target
After=network-online.target

[Service]
Type=oneshot
User=strait
Group=strait
# A oneshot has no start timeout, so a long first sweep isn't cut short.
ExecStart=/usr/local/bin/strait run --once --config /etc/strait/strait.toml --data-dir /var/lib/strait

# The data directory, created and owned by the service's user.
StateDirectory=strait
StateDirectoryMode=0700

# Each secret, readable by the service alone, at /run/credentials/strait.service/<name>:
# the configuration's token_file points there.
LoadCredential=github-acme:/etc/strait/secrets/github-acme
LoadCredential=forgejo-home:/etc/strait/secrets/forgejo-home

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
RestrictNamespaces=yes
LockPersonality=yes
SystemCallArchitectures=native
```

`/etc/systemd/system/strait.timer`:

```ini
[Unit]
Description=Run Strait every 15 minutes

[Timer]
OnBootSec=2min
OnUnitInactiveSec=15min

[Install]
WantedBy=timers.target
```

with credentials such as:

```toml
[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/run/credentials/strait.service/github-acme"
```

Then:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now strait.timer
sudo systemctl start --no-block strait   # a run now, rather than at the next tick
journalctl --unit strait --follow
```

Each run reads `/etc/strait/strait.toml` afresh. Commands other than `run` take the same paths: `sudo -u strait strait --config /etc/strait/strait.toml --data-dir /var/lib/strait <command>`.

## Making a release

A maintainer bumps the workspace version in `Cargo.toml`, the `=<version>` requirement of each workspace crate under `[workspace.dependencies]` with it (Cargo can't inherit the workspace version there, and the licence check fails on one left behind), and `Cargo.lock`, then pushes a tag `v<version>` on the commit. The [release workflow](../.github/workflows/release.yml) builds and checks the binaries and the image (CLI-A13), pushes the image to `ghcr.io`, creates the GitHub release with the archives and `SHA256SUMS`, and publishes the crates to crates.io with the `CARGO_REGISTRY_TOKEN` secret of the `crates-io` environment. A pre-release version such as `0.1.0-rc.1` makes a GitHub pre-release and moves no `latest` tag. CI runs `cargo publish --workspace --dry-run` on every pull request, so each crate the binary depends on stays publishable.
