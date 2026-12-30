#!/usr/bin/env bash
# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

# Runs the live kit on the self-managed forges (KIT-8 to KIT-12). Starts each as containers of
# this machine's Docker, sets it up, runs the kit on it, and removes the containers however the
# run ended. The same on a developer's machine and in CI (`.github/workflows/kit.yml`).
#
# Usage: run.sh [forgejo | gitlab]... [-- <option of `strait-kit-live run`>...]
#
# Both forges where none is named. Needs docker, curl, jq, git, flock and cargo, and the ports
# 13017 to 13019 of the loopback interface. One run at a time on a machine: a run first removes
# the containers left by one that was stopped midway.
#
# Every token is made during the run and ends with the containers. The kit's are in the environment
# of its process alone, and the Actions runner's in its own container: none is printed, or written
# to a file of this machine's.
set -euo pipefail
umask 077

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
root=$(cd "$here/../../.." && pwd)

# On every container and network a run makes, and nothing else.
LABEL=org.strait-sync.kit-forges

usage() {
    echo "usage: $0 [forgejo | gitlab]... [-- <option of \`strait-kit-live run\`>...]" >&2
    exit 2
}

say() { echo "kit-forges: $*"; }

fail() {
    echo "kit-forges: $*" >&2
    exit 1
}

# Has GitHub's logs show a value as `***`, whatever prints it.
mask() {
    if [ "${GITHUB_ACTIONS:-}" = true ]; then echo "::add-mask::$1"; fi
}

# Exports the token `$2` to the kit as the variable `$1`, which the instances file names.
token() {
    [ -n "$2" ] || fail "no token was made for $1"
    mask "$2"
    export "$1=$2"
}

remove() {
    local held
    held=$(docker ps --all --quiet --filter "label=$LABEL")
    # shellcheck disable=SC2086 # one word an id
    [ -z "$held" ] || docker rm --force --volumes $held >/dev/null
    held=$(docker network ls --quiet --filter "label=$LABEL")
    # shellcheck disable=SC2086
    [ -z "$held" ] || docker network rm $held >/dev/null
}

# Starts the container `$1`, whose name the others reach it by.
start() {
    local name=$1
    shift
    docker run --detach --name "$name" --label "$LABEL" --network strait-kit "$@" >/dev/null
}

# Waits until the container `$1` answers `$2` a 2xx, for `$3` seconds at most.
await() {
    local name=$1 url=$2 until=$((SECONDS + $3))
    until curl --silent --fail --max-time 10 --output /dev/null "$url"; do
        if [ "$(docker inspect --format '{{.State.Running}}' "$name")" != true ]; then
            docker logs --tail 40 "$name" >&2
            fail "$name stopped before it answered"
        elif [ $SECONDS -ge $until ]; then
            docker logs --tail 40 "$name" >&2
            fail "$name doesn't answer after $3 seconds"
        fi
        sleep 1
    done
    say "$name answers, $SECONDS seconds into the run"
}

# Asks a forge's API as its administrator, and prints the answer: the header that says who, the
# method, the URL and the body, if any. The header isn't on curl's command line, where another
# user of the machine could read it.
ask() {
    local header=$1 method=$2 url=$3 body=${4:-}
    curl --silent --show-error --fail-with-body --max-time 60 --request "$method" \
        --header @<(printf '%s\n' "$header") --header 'Content-Type: application/json' \
        ${body:+--data "$body"} "$url" || fail "$method $url was refused"
}

# shellcheck source-path=SCRIPTDIR
. "$here/forgejo.sh"
# shellcheck source-path=SCRIPTDIR
. "$here/gitlab.sh"

forges=()
while [ $# -gt 0 ]; do
    case $1 in
        forgejo | gitlab) forges+=("$1") ;;
        --)
            shift
            break
            ;;
        *) usage ;;
    esac
    shift
done
[ ${#forges[@]} -gt 0 ] || forges=(forgejo gitlab)

for needed in docker curl jq git flock cargo; do
    command -v "$needed" >/dev/null || fail "needs $needed"
done

# Held until the run ends, by the kit it started too. One path for the whole machine, as the
# containers are, whatever the checkout, the session and the user. Opened to be read, which any
# user may.
lock=/tmp/strait-kit-forges.lock
[ -e "$lock" ] || (umask 022 && : > "$lock")
exec 9< "$lock"
flock --nonblock 9 || fail "another run is under way on this machine"

# Built before anything is started, and before any token is at hand.
(cd "$root" && cargo build --locked -p strait -p strait-kit-live)

work=$(mktemp -d)
trap 'remove; rm -rf "$work"' EXIT
trap 'exit 130' INT TERM
remove
docker network create --label "$LABEL" strait-kit >/dev/null

# Together: GitLab takes minutes to come up.
for forge in "${forges[@]}"; do "${forge}_start"; done
for forge in "${forges[@]}"; do
    "${forge}_set_up"
    cat "$here/$forge.toml" >> "$work/instances.toml"
done

"$root/target/debug/strait-kit-live" run --instances "$work/instances.toml" "$@"
