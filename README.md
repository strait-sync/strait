# Strait

**Continuous synchronization between Git forges.**

Strait keeps your repositories, issues, pull requests and releases in sync across GitHub, GitLab, Forgejo, Gitea and other forges. Not a one-time migration: once two forges are linked, they stay in sync. A repository created on one appears on the others, an issue opened on one is mirrored to the others.

> **Status: preview, ahead of the first milestone.** Strait 0.0.x copies GitHub to Forgejo, and its repositories and issues to GitLab, and is experimental: read [its limits](#the-preview) before trying it. The milestone's design decisions are in [`docs/adr/`](docs/adr/), its spec in [`docs/spec/`](docs/spec/), and the project's vocabulary in [`CONTEXT.md`](CONTEXT.md).

## Why

Keeping several forges in sync today means either mirroring the Git data only, or running one-shot import tools that freeze a copy at a given moment. Neither keeps a whole project (code, issues, reviews, releases) up to date between platforms.

Strait aims to cover cases such as:

- keeping a full, up-to-date backup of your projects on a self-hosted forge;
- moving from one forge to another gradually, with both staying in sync during the transition;
- staying visible on GitHub while working on Forgejo or Codeberg;
- organizations spread across several forges that need one consistent view.

## How it works (planned)

Forges never talk to each other directly. Each forge has a **connector** that translates its objects to and from a shared **canonical model**. A sync engine tracks state, maps identifiers between forges and handles conflicts.

Adding support for a new forge means writing one connector, not a translation for every existing forge.

## Roadmap

- **Now:** GitHub to GitLab and Forgejo at once, across a whole organization: repository lifecycle, code, releases, and issues with their comments, labels and milestones. This is the first milestone, specified in [`docs/spec/`](docs/spec/).
- **Next:** pull requests to merge requests; Gitea, Bitbucket and other forges, and GitLab and Forgejo as sources; then N-to-N and two-way sync, and a web interface.
- **Later:** interconnecting multiple forges with topologies and policies, bridging with federated forges (ForgeFed), point-in-time backups.

## The preview

Strait 0.0.x is a preview of the first milestone, published so you can try it. It copies the repositories of a GitHub organization or user, with their branches, tags, issues, comments, labels and milestones, to a Forgejo organization or user, and their repositories, branches, tags, issues and comments to a GitLab group, and keeps them up to date. Its limits:

- **Experimental.** Expect bugs, and changes to the configuration and the data directory between previews.
- **A GitLab replica holds no labels or milestones yet:** its issues go without them.
- **GitLab isn't a source yet,** nor Forgejo: only GitHub is.
- **A rejected object shows only in the logs:** an issue, comment, label or milestone the destination refuses is set aside without failing the run, and nothing else says so yet.
- **The destination must be reachable without an access proxy,** such as Cloudflare Access ([#60](https://github.com/strait-sync/strait/issues/60)).
- **A personal Forgejo destination needs its owner's token with `write:user`,** which Strait uses only on its closed route list.
- **Renaming the GitHub or Forgejo account isn't handled yet** ([#65](https://github.com/strait-sync/strait/issues/65)): update the login in the file.
- **Two syncs into one Forgejo or GitLab namespace must not share repository names yet** ([#66](https://github.com/strait-sync/strait/issues/66)).

[The preview's limits](docs/guide/src/limits.md) in the user guide says more, including what isn't copied yet.

## Installation

```sh
cargo install strait --locked
```

Strait also ships as an OCI image, `ghcr.io/strait-sync/strait`, the recommended way to run it, and as static Linux and macOS binaries on GitHub Releases. The [user guide](docs/guide/src/introduction.md) covers each, a quick start, the configuration, the credentials Strait needs and their exact permissions, and an example systemd unit; `mdbook build docs/guide` builds it as a book.

## Contributing

Design decisions are recorded as ADRs in [`docs/adr/`](docs/adr/), and the first milestone's spec in [`docs/spec/`](docs/spec/). Feedback on them is welcome through issues and discussions; a change to a decision is a pull request that amends its ADR.

The canonical model, the connector protocol and the control messages are JSON Schema files in [`crates/strait-schema/schema/`](crates/strait-schema/schema/). Their Rust types are generated and checked in: after changing a schema file, run `cargo xtask schema` and commit the result. CI fails when the checked-in Rust differs from what the schema generates.

Contributions are accepted under the [Developer Certificate of Origin](https://developercertificate.org/): sign off your commits with `git commit -s`.

## License

Licences are assigned by role ([ADR 0001](docs/adr/0001-licence-split-and-dco.md)):

- What performs sync, the engine, the core connectors, the server and any command-line tool that embeds the engine, is licensed under the [GNU Affero General Public License v3.0](LICENSE) or (at your option) any later version (`AGPL-3.0-or-later`).
- What a third party needs to build a connector or to talk to Strait, the canonical model, the connector protocol, the SDK, the conformance kit and the example connector, is licensed under the [Apache License 2.0](LICENSES/Apache-2.0.txt) (`Apache-2.0`), so that anyone can write a connector for their own forge.
- The documentation, the ADRs, the spec, this README, [`CONTEXT.md`](CONTEXT.md) and every other Markdown file, is licensed under [Creative Commons Attribution 4.0 International](LICENSES/CC-BY-4.0.txt) (`CC-BY-4.0`). The scripts in [`scripts/`](scripts/) stay `AGPL-3.0-or-later`.

Each crate in [`crates/`](crates/) declares its licence in its `Cargo.toml`. Each file carries an SPDX header, or, like the Markdown files, gets its licence from [`REUSE.toml`](REUSE.toml); CI checks both.

### End-user licence

Strait's licence is its end-user licence agreement. It is solely between you and Strait's authors. GitLab is not a party to it and does not endorse Strait, and your use of GitLab's APIs remains subject to [GitLab's API Terms](https://handbook.gitlab.com/handbook/legal/api-terms/).
