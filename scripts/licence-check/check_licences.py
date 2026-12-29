# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

"""Check that every workspace crate carries the licence of its role (ADR 0001, PROTO-33, PROTO-A11).

The crate's licence field, and the SPDX header of each of its Rust and TOML files. The
`strait` binary and every workspace crate it depends on can also be published, since
`cargo install strait` builds them from crates.io, each ships its licence's text as its
`LICENSE`, and each requires the others at exactly their version, the workspace's (CLI-35).
"""

import json
import re
import subprocess
import sys
from pathlib import Path

BUILDING_CONNECTORS = "building a connector, or talking to Strait"
PERFORMING_SYNC = "performing sync"
# Not one of ADR 0001's two roles: tooling that lives in the repository and is never
# published, which ADR 0001 ("Documentation") keeps AGPL-3.0-or-later like `scripts/`.
REPOSITORY_TOOLING = "in-repository tooling, never published"

# ADR 0001, "The rule".
ROLE_LICENCES = {
    BUILDING_CONNECTORS: "Apache-2.0",
    PERFORMING_SYNC: "AGPL-3.0-or-later",
    REPOSITORY_TOOLING: "AGPL-3.0-or-later",
}

# Every workspace crate and its role. A new crate gets its line here, in review.
CRATE_ROLES = {
    "strait-schema": BUILDING_CONNECTORS,  # canonical model, connector protocol, control messages
    "strait-sdk": BUILDING_CONNECTORS,
    "strait-fake-forge": BUILDING_CONNECTORS,  # the example connector (PROTO-34)
    "strait-kit": BUILDING_CONNECTORS,  # the conformance kit (KIT-1)
    "strait-engine": PERFORMING_SYNC,
    "strait-github": PERFORMING_SYNC,  # core connector
    "strait-gitlab": PERFORMING_SYNC,  # core connector
    "strait-forgejo": PERFORMING_SYNC,  # core connector
    "strait": PERFORMING_SYNC,  # the CLI, which embeds the engine
    "strait-kit-live": REPOSITORY_TOOLING,  # the kit's live runs, on the core connectors (KIT-14)
    "xtask": REPOSITORY_TOOLING,  # its output, the schema's generated types, is Apache-2.0
}


def check(metadata, crate_roles):
    """Return one line per problem found in the workspace `cargo metadata` describes."""
    members = set(metadata["workspace_members"])
    crates = [p for p in metadata["packages"] if p["id"] in members]
    problems = []
    for package in crates:
        name = package["name"]
        role = crate_roles.get(name)
        if role is None:
            problems.append(
                f"{name}: no role; give it one in CRATE_ROLES "
                "(a crate that fits neither role needs a new ADR, ADR 0001)"
            )
            continue
        expected = ROLE_LICENCES[role]
        if package["license"] != expected:
            problems.append(
                f"{name}: licence is {package['license']}, "
                f"its role ({role}) takes {expected}"
            )
        crate_dir = Path(package["manifest_path"]).parent
        for source in sorted(crate_dir.rglob("*")):
            if source.suffix not in COMMENT_PREFIXES:
                continue
            if "target" in source.relative_to(crate_dir).parts:
                continue
            found = header_licence(source)
            if found != expected:
                # REUSE-IgnoreStart
                problems.append(
                    f"{source}: SPDX-License-Identifier is {found}, "
                    f"its crate {name} is {expected}"
                )
                # REUSE-IgnoreEnd
    names = {p["name"] for p in crates}
    for name in sorted(crate_roles.keys() - names):
        problems.append(f"{name}: has a role in CRATE_ROLES but is not a workspace crate")
    problems += publishing(metadata, crates, crate_roles)
    return problems


# The binary `cargo install strait` installs.
BINARY = "strait"


def publishing(metadata, crates, crate_roles):
    """The problems with publishing the binary's crate and the workspace crates it needs."""
    by_name = {p["name"]: p for p in crates}
    licences = Path(metadata["workspace_root"]) / "LICENSES"
    problems = []
    for name in sorted(published_with_binary(by_name)):
        package = by_name[name]
        if package.get("publish") == []:
            problems.append(
                f"{name}: `cargo install {BINARY}` needs it on crates.io, "
                "but its manifest says `publish = false`"
            )
        for dependency in package["dependencies"]:
            needed = by_name.get(dependency["name"])
            if dependency["kind"] == "dev" or needed is None:
                continue
            exact = f"={needed['version']}"
            if dependency["req"] != exact:
                problems.append(
                    f"{name}: requires {dependency['name']} {dependency['req']}, "
                    f"not {exact}, its version; set it in [workspace.dependencies]"
                )
        role = crate_roles.get(name)
        if role is None:
            continue
        expected = ROLE_LICENCES[role]
        licence_file = Path(package["manifest_path"]).parent / "LICENSE"
        if not licence_file.is_file():
            problems.append(
                f"{licence_file}: missing; {name} is published, "
                f"with the text of {expected} (LICENSES/{expected}.txt)"
            )
        elif licence_file.read_bytes() != (licences / f"{expected}.txt").read_bytes():
            problems.append(
                f"{licence_file}: not the text of {expected}, "
                f"the licence of {name} (LICENSES/{expected}.txt)"
            )
    return problems


def published_with_binary(by_name):
    """The binary's crate and every workspace crate it needs to build, an optional one too."""
    if BINARY not in by_name:
        return set()
    needed = set()
    pending = [BINARY]
    while pending:
        name = pending.pop()
        if name in needed:
            continue
        needed.add(name)
        for dependency in by_name[name]["dependencies"]:
            # Cargo strips dev-dependencies from a published manifest; it keeps the rest.
            if dependency["kind"] != "dev" and dependency["name"] in by_name:
                pending.append(dependency["name"])
    return needed


# REUSE-IgnoreStart
SPDX_LICENCE = re.compile(r"SPDX-License-Identifier:\s*(\S+)")
# REUSE-IgnoreEnd

# The files of a crate whose headers are checked, and how each starts a comment.
COMMENT_PREFIXES = {".rs": "//", ".toml": "#"}


def header_licence(source):
    """The licence in a file's leading comment block, or None."""
    prefix = COMMENT_PREFIXES[source.suffix]
    for line in source.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped and not stripped.startswith(prefix):
            return None
        match = SPDX_LICENCE.search(stripped)
        if match:
            return match.group(1)
    return None


def main():
    metadata = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    problems = check(metadata, CRATE_ROLES)
    for problem in problems:
        print(problem)
    print("licence problems:", len(problems))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
