# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

import tempfile
import unittest
from pathlib import Path

from check_licences import BUILDING_CONNECTORS, PERFORMING_SYNC, check


class Workspace:
    """A workspace on disk, and the `cargo metadata` that describes it."""

    def __init__(self, root):
        self.root = Path(root)
        self.packages = []

    def crate(self, name, licence, sources=None, header=None):
        """A crate whose licence field is `licence` and whose files' headers are `header`."""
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
        self.packages.append(
            {
                "name": name,
                "id": f"path+file://{crate_dir}#{name}@0.0.0",
                "license": licence,
                "manifest_path": str(manifest),
            }
        )

    def metadata(self):
        return {
            "packages": self.packages,
            "workspace_members": [p["id"] for p in self.packages],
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


if __name__ == "__main__":
    unittest.main()
