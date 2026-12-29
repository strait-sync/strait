# Live runs of the conformance kit

Strait's own runs of [`strait-kit`](../strait-kit), on its core connectors and against real forges: what [the kit's spec](../../docs/spec/conformance-kit.md) calls the live kit (KIT-14). A plugin's author runs the kit from a program of their own instead (KIT-15), as the kit's documentation says how.

## In CI

[`kit.yml`](../../.github/workflows/kit.yml) runs it:

- every night on `main`, the connectors in process on one night and over the wire on the next;
- on a pull request, in process, once a maintainer adds the label `kit-live`. [`kit-label.yml`](../../.github/workflows/kit-label.yml) drops the label on each push. A pull request from a fork never runs it, labelled or not: its tests run with no network and no secret in `ci.yml`.

The repository needs the label `kit-live` and an environment of that name, whose deployments are limited to `main` and to pull requests' merge refs. The environment holds:

- the variable `KIT_INSTANCES`: a file like [`instances.example.toml`](instances.example.toml), which names no secret. Without it, a run warns that it ran on nothing;
- the secret `KIT_GITHUB_APP_KEY`, the App's private key, which a run writes to `github-app.pem` beside that file;
- one secret a token, each scoped to what the kit owns: `KIT_GITHUB_TOKEN`, `KIT_GITHUB_HANDS_TOKEN`, `KIT_GITHUB_USER_TOKEN`, `KIT_GITHUB_USER_HANDS_TOKEN`, `KIT_GITLAB_COM_TOKEN`, `KIT_GITLAB_OWNER_TOKEN`, `KIT_GITLAB_MAINTAINER_TOKEN`, `KIT_GITLAB_DEVELOPER_TOKEN`, `KIT_FORGEJO_TOKEN` and `KIT_FORGEJO_USER_TOKEN`. The four of GitHub's are Strait's own read-only tokens and, as `HANDS`, the ones that make the changes a person would.

## By hand

```sh
cargo run -p strait-kit-live -- run --instances instances.toml
```

`--subject` picks one subject of the file, `--served-by target/debug/strait` drives the connectors over the wire, and `--reports` keeps each report as JSON. It exits `0` when no case failed, `1` when one did, and `2` when it couldn't run.

**A run deletes every repository whose name starts with `strait-kit-` in the namespaces of its subjects**, the scratch one included, whoever made it: a run that was stopped leaves its own there. It also deletes every issue of `strait-scratch` in the scratch namespace, where a connector writes its proofs. It deletes no other repository but what KIT-C12 has just created under a name no prefix can be on, such as `github`. Give it namespaces of its own, and never two runs at once.

`strait-kit-live table report.json…` prints the proven-versions table those reports make (KIT-4), as each connector's `techniques.rs` holds it. Shipping it is a change like any other, reviewed.
