# shellcheck shell=bash
# SPDX-FileCopyrightText: The Strait contributors
# SPDX-License-Identifier: AGPL-3.0-or-later

# The GitLab EE of KIT-8, with no licence, as gitlab.toml has it. Sourced by run.sh.

GITLAB=gitlab/gitlab-ee:19.6.4-ee.0@sha256:b36a62dc961146518027cf09aec0c47767c373a649bdf577a94557b831cf263e

# What the kit asks nothing of is off, to fit in some 5 GB of memory. One Puma worker, not
# none: GitLab 19.6.4 doesn't start in Puma's single mode ("Can't reinstall subscriptions").
GITLAB_CONFIG="
external_url 'http://localhost:13019'
puma['worker_processes'] = 1
sidekiq['concurrency'] = 10
postgresql['shared_buffers'] = '256MB'
prometheus_monitoring['enable'] = false
gitlab_kas['enable'] = false
registry['enable'] = false
gitlab_pages['enable'] = false
gitlab_rails['usage_ping_enabled'] = false
"

gitlab_start() {
    # On the same port inside, so that the address it writes in links is its own there too.
    start strait-kit-gitlab --publish 127.0.0.1:13019:13019 --shm-size 256m \
        --env "GITLAB_OMNIBUS_CONFIG=$GITLAB_CONFIG" "$GITLAB"
}

gitlab_set_up() {
    local url=http://localhost:13019 admin made user kit namespace role
    await strait-kit-gitlab "$url/users/sign_in" 900
    url=$url/api/v4

    # GitLab makes an administrator's first token this way alone. It takes a minute.
    say "making the administrator's token"
    admin=$(docker exec strait-kit-gitlab gitlab-rails runner "
        token = User.find_by_username('root').personal_access_tokens.create!(
            name: 'kit', scopes: ['api'], expires_at: 2.days.from_now)
        print token.token")
    [ -n "$admin" ] || fail "strait-kit-gitlab: no administrator's token was made"
    mask "$admin"
    admin="PRIVATE-TOKEN: $admin"

    # First, so that its id is 1, as gitlab.toml says (KIT-10).
    user=$(ask "$admin" POST "$url/users" '{"username": "elsewhere", "name": "elsewhere",
        "email": "elsewhere@example.invalid", "force_random_password": true,
        "skip_confirmation": true}')
    made=$(ask "$admin" POST "$url/projects/user/$(jq .id <<< "$user")" \
        '{"name": "hidden", "visibility": "private", "initialize_with_readme": true}')
    [ "$(jq .id <<< "$made")" = 1 ] || fail "strait-kit-gitlab: the unreadable project isn't the first one"

    # A group's token is a member of that group alone, and GitLab lets it join no other: the
    # two others are shared with the group, each role as it is there.
    made=$(gitlab_group "$admin" "$url" kit)
    kit=$(jq .id <<< "$made")
    for namespace in kit-second kit-scratch; do
        made=$(gitlab_group "$admin" "$url" "$namespace")
        ask "$admin" POST "$url/groups/$(jq .id <<< "$made")/share" \
            "{\"group_id\": $kit, \"group_access\": 50}" >/dev/null
    done
    for role in OWNER=50 MAINTAINER=40 DEVELOPER=30; do
        made=$(ask "$admin" POST "$url/groups/$kit/access_tokens" "{\"name\": \"kit-${role%=*}\",
            \"scopes\": [\"api\"], \"access_level\": ${role#*=},
            \"expires_at\": \"$(jq --null-input --raw-output 'now + 172800 | strftime("%Y-%m-%d")')\"}")
        token "KIT_GITLAB_${role%=*}_TOKEN" "$(jq --raw-output .token <<< "$made")"
    done
    say "strait-kit-gitlab is set up"
}

gitlab_group() {
    ask "$1" POST "$2/groups" "{\"name\": \"$3\", \"path\": \"$3\", \"visibility\": \"public\"}"
}
