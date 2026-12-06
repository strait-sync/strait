# Strait

**Continuous synchronization between Git forges.**

Strait keeps your repositories, issues, pull requests and releases in sync across GitHub, GitLab, Forgejo, Gitea and other forges. Not a one-time migration: once two forges are linked, they stay in sync. A repository created on one appears on the others, an issue opened on one is mirrored to the others.

> **Status: early design phase.** Nothing is usable yet. This repository currently holds the project's vision and design decisions. Code will follow.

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

- **Now:** GitHub to GitLab (repositories, code, releases), then issues and pull requests.
- **Next:** Forgejo, Gitea and Bitbucket connectors, N-to-N and two-way sync, web interface.
- **Later:** interconnecting multiple forges with topologies and policies, bridging with federated forges (ForgeFed), point-in-time backups.

## Installation

```sh
cargo install strait
```

The published crate is a placeholder for now.

## Contributing

The project is in its design phase, which is the best time to weigh in. Design decisions are recorded as ADRs in this repository: feedback on them is welcome through issues and discussions.

Contributions are accepted under the [Developer Certificate of Origin](https://developercertificate.org/): sign off your commits with `git commit -s`.

## License

- The sync engine, server and command-line tool are licensed under [AGPL-3.0-only](LICENSE).
- The connector SDK, canonical model and official connectors will be licensed under Apache-2.0, so that anyone can write a connector for their own forge.
