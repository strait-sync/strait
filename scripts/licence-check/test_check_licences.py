# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

import tempfile
import unittest
from pathlib import Path

from check_licences import BUILDING_CONNECTORS, PERFORMING_SYNC, REPOSITORY_TOOLING, check


WORKSPACE_VERSION = "0.1.0"

LICENCE_TEXTS = {
    "AGPL-3.0-or-later": "GNU AFFERO GENERAL PUBLIC LICENSE\n",
    "Apache-2.0": "Apache License\n",
}


class Workspace:
    """A workspace on disk, and the `cargo metadata` that describes it."""

    def __init__(self, root):
        self.root = Path(root)
        self.packages = []
        (self.root / "LICENSES").mkdir()
        for licence, text in LICENCE_TEXTS.items():
            (self.root / "LICENSES" / f"{licence}.txt").write_text(text)

    def crate(
        self,
        name,
        licence,
        sources=None,
        header=None,
        dependencies=(),
        publish=None,
        licence_text=None,
    ):
        """A crate whose licence field is `licence` and whose files' headers are `header`.

        `dependencies` are (name, kind) pairs on other workspace crates, kind being None for
        a normal one, or (name, kind, requirement) triples, the requirement being
        `=<workspace version>` when left out, `publish` is `[]` for `publish = false`, and `licence_text` is the
        text of the crate's own `LICENSE` file, which it has none of when None.
        """
        header = header or licence
        crate_dir = self.root / "crates" / name
        (crate_dir / "src").mkdir(parents=True)
        manifest = crate_dir / "Cargo.toml"
        manifest.write_text(toml_spdx(header) + f'[package]\nname = "{name}"\n')
        if sources is None:
            sources = {"src/lib.rs": spdx(header)}
        for path, text in sources.items():
            (crate_dir / path).parent.mkdir(parents=True, exist_ok=True)
            (crate_dir / path).write_text(text)
        if licence_text is not None:
            (crate_dir / "LICENSE").write_text(licence_text)
        self.packages.append(
            {
                "name": name,
                "id": f"path+file://{crate_dir}#{name}@{WORKSPACE_VERSION}",
                "version": WORKSPACE_VERSION,
                "license": licence,
                "manifest_path": str(manifest),
                "publish": publish,
                "dependencies": [
                    {
                        "name": dependency[0],
                        "kind": dependency[1],
                        "req": dependency[2] if len(dependency) > 2 else f"={WORKSPACE_VERSION}",
                        "path": str(self.root / "crates" / dependency[0]),
                    }
                    for dependency in dependencies
                ],
            }
        )

    def published(self, name, licence, dependencies=()):
        """A crate that can be published, and ships its licence's text."""
        self.crate(
            name, licence, dependencies=dependencies, licence_text=LICENCE_TEXTS[licence]
        )

    def metadata(self):
        return {
            "packages": self.packages,
            "workspace_members": [p["id"] for p in self.packages],
            "workspace_root": str(self.root),
        }


def spdx(licence):
    # REUSE-IgnoreStart
    return (
        "// SPDX-FileCopyrightText: The Strait contributors\n"
        f"// SPDX-License-Identifier: {licence}\n"
        "\n"
        "fn f() {}\n"
    )
    # REUSE-IgnoreEnd


def toml_spdx(licence):
    # REUSE-IgnoreStart
    return (
        "# SPDX-FileCopyrightText: The Strait contributors\n"
        f"# SPDX-License-Identifier: {licence}\n"
        "\n"
    )
    # REUSE-IgnoreEnd


