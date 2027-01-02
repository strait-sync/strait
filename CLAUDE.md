# Strait

## Repo rules

- Work on a branch named after its ticket, `<number>-<slug>` (for example `8-tracer-branches-and-tags-to-forgejo`). Never commit to `main`.
- Commits follow Conventional Commits and are signed off for the DCO: `git commit -s` ([ADR 0001](docs/adr/0001-licence-split-and-dco.md)).
- Every source file starts with an SPDX licence header matching its crate's licence. Crates take `Apache-2.0` or `AGPL-3.0-or-later` by role ([spec README](docs/spec/README.md), [ADR 0001](docs/adr/0001-licence-split-and-dco.md#the-rule)).
- Where the spec and an ADR disagree, the ADR is right. Stop and flag the conflict; don't pick one silently.
- Tickets, commits and PRs cite the spec requirement ids they implement (for example `ENG-12`).
- A new ticket joins the `v0.1` milestone only if v0.1 can't ship without it. Otherwise it stays out, and the ticket says why it can wait.
- English everywhere: code, comments, docs, tickets, commits and PRs.
- Keep source files under about 800 lines, tests excluded. Engine,
  connectors and the fake forge each have one module per object kind;
  a ticket that adds a kind adds its module rather than growing a
  shared file. When a file crosses the limit, split it in a refactor
  commit before the ticket's feature commits.
- The user guide in `docs/guide/` (an mdBook, CC-BY-4.0) describes what the
  released binary does, and nothing else. A change to something a user sees
  (a command or flag, a configuration key, a credential's kind or scopes, an
  exit code, a limit, what a replica holds) updates the guide in the same PR.
  Its configuration tables must match the keys the binary parses: the
  `guide` test of `strait-engine` fails otherwise. An ADR or spec text that
  promises "the docs" will say something adds a line to
  `docs/guide/src/docs-promises.md`, and a feature that keeps one ticks it.

## Agent skills

### Issue tracker

Issues live in GitHub Issues for `strait-sync/strait`, managed with the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the default label names: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one glossary (`CONTEXT.md`) and one ADR set (`docs/adr/`) at the repo root, plus the milestone spec in `docs/spec/`. See `docs/agents/domain.md`.
