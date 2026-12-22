#!/usr/bin/env bash
# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

# A release archive: <out>/<name>.tar.gz, holding <name>/strait with the licence and the
# notice, which go with every copy of the binary, and the README. Run from the repository's root.
#
# Usage: archive.sh <binary> <name> <out>
set -euo pipefail

if [ $# -ne 3 ]; then
    echo "usage: $0 <binary> <name> <out>" >&2
    exit 2
fi
binary=$1
name=$2
out=$3

staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT
mkdir "$staging/$name"
cp "$binary" "$staging/$name/strait"
cp LICENSE NOTICE README.md "$staging/$name/"
mkdir -p "$out"
tar -czf "$out/$name.tar.gz" -C "$staging" "$name"
echo "$out/$name.tar.gz"
