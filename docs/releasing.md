# Making a release

A maintainer bumps the workspace version in `Cargo.toml`, the `=<version>` requirement of each workspace crate under `[workspace.dependencies]` with it (Cargo can't inherit the workspace version there, and the licence check fails on one left behind), and `Cargo.lock`, then pushes a tag `v<version>` on the commit. The [release workflow](../.github/workflows/release.yml) builds and checks the binaries and the image (CLI-A13), pushes the image to `ghcr.io`, creates the GitHub release with the archives and `SHA256SUMS`, and publishes the crates to crates.io with the `CARGO_REGISTRY_TOKEN` secret of the `crates-io` environment. A pre-release version such as `0.1.0-rc.1` makes a GitHub pre-release and moves no `latest` tag. CI runs `cargo publish --workspace --dry-run` on every pull request, so each crate the binary depends on stays publishable.

The user guide in [`guide/`](guide/) says how to install and run what a release ships.
