# shellcheck shell=bash
# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

# The Forgejo instances of KIT-9, one on SQLite and one on PostgreSQL, as forgejo.toml has them.
# Sourced by run.sh.

FORGEJO=codeberg.org/forgejo/forgejo:17.0.5@sha256:cc87192575a363d76959d00d45a59d6412e965b48f06d43dca326fbbfaa0a8c5
FORGEJO_RUNNER=code.forgejo.org/forgejo/runner:13.3.0@sha256:99467ac759767c1e47088d766dc452d70a64cd737b077e9a374cf97927c2f015
POSTGRES=postgres:18-alpine@sha256:8b91ad9fee480dd9c050dd82285299bd6922db2a7cf19afb00fdb936ec561ce5

# Exactly the scopes the guide lists for an organization, and for a personal namespace (FJ-6).
FORGEJO_SCOPES=write:organization,write:repository,write:issue,read:user
FORGEJO_USER_SCOPES=write:user,write:repository,write:issue

# How many repositories the instance lets the kit's user create (FJ-42), as forgejo.toml says.
FORGEJO_USER_LIMIT=3

forgejo_start() {
    # On the containers' own network alone, with no port of the machine's: it asks for no password.
    start strait-kit-postgresql --env POSTGRES_HOST_AUTH_METHOD=trust --env POSTGRES_USER=forgejo \
        "$POSTGRES"
    forgejo_start_one sqlite 13017 --env FORGEJO__database__DB_TYPE=sqlite3
    # Forgejo tries its database ten times, three seconds apart.
    forgejo_start_one postgresql 13018 --env FORGEJO__database__DB_TYPE=postgres \
        --env FORGEJO__database__HOST=strait-kit-postgresql:5432 \
        --env FORGEJO__database__NAME=forgejo --env FORGEJO__database__USER=forgejo
}

# On the same port inside, so that the address it writes in links is its own there too.
forgejo_start_one() {
    local database=$1 port=$2
    shift 2
    start "strait-kit-forgejo-$database" --publish "127.0.0.1:$port:$port" \
        --env "FORGEJO__server__HTTP_PORT=$port" \
        --env "FORGEJO__server__ROOT_URL=http://localhost:$port/" \
        --env FORGEJO__server__LFS_START_SERVER=true --env FORGEJO__actions__ENABLED=true \
        --env FORGEJO__service__DISABLE_REGISTRATION=true \
        --env FORGEJO__security__INSTALL_LOCK=true "$@" "$FORGEJO"
}

forgejo_set_up() {
    forgejo_set_up_one sqlite 13017 KIT_FORGEJO_SQLITE
    forgejo_set_up_one postgresql 13018 KIT_FORGEJO_POSTGRESQL
}

forgejo_set_up_one() {
    local name=strait-kit-forgejo-$1 url=http://localhost:$2 variable=$3
    local admin made user namespace
    await "$name" "$url/api/v1/version" 120

    # The site's administrator, the dedicated user who owns the kit's organizations, the user
    # whose namespace is a personal destination, and another account.
    forgejo_user "$name" kit-admin --admin
    for user in kit-bot kit-user elsewhere; do forgejo_user "$name" "$user"; done
    admin=$(forgejo_token "$name" kit-admin all)
    mask "$admin"
    admin="Authorization: token $admin"
    url=$url/api/v1

    # First, so that its id is 1, as forgejo.toml says (KIT-10).
    made=$(ask "$admin" POST "$url/admin/users/elsewhere/repos" \
        '{"name": "hidden", "private": true, "auto_init": true}')
    [ "$(jq .id <<< "$made")" = 1 ] || fail "$name: the unreadable repository isn't the first one"

    for namespace in kit kit-second kit-scratch; do
        ask "$admin" POST "$url/admin/users/kit-bot/orgs" \
            "{\"username\": \"$namespace\", \"visibility\": \"public\"}" >/dev/null
    done
    ask "$admin" PATCH "$url/admin/users/kit-user" \
        "{\"login_name\": \"kit-user\", \"source_id\": 0, \"max_repo_creation\": $FORGEJO_USER_LIMIT}" \
        >/dev/null
    made=$(ask "$admin" POST "$url/admin/actions/runners" '{"name": "kit"}')
    forgejo_runner "$1" "http://$name:$2/" "$made"

    token "${variable}_TOKEN" "$(forgejo_token "$name" kit-bot "$FORGEJO_SCOPES")"
    token "${variable}_USER_TOKEN" "$(forgejo_token "$name" kit-user "$FORGEJO_USER_SCOPES")"
    say "$name is set up"
}

forgejo_user() {
    local name=$1 user=$2
    shift 2
    docker exec --user git "$name" forgejo admin user create --username "$user" \
        --email "$user@example.invalid" --random-password --must-change-password=false "$@" \
        >/dev/null
}

forgejo_token() {
    docker exec --user git "$1" forgejo admin user generate-access-token --username "$2" \
        --token-name kit --scopes "$3" --raw
}

# A runner for the label the kit's workflow names, which runs a job in its own container (KIT-9).
# `$3` is what Forgejo answered when it was registered. Its token goes in through the
# environment, never on a command line.
forgejo_runner() {
    local database=$1 url=$2 made=$3
    RUNNER_TOKEN=$(jq --raw-output .token <<< "$made")
    mask "$RUNNER_TOKEN"
    export RUNNER_TOKEN
    start "strait-kit-forgejo-runner-$database" --env RUNNER_TOKEN --entrypoint sh \
        "$FORGEJO_RUNNER" -c 'printf %s "$RUNNER_TOKEN" > /tmp/token
            exec forgejo-runner daemon --url "$0" --uuid "$1" --token-url file:/tmp/token \
                --label docker:host' "$url" "$(jq --raw-output .uuid <<< "$made")"
    unset RUNNER_TOKEN
}
