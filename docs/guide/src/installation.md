# Installation

Strait ships three ways (CLI-35):

- **An OCI image**, `ghcr.io/strait-sync/strait`, for `linux/amd64` and `linux/arm64`. It is the recommended way to run Strait on a server: it carries the `git` and `git-lfs` Strait needs.
- **Static Linux binaries** (x86_64, aarch64) and **macOS binaries** (Apple silicon, Intel), on [GitHub Releases](https://github.com/strait-sync/strait/releases).
- **`cargo install strait`**, which builds the binary from crates.io.

Windows is not supported.

## What Strait needs

Outside the image, Strait runs the `git` it finds on `PATH`, which must be 2.41 or later, and `git-lfs`. Check with:

```sh
git --version
git lfs version
```

Strait keeps its state in a **data directory**, which must be on a local filesystem, not a network one: Strait warns when it finds NFS, SMB or the like. It holds what Strait has copied and where: losing it, or putting back an older copy, makes Strait create its copies again (see [the limits](limits.md#the-data-directory)).

Strait finds its files this way (CLI-2):

- the configuration file is `--config <path>`, else `$STRAIT_CONFIG`, else `$XDG_CONFIG_HOME/strait/strait.toml`, else `~/.config/strait/strait.toml`;
- the data directory is `--data-dir <path>`, else `$XDG_STATE_HOME/strait`, else `~/.local/state/strait`.

The flags go before or after the command: `strait --config strait.toml run --once` and `strait run --once --config strait.toml` are the same.

## The OCI image

```sh
docker pull ghcr.io/strait-sync/strait:latest
docker run --rm ghcr.io/strait-sync/strait:latest --version
```

In the image, the configuration file is `/etc/strait/strait.toml` and the data directory `/var/lib/strait`. Strait runs as user `strait` (uid 10001), which must be able to read the file and the secrets. The image's default command is `strait run`, the daemon. [Running Strait](running.md#the-oci-image) shows how to run the container.

## Binaries from GitHub Releases

Each release has one archive per platform, `strait-<version>-<target>.tar.gz`, and `SHA256SUMS`. Set `version` to the release you want, from the [releases page](https://github.com/strait-sync/strait/releases):

```sh
version=0.0.3
target=x86_64-unknown-linux-musl   # or aarch64-unknown-linux-musl, aarch64-apple-darwin, x86_64-apple-darwin
curl --fail --location --remote-name-all \
  "https://github.com/strait-sync/strait/releases/download/v$version/strait-$version-$target.tar.gz" \
  "https://github.com/strait-sync/strait/releases/download/v$version/SHA256SUMS"
sha256sum --check --ignore-missing SHA256SUMS
tar -xzf "strait-$version-$target.tar.gz"
sudo install -m 0755 "strait-$version-$target/strait" /usr/local/bin/strait
strait --version
```

On macOS, check the archive with `shasum -a 256 --check --ignore-missing SHA256SUMS`.

## `cargo install`

With a Rust toolchain (1.88 or later):

```sh
cargo install strait --locked
strait --version
```

The binary lands in `~/.cargo/bin`. It needs `git` and `git-lfs` like the release binaries.
