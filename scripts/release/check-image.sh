#!/usr/bin/env bash
# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

# CLI-A13: the image runs strait, its `git --version` is 2.41 or later, and
# `git lfs version` runs.
#
# Usage: check-image.sh <image>
set -euo pipefail

if [ $# -ne 1 ]; then
    echo "usage: $0 <image>" >&2
    exit 2
fi
image=$1
minimum=2.41

# `git version 2.47.1`, or `git version 2.39.5 (Apple Git-154)`.
git_version=$(docker run --rm --entrypoint git "$image" --version | awk '{ print $3 }')
lowest=$(printf '%s\n%s\n' "$minimum" "$git_version" | sort -V | head -n 1)
if [ "$lowest" != "$minimum" ]; then
    echo "$image: git $git_version, Strait needs $minimum or later" >&2
    exit 1
fi
echo "git $git_version"

docker run --rm --entrypoint git "$image" lfs version
docker run --rm "$image" --version
