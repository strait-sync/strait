# Live runs of the conformance kit

Strait's own runs of [`strait-kit`](../strait-kit), on its core connectors and against real forges: what [the kit's spec](../../docs/spec/conformance-kit.md) calls the live kit (KIT-14). A plugin's author runs the kit from a program of their own instead (KIT-15), as the kit's documentation says how.

## In CI

[`kit.yml`](../../.github/workflows/kit.yml) runs it:

- every night on `main`, the connectors in process on one night and over the wire on the next;
- on a pull request, in process, once a maintainer adds the label `kit-live`. [`kit-label.yml`](../../.github/workflows/kit-label.yml) drops the label on each push. A pull request from a fork never runs it, labelled or not: its tests run with no network and no secret in `ci.yml`.

GitLab.com lets one user create 200 projects a day, and a run creates some 60 there, 44 of them for KIT-C12: count on three runs a day, the nightly one included. Past the limit GitLab.com asks to wait a day. A run waits for nothing past an hour and a half after its start, so its cases fail as `rate_limited`, the log says until when GitLab.com is held, and what the run leaves there goes with the next one.

It has three jobs, all in the environment `kit-live`:

- `hosted`, on GitHub.com and GitLab.com. One runs at a time, whatever started it. The environment holds what it needs: the variable `KIT_INSTANCES`, a file like [`instances.example.toml`](instances.example.toml), which names no secret; the App's private key, which a run writes to `github-app.pem` beside that file; and one secret a token. [SETUP.md](SETUP.md) is the checklist of what to make, with each token's exact permissions. Without `KIT_INSTANCES`, the job fails: it would have run on nothing;
- `self-managed (forgejo)` and `self-managed (gitlab)`, on forges the job starts itself. They are handed no secret.

## On the self-managed forges

```sh
crates/strait-kit-live/forges/run.sh
```

One command, the same as in CI (KIT-12). It starts two Forgejo, one on SQLite and one on PostgreSQL, and a GitLab EE with no licence, as containers of this machine's Docker; makes their users, organizations, tokens, Actions runner, unreadable repository and scratch namespace; runs the kit on them; and removes the containers however the run ended. `run.sh forgejo` and `run.sh gitlab` take one of the two alone, and what follows `--` goes to the kit:

```sh
crates/strait-kit-live/forges/run.sh forgejo -- --subject forgejo-17-sqlite --reports reports
```

It needs `docker`, `curl`, `jq`, `git`, `flock` and `cargo`, and the ports 13017 to 13019 of the loopback interface. GitLab takes some 5 GB of memory and a few minutes to start. The instances and what the kit owns there are in [`forgejo.toml`](forges/forgejo.toml) and [`gitlab.toml`](forges/gitlab.toml), and the versions, pinned by digest, in the script of each. The tokens are made anew each time, and end with the containers.

## By hand

```sh
cargo run -p strait-kit-live -- run --instances instances.toml
```

A run starts by checking that each credential is what the file says it was set up as, its role and its expiry among others (KIT-A4). `check` in place of `run` does that alone, and changes nothing.

`--subject` picks one subject of the file, `--served-by target/debug/strait` drives the connectors over the wire, and `--reports` keeps each report as JSON. It exits `0` when no case failed, `1` when one did, and `2` when it couldn't run.

**A run deletes every repository whose name starts with `strait-kit-` in the namespaces of its subjects**, the scratch one included, whoever made it: a run that was stopped leaves its own there. It also deletes every issue of `strait-scratch` in the scratch namespace, where a connector writes its proofs. It deletes no other repository but what KIT-C12 has just created under a name no prefix can be on, such as `github`. Give it namespaces of its own, and never two runs at once.

`strait-kit-live table report.json…` prints the proven-versions table those reports make (KIT-4), as each connector's `techniques.rs` holds it. Shipping it is a change like any other, reviewed.
