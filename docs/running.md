# Installing and running Strait

A deployment is one long-running process, `strait run`, with one configuration file and one data directory ([ADR 0010](adr/0010-running-strait.md)). Strait ships three ways (CLI-35):

- **An OCI image**, `ghcr.io/strait-sync/strait`, for `linux/amd64` and `linux/arm64`. It is the recommended way to run the daemon: it carries the `git` and `git-lfs` Strait needs.
- **Static Linux binaries** (x86_64, aarch64) and **macOS binaries** (Apple silicon, Intel), on [GitHub Releases](https://github.com/strait-sync/strait/releases).
- **`cargo install strait`**, which builds the binary from crates.io.

Windows is not supported in the first milestone.

> `strait run` as a daemon is not built yet: the milestone's current builds sweep once with `strait run --once`. The image and the unit below run the daemon, and will once it lands.

## What Strait needs

Outside the image, Strait runs the `git` it finds on `PATH`, which must be 2.41 or later, and `git-lfs`. The data directory must be on a local filesystem: `strait config check` warns when it is on a network one (CLI-11).

The configuration file is `--config <path>`, else `$STRAIT_CONFIG`, else `$XDG_CONFIG_HOME/strait/strait.toml`. The data directory is `--data-dir <path>`, else `$XDG_STATE_HOME/strait` (CLI-2). Tokens are never in the file: each credential names a `token_file` or a `token_env` (CLI-7).

## The OCI image

In the image, the configuration file is `/etc/strait/strait.toml` and the data directory `/var/lib/strait`. Strait runs as user `strait` (uid 10001), which must be able to read the file and the secrets.

```sh
docker run --detach --name strait --restart unless-stopped \
  --volume /srv/strait/strait.toml:/etc/strait/strait.toml:ro \
  --volume /srv/strait/secrets:/run/secrets:ro \
  --volume strait-data:/var/lib/strait \
  ghcr.io/strait-sync/strait:latest
```

with credentials such as:

```toml
[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/run/secrets/github-acme"
```

`docker kill --signal HUP strait` reloads the configuration, as `strait reload` does (CLI-13). Other commands run in the same container: `docker exec strait strait <command>`.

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

## A systemd unit

An example unit for a binary installed as `/usr/local/bin/strait`, running as a system user of its own:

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
Type=exec
User=strait
Group=strait
ExecStart=/usr/local/bin/strait run --config /etc/strait/strait.toml --data-dir /var/lib/strait
# A reload re-reads the file; a file that fails validation leaves the running one (CLI-13).
ExecReload=kill -HUP $MAINPID
Restart=on-failure
RestartSec=30s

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

[Install]
WantedBy=multi-user.target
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
sudo systemctl enable --now strait
sudo systemctl reload strait     # after editing /etc/strait/strait.toml
journalctl --unit strait --follow
```

Commands other than `run` take the same paths: `sudo -u strait strait --config /etc/strait/strait.toml --data-dir /var/lib/strait <command>`.

## Making a release

A maintainer bumps the workspace version in `Cargo.toml`, the `version` of each workspace crate under `[workspace.dependencies]` with it, and `Cargo.lock`, then pushes a tag `v<version>` on the commit. The [release workflow](../.github/workflows/release.yml) builds and checks the binaries and the image (CLI-A13), pushes the image to `ghcr.io`, creates the GitHub release with the archives and `SHA256SUMS`, and publishes the crates to crates.io with the `CARGO_REGISTRY_TOKEN` secret of the `crates-io` environment. CI runs `cargo publish --workspace --dry-run` on every pull request, so each crate the binary depends on stays publishable.
