# Spec checks

Checks for the milestone spec in `docs/spec/` and the ADRs it cites. Each script prints its findings, then its count of problems, and exits non-zero when it found any.

| Script | What it checks |
| --- | --- |
| `lint.py` | Every requirement or acceptance id cited in `docs/spec/` (`ENG-12`, `GL-A5`, `KIT-C3`, and so on) is defined somewhere in the spec, and no `…` or `TODO` is left outside code. |
| `coverage.py` | In each component file, every requirement id is cited by an acceptance criterion of that file, or marked "proven by the kit". Give a file and its id prefix (`coverage.py docs/spec/engine.md ENG`) to check one file. |
| `kitcheck.py` | Every requirement marked "proven by the kit" names a case in `conformance-kit.md`, and that case cites the requirement. |
| `check_anchors.py` | Every relative link in `docs/spec/` and `docs/adr/` points to a file that exists, and its `#anchor` to a heading in it, using GitHub's heading slugs. A `(…)` placeholder in an example and links inside inline code are skipped. Give files to check only those. |

Run them all from the repository root:

```sh
for c in lint coverage kitcheck check_anchors; do python3 scripts/spec-check/$c.py || exit 1; done
```

They need Python 3 and nothing else.
