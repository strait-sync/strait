#!/usr/bin/env bash
# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

# Publishes the workspace's crates to crates.io, in the order `cargo publish --workspace`
# gives them. A crate whose version crates.io already holds is left out, so a run that
# stopped part way can be run again.
#
# crates.io takes five new crates at once from an account, then one every ten minutes,
# and the first release publishes six: a publish refused for that (`429`) is retried
# after the wait. Run from the repository's root, with CARGO_REGISTRY_TOKEN set.
#
# Usage: publish-crates.sh
set -euo pipefail

if [ $# -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

# Whether crates.io's index holds <crate> at <version>.
published() {
    local crate=$1 version=$2 path status
    case ${#crate} in
        1 | 2) path=${#crate}/$crate ;;
        3) path=3/${crate:0:1}/$crate ;;
        *) path=${crate:0:2}/${crate:2:2}/$crate ;;
    esac
    status=$(curl --silent --show-error --location --output "$work/index" \
        --write-out '%{http_code}' "https://index.crates.io/$path")
    case $status in
        200) jq --exit-status --arg version "$version" \
            'select(.vers == $version)' "$work/index" > /dev/null ;;
        404) return 1 ;;
        *)
            echo "::error::the crates.io index answered $status for $crate" >&2
            exit 1
            ;;
    esac
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# Each publishable crate of the workspace, with its version: the repository's own tooling has
# `publish = false`.
crates=$(cargo metadata --format-version 1 --no-deps --locked \
    | jq -r '.packages[] | select(.publish != []) | "\(.name) \(.version)"')

for attempt in 1 2 3; do
    exclude=()
    left=0
    while read -r crate version; do
        if published "$crate" "$version"; then
            echo "$crate $version is on crates.io already"
            exclude+=(--exclude "$crate")
        else
            left=$((left + 1))
        fi
    done <<< "$crates"
    if [ "$left" -eq 0 ]; then
        echo "every crate is on crates.io"
        exit 0
    fi
    if cargo publish --workspace --locked "${exclude[@]}" 2>&1 | tee "$work/publish.log"; then
        exit 0
    fi
    if ! grep -q "status 429" "$work/publish.log" || [ "$attempt" -eq 3 ]; then
        exit 1
    fi
    echo "crates.io's limit on new crates: trying again in eleven minutes"
    sleep 660
done
