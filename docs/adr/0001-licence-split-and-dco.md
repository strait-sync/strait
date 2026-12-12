---
status: accepted
---

# Licence split by role, contributions under the DCO

Everything a third party needs to build a connector or to talk to Strait is licensed Apache-2.0. Everything that performs sync is licensed AGPL-3.0-or-later. Contributions are accepted under the Developer Certificate of Origin, with no CLA. We assign licences by role rather than by component name. That way the core connectors, the part that is costly to maintain and that the hosted offer sells relief from, can't be reused in a closed hosted service. Plugin authors still get a permissive SDK and a permissive starting point.

## The rule

| Role | Licence | Components |
| --- | --- | --- |
| Building a connector, or talking to Strait | `Apache-2.0` | Canonical model, connector protocol, SDK, conformance kit, example connector |
| Performing sync | `AGPL-3.0-or-later` | Engine, core connectors, server, and any CLI that embeds the engine |

A new crate takes its licence from this rule. If a crate fits neither role, it needs a new ADR.

- **The CLI** is AGPL when it embeds the engine. A binary that links the engine is distributed under AGPL as a whole, whatever its own crate declares. Only a thin client that talks to a running server over the network could be Apache-2.0.
- **The example connector** targets a fake, in-memory forge (or one backed by local files), never a real one. It teaches the whole protocol, serves as the reference fixture for the conformance kit, and lets the engine's tests run with no network. If it targeted a real forge it would grow into a permissively licensed core connector.
- **Code that only the hosted offer uses** (dashboard, SSO, billing) is out of this ADR's scope and gets its licence in the SaaS effort. That code can't relicense engine code (see the DCO consequence below).

## Licence versions

- `AGPL-3.0-or-later`, not `-only`. Under the DCO the project can never relicense, so "or later" is the only route to a future AGPL version.
- Plain `Apache-2.0`, not the Rust-customary `MIT OR Apache-2.0`. We want the patent grant, and the dual licence mostly helps GPLv2-only projects, which are not an audience here.

## Documentation

The documentation is licensed `CC-BY-4.0`: the ADRs, the spec, the README, `CONTEXT.md` and every other Markdown file in the repository. Anyone may copy, adapt and republish it if they credit the Strait contributors. A connector author can then quote the protocol's documentation in their own, whatever its licence, as they can already build on the Apache-2.0 SDK. Code keeps the licence of its role wherever it lives: the scripts in `scripts/` stay `AGPL-3.0-or-later`. `REUSE.toml` gives each Markdown file its licence, since Markdown files carry no SPDX header.

## Contributions

The DCO (`Signed-off-by` on every commit), enforced by a required check on pull requests. We gave up two options:

- **No commercial licence exceptions.** The project can't sell a non-AGPL licence to the engine without every contributor's agreement. The business model sells hosting and enterprise operations, not licence exceptions, so this costs nothing the vision plans to use.
- **No privileged operator.** The hosted offer gets no special rights to contributors' code. It complies with AGPL for the engine like any other host.

## Third-party API descriptions and terms

- **GitLab's OpenAPI spec is CC BY-SA 4.0.** A client generated from it must contain only names, types, paths and enums. Those are interface facts, not protected expression (SAS v. World Programming, C-406/10; Google v. Oracle). Descriptive prose from the spec is never copied into code: link to docs.gitlab.com instead. A NOTICE credits GitLab Inc. and names the spec commit used. Hand-writing the types is always allowed. If prose ever has to be kept, the generated files go in their own `GPL-3.0-only` crate, through CC's one-way compatibility with GPLv3, combined with the AGPL connector under AGPL §13. They can never be Apache-2.0. Because the GitLab connector is a core connector (AGPL), this never reaches the Apache side.
- **GitLab's API Terms (§1.3.10) ask integrations to provide a separate EULA.** Strait's licence is that EULA. The README says so in a short "End-user licence" section: the licence is solely between users and the Strait authors; GitLab is not a party and does not endorse Strait; use of GitLab's APIs stays under GitLab's terms. No click-through acceptance.
- Background: private research notes; their CC BY-SA and EULA findings are summarised above.

## Publication of design documents

ADRs and the spec are written in the private `strait-sync/design` repository. The set is published to `strait-sync/strait/docs/` in one go when the first milestone's spec is complete, before coding starts. A coherent set of decisions reads better than a trickle of half-settled ones. Research notes, some of which discuss legal risk, stay private. The design repository is archived or opened at launch.

## Horizon check

- **H2 (N-to-N, two-way):** not affected. Licences don't depend on sync direction.
- **H3 plugins:** kept open **on one condition**: plugins talk to the engine over the serialised connector protocol, out of process. A plugin loaded in-process and linked into the AGPL engine could be considered a combined work, so proprietary plugins would no longer be possible. The ADR on the connector interface must preserve the out-of-process path. _Amended by [ADR 0011](0011-connector-protocol.md): strengthened to no dynamic loading of any kind; only crates of the Strait workspace run in process._
- **H3 interconnection, ForgeFed, backups, CI translation:** they are sync, so they fall on the AGPL side. Nothing is closed.

## Not covered

- Trademark policy for the name "Strait": deferred to the SaaS effort.