class CheckLicences(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.ws = Workspace(tmp.name)

    def test_crates_with_their_roles_licence_pass(self):
        self.ws.crate("strait-schema", "Apache-2.0")
        self.ws.crate("strait-engine", "AGPL-3.0-or-later")

        problems = check(
            self.ws.metadata(),
            {"strait-schema": BUILDING_CONNECTORS, "strait-engine": PERFORMING_SYNC},
        )

        self.assertEqual(problems, [])

    def test_a_sync_crate_licensed_apache_fails(self):
        self.ws.crate("strait-engine", "Apache-2.0", header="AGPL-3.0-or-later")

        problems = check(self.ws.metadata(), {"strait-engine": PERFORMING_SYNC})

        self.assertEqual(len(problems), 1)
        self.assertIn("strait-engine", problems[0])
        self.assertIn("AGPL-3.0-or-later", problems[0])

    def test_a_crate_without_a_role_fails(self):
        self.ws.crate("strait-mystery", "Apache-2.0")

        problems = check(self.ws.metadata(), {})

        self.assertEqual(len(problems), 1)
        self.assertIn("strait-mystery", problems[0])
        self.assertIn("no role", problems[0])

    def test_a_crate_without_a_licence_field_fails(self):
        self.ws.crate("strait-sdk", None, header="Apache-2.0")

        problems = check(self.ws.metadata(), {"strait-sdk": BUILDING_CONNECTORS})

        self.assertEqual(len(problems), 1)
        self.assertIn("Apache-2.0", problems[0])

    def test_a_role_given_to_no_workspace_crate_fails(self):
        problems = check(self.ws.metadata(), {"strait-gone": PERFORMING_SYNC})

        self.assertEqual(len(problems), 1)
        self.assertIn("strait-gone", problems[0])

    def test_a_source_file_with_another_licence_than_its_crate_fails(self):
        self.ws.crate(
            "strait-engine",
            "AGPL-3.0-or-later",
            sources={
                "src/lib.rs": spdx("AGPL-3.0-or-later"),
                "src/copied.rs": spdx("Apache-2.0"),
            },
        )

        problems = check(self.ws.metadata(), {"strait-engine": PERFORMING_SYNC})

        self.assertEqual(len(problems), 1)
        self.assertIn("copied.rs", problems[0])
        self.assertIn("AGPL-3.0-or-later", problems[0])

    def test_a_source_file_without_a_licence_header_fails(self):
        self.ws.crate(
            "strait-sdk",
            "Apache-2.0",
            sources={"src/lib.rs": "fn f() {}\n", "tests/it.rs": spdx("Apache-2.0")},
        )

        problems = check(self.ws.metadata(), {"strait-sdk": BUILDING_CONNECTORS})

        self.assertEqual(len(problems), 1)
        self.assertIn("lib.rs", problems[0])

    def test_a_manifest_with_another_licence_than_its_crate_fails(self):
        self.ws.crate("strait-sdk", "Apache-2.0")
        manifest = self.ws.root / "crates" / "strait-sdk" / "Cargo.toml"
        manifest.write_text(toml_spdx("AGPL-3.0-or-later") + "[package]\n")

        problems = check(self.ws.metadata(), {"strait-sdk": BUILDING_CONNECTORS})

        self.assertEqual(len(problems), 1)
        self.assertIn("Cargo.toml", problems[0])

    def test_packages_outside_the_workspace_are_ignored(self):
        metadata = self.ws.metadata()
        metadata["packages"].append(
            {"name": "serde", "id": "registry+serde@1.0.0", "license": "MIT OR Apache-2.0"}
        )

        self.assertEqual(check(metadata, {}), [])


# `cargo install strait` builds the binary from crates.io, so every workspace crate it
# depends on is published there, with its licence's text (CLI-35).
ROLES = {
    "strait": PERFORMING_SYNC,
    "strait-engine": PERFORMING_SYNC,
    "strait-sdk": BUILDING_CONNECTORS,
    "strait-fake-forge": BUILDING_CONNECTORS,
    "xtask": REPOSITORY_TOOLING,
}


class CheckPublishing(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.ws = Workspace(tmp.name)

    def check(self):
        """The problems found, each crate on disk taking its role from `ROLES`."""
        metadata = self.ws.metadata()
        names = {p["name"] for p in metadata["packages"]}
        return check(metadata, {n: r for n, r in ROLES.items() if n in names})

    def test_the_binary_and_its_dependencies_published_with_their_licences_pass(self):
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-engine", None)])
        self.ws.published("strait-engine", "AGPL-3.0-or-later", [("strait-sdk", None)])
        self.ws.published("strait-sdk", "Apache-2.0")

        self.assertEqual(self.check(), [])

    def test_a_dependency_of_the_binary_that_cannot_be_published_fails(self):
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-engine", None)])
        self.ws.crate(
            "strait-engine",
            "AGPL-3.0-or-later",
            publish=[],
            licence_text=LICENCE_TEXTS["AGPL-3.0-or-later"],
        )

        problems = self.check()

        self.assertEqual(len(problems), 1)
        self.assertIn("strait-engine", problems[0])
        self.assertIn("publish", problems[0])

    def test_a_dependency_of_a_dependency_is_one_of_the_binary_too(self):
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-engine", None)])
        self.ws.published("strait-engine", "AGPL-3.0-or-later", [("strait-sdk", None)])
        self.ws.crate("strait-sdk", "Apache-2.0", publish=[])

        problems = self.check()

        self.assertEqual(len(problems), 2)
        self.assertTrue(all("strait-sdk" in p for p in problems))

    def test_an_optional_dependency_of_the_binary_is_published_too(self):
        # Cargo publishes every normal dependency, a feature's included (PROTO-34's
        # `fake-forge`).
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-fake-forge", None)])
        self.ws.crate("strait-fake-forge", "Apache-2.0", publish=[])

        problems = self.check()

        self.assertTrue(any("strait-fake-forge" in p for p in problems))

    def test_a_dev_dependency_of_the_binary_need_not_be_published(self):
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-fake-forge", "dev")])
        self.ws.crate("strait-fake-forge", "Apache-2.0", publish=[])

        self.assertEqual(self.check(), [])

    def test_a_published_crate_without_its_licence_text_fails(self):
        self.ws.crate("strait", "AGPL-3.0-or-later")

        problems = self.check()

        self.assertEqual(len(problems), 1)
        self.assertIn("LICENSE", problems[0])

    def test_a_published_crate_with_another_licence_text_fails(self):
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-sdk", None)])
        self.ws.crate("strait-sdk", "Apache-2.0", licence_text=LICENCE_TEXTS["AGPL-3.0-or-later"])

        problems = self.check()

        self.assertEqual(len(problems), 1)
        self.assertIn("strait-sdk", problems[0])
        self.assertIn("Apache-2.0", problems[0])

    def test_a_dependency_on_another_version_than_the_workspaces_fails(self):
        # A release bumps the workspace version; Cargo can't inherit it in a requirement.
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-engine", None, "=0.0.9")])
        self.ws.published("strait-engine", "AGPL-3.0-or-later")

        problems = self.check()

        self.assertEqual(len(problems), 1)
        self.assertIn("strait-engine", problems[0])
        self.assertIn("=0.1.0", problems[0])

    def test_a_dependency_on_a_range_of_versions_fails(self):
        # `cargo install strait` without `--locked` would take the newest crate in range,
        # not the one released with the binary.
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-engine", None, "^0.1.0")])
        self.ws.published("strait-engine", "AGPL-3.0-or-later")

        problems = self.check()

        self.assertEqual(len(problems), 1)
        self.assertIn("^0.1.0", problems[0])

    def test_a_dev_dependencys_requirement_is_not_published_with_the_binary(self):
        self.ws.published("strait", "AGPL-3.0-or-later", [("strait-engine", "dev", "^0.1.0")])
        self.ws.published("strait-engine", "AGPL-3.0-or-later")

        self.assertEqual(self.check(), [])

    def test_a_crate_the_binary_does_not_depend_on_need_not_be_published(self):
        self.ws.published("strait", "AGPL-3.0-or-later")
        self.ws.crate("xtask", "AGPL-3.0-or-later", publish=[])

        self.assertEqual(self.check(), [])


if __name__ == "__main__":
    unittest.main()
