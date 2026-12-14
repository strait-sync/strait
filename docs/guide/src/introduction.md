# Introduction

Strait keeps a copy of your GitHub projects on Forgejo: repositories with their branches and tags, and issues with their comments, labels and milestones. The copies on Forgejo are **replicas**: Strait creates them and keeps them up to date, and an edit made there by hand doesn't last: Strait puts the source's version back. GitHub stays the source of truth.

This guide covers the **preview**, a 0.0.x release published so people can try Strait before its first milestone. The preview is experimental, and it has limits: [The preview's limits](limits.md) lists them, and you should read that page before pointing Strait at anything you care about.

## How a deployment looks

A deployment is one configuration file, one data directory and the `strait` binary. In the preview, `strait run --once` does one pass and exits: it reads every source, brings every replica up to date, then stops. A timer or cron runs it again. The daemon, `strait run`, which keeps running, comes later.

The configuration declares:

- **instances**: the forges Strait talks to, such as `https://github.com` and your Forgejo;
- **credentials**: a token for each, kept in a file or an environment variable, never in the configuration;
- **syncs**: each one source namespace (a GitHub organization or user) and one or more destinations (a Forgejo organization or user).

## Where to start

1. [Install Strait](installation.md).
2. Follow a [quick start](quick-start/README.md): a GitHub organization to a Forgejo organization, or your own GitHub account to your own Forgejo account.
3. [Run it on a schedule](running.md).

## About this guide

The guide lives in [`docs/guide/`](https://github.com/strait-sync/strait/tree/main/docs/guide) in Strait's repository. Like all of Strait's documentation, it is licensed under [Creative Commons Attribution 4.0 International](https://creativecommons.org/licenses/by/4.0/) (`CC-BY-4.0`): you may copy, adapt and republish it if you credit the Strait contributors. Strait's design decisions are in [`docs/adr/`](https://github.com/strait-sync/strait/tree/main/docs/adr), and its first milestone's spec in [`docs/spec/`](https://github.com/strait-sync/strait/tree/main/docs/spec).
