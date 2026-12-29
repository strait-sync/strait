# Running Strait

`strait run` is the daemon: it keeps running, and every cycle, 5 minutes by default, it sweeps every source, reads what changed and brings every replica up to date. A SIGINT or a SIGTERM stops it once the write under way has landed; a second one stops it at once. `strait run --once` does one cycle and exits, for a timer or cron to run again.

Only one Strait at a time uses a data directory: a second one exits at once and writes nothing, so a `--once` run that overruns its interval can't overlap the next. The configuration file is read when Strait starts: after editing it, run [`strait config check`](configuration.md#checking-the-file), which the running daemon doesn't hinder, then restart the daemon.

## The cycle

Each cycle starts with a sweep of every sync: a few requests that list every repository of each source and say which changed since the last one. Strait first makes private any replica whose source went private ([Visibility](replicas.md#visibility)), then reads what changed, for every sync, and only then writes the rest to the replicas, so one sync's writes never hold another's reads. When a destination fails to make a replica private, such as with a `503`, the replica stays public for now: Strait writes nothing else to it and tries again on the next cycle.

**Reading never stretches a cycle.** Strait starts a read only before the cycle's end, and only if the forge's rate limits have room for it past what they keep for the sweeps to come. When more changes than that, what doesn't fit waits for the next cycle, oldest change first, and the next sweep still starts on time: a change made meanwhile to an issue that waits is read with it, once. A first sync of a large namespace takes many cycles this way. A few things still run past the cycle's end, and the next cycle then starts at once:

- a read under way, which finishes;
- a read larger than a cycle's share, such as the first read of a repository with thousands of issues, which starts once the rate limit holds nothing but the sweeps;
- a write under way, for up to a tenth of a cycle more;
- reading and writing, for up to a fifth of a cycle more, when the sweeps alone took the whole cycle.

**Each destination has a queue of its own.** Strait writes to all of them side by side, each as fast as its forge's rate limits allow, so a slow destination holds back neither the others nor the reading of the source. At the cycle's end a queue stops between two writes, and it sends nothing its rate limit would hold past that end; the next cycle's writing starts with the repository this one left. A write that takes longer still, such as the first push of a large repository, goes on beside the next cycles, which until it lands write nothing else to its destination, except to make a replica private. Destinations that name the same organization, user or group, in one sync or several, share one queue.

**A destination that can't be reached** gets nothing that cycle, nor does one that takes the daemon more than a fifth of a cycle, and more than 30 seconds, to check at its start: the run counts a failure and names it, and the sync goes on with its other destinations. Once it answers again, Strait brings it up to date from what its data directory says it misses, reading from the source what it needs, once for every destination that needs it. Strait gives up on a request after 30 seconds without a connection or 2 minutes of silence, and on a Git command after 5 minutes of silence.

A sync whose source asked Strait to wait past the cycle's end, after errors or with a `Retry-After`, sits the cycle out, so it holds no other sync back. A destination that asked the same sits out alone. Each cycle's `sweep done` line says how much waits (`backlog`) and for how long (`backlog_age`), and within what time a deleted issue is found at the latest (`deletion_bound`).

`cycle` in the [configuration](configuration.md#top-level) sets the length, never below `"1m"`. Some work runs at a cadence of its own rather than every cycle: labels, milestones and releases past a repository's first 100 are listed every `collection_listing_interval`, an hour by default, and each repository's branches and tags are listed once a day even when GitHub says nothing was pushed. The accounts your replicas name are checked for [a new login or a deletion](replicas.md#when-an-account-is-renamed-or-deleted) every 15 minutes. A repository's issues are listed every 23 hours, without their content, which finds [a deletion the cycles missed](replicas.md#when-an-issue-is-deleted-or-transferred). Strait keeps when each is next due in its data directory, so `--once` runs honour them too.

**`--once` carries no latency guarantee.** Each run works through everything its sweep found, waiting on the rate limits as long as that takes, then exits. A change on GitHub reaches the replicas on the first run after it, or, for a change the sweep doesn't show, on the first run once its cadence is due: an edit to a label, milestone or release past a repository's first 100 waits for the collection listing, a ref changed without GitHub noting a push for the daily listing of branches and tags, and an issue deleted without GitHub's count showing it for the daily listing of issues. How late a change lands depends on your schedule and on how long a run takes. A first run on a large namespace can take hours.

Don't run Strait from GitHub Actions: a whole-namespace sync on GitHub-hosted runners is doubtful under GitHub's terms for Actions.

## The OCI image

In the image, the configuration file is `/etc/strait/strait.toml` and the data directory `/var/lib/strait`. Strait runs as user `strait` (uid 10001), which must be able to read the file and the secrets. The image's default command is `strait run`, the daemon.

Run it with a restart policy, and time to stop:

```sh
docker run --detach --name strait --restart unless-stopped --stop-timeout 120 \
  --volume /srv/strait/strait.toml:/etc/strait/strait.toml:ro \
  --volume /srv/strait/secrets:/run/secrets:ro \
  --volume strait-data:/var/lib/strait \
  ghcr.io/strait-sync/strait:latest
docker logs --follow strait
```

with credentials such as:

```toml
[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/run/secrets/github-acme"
```

`docker stop strait` stops it once the write under way has landed, and `docker restart strait` makes it read an edited configuration. Docker kills a container that hasn't stopped by the stop timeout, 10 seconds unless set: a write waiting on a destination's rate limit can take longer. One killed mid-way is [picked up](#when-strait-is-interrupted) by the next start. Other commands run in a container of their own on the same volumes, with the daemon stopped, except for `config check`: `docker run --rm --volumes-from strait ghcr.io/strait-sync/strait:latest <command>`.

To run it on a schedule instead, create the container with no restart policy, which would start each finished run again at once, and the command `run --once` after the image name:

```sh
docker create --name strait \
  --volume /srv/strait/strait.toml:/etc/strait/strait.toml:ro \
  --volume /srv/strait/secrets:/run/secrets:ro \
  --volume strait-data:/var/lib/strait \
  ghcr.io/strait-sync/strait:latest run --once
```

and start it from cron on the host, every 15 minutes here:

```cron
*/15 * * * * docker start --attach strait >> /var/log/strait.log 2>&1
```

## A systemd unit

An example service for a binary installed as `/usr/local/bin/strait`, running the daemon as a system user of its own:

```sh
sudo useradd --system --home-dir /var/lib/strait --shell /usr/sbin/nologin strait
```

`/etc/systemd/system/strait.service`:

```ini
[Unit]
Description=Strait, continuous synchronization between Git forges
Documentation=https://github.com/strait-sync/strait/blob/main/docs/guide/src/running.md
Wants=network-online.target
After=network-online.target

[Service]
User=strait
Group=strait
ExecStart=/usr/local/bin/strait run --config /etc/strait/strait.toml --data-dir /var/lib/strait
Restart=on-failure
RestartSec=1min
# A stop waits for the write under way; past this, systemd kills it.
TimeoutStopSec=120

# The data directory, created and owned by the service's user.
StateDirectory=strait
StateDirectoryMode=0700

# Each secret, readable by the service alone, at /run/credentials/strait.service/<name>:
# the configuration's token_file points there.
LoadCredential=github-acme:/etc/strait/secrets/github-acme
LoadCredential=forgejo:/etc/strait/secrets/forgejo

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
RestrictNamespaces=yes
LockPersonality=yes
SystemCallArchitectures=native

[Install]
WantedBy=multi-user.target
```

with credentials such as:

```toml
[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/run/credentials/strait.service/github-acme"
```

Then:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now strait
journalctl --unit strait --follow
```

`sudo systemctl restart strait` makes it read an edited configuration. Commands other than `run` take the same paths, with the daemon stopped, except for `config check`: `sudo -u strait strait --config /etc/strait/strait.toml --data-dir /var/lib/strait <command>`.

### On a timer instead

Each `--once` run is a start, so each one also [checks Strait's permissions](replicas.md#who-may-do-what) on every replica, one request per replica, where the daemon does so daily: for many replicas, prefer the daemon.

To run `--once` on a timer, give the service `Type=oneshot`, which has no start timeout, so a long first run isn't cut short, run `strait run --once`, and drop `Restart=`, `RestartSec=` and the `[Install]` section. Then add `/etc/systemd/system/strait.timer`, which starts it 15 minutes after its last run ended:

```ini
[Unit]
Description=Run Strait every 15 minutes

[Timer]
OnBootSec=2min
OnUnitInactiveSec=15min

[Install]
WantedBy=timers.target
```

and enable the timer rather than the service. If the daemon runs already, stop and disable it first, since a timer doesn't start a service that is still running:

```sh
sudo systemctl disable --now strait
sudo systemctl daemon-reload
sudo systemctl enable --now strait.timer
```

## When a forge is down

A forge that doesn't answer, or answers with an error of its own (`5xx`), makes Strait wait before it asks it anything again: up to 30 seconds at first, then up to twice as long after each failure, and never over half an hour ([`backoff`](configuration.md#instances)). Every replica on it waits, and everything elsewhere goes on. Nothing is lost: once the forge answers, each replica gets what it missed.

One error is looked at more closely, a `500` in answer to something Strait was writing: a forge also gives it for one object it can't take. Strait asks it one more thing at once. If it answers, only that object is [set aside](replicas.md#what-forgejo-refuses) or, for a new repository, [not provisioned](replicas.md#repositories-forgejo-cant-host), and Strait doesn't wait. If the destination fails so on five different writes in a row, Strait takes it for down and waits: the first four stay set aside.

## When Strait is interrupted

A killed process, a power cut, or a request the destination never answers or answers with an error of its own (`5xx`) can leave a write that landed without Strait knowing. Strait notes each write before it sends it, and the next run or cycle asks the destination what became of it before going on:

- **Something it was creating,** such as an issue, a comment or a release, isn't created twice: Strait looks for it among what its account created since, by its origin marker, and by its fields for a label or a milestone, which carry none. While the destination can't answer, it isn't created again, and the issues or the comments that come after it wait too.
- **Something it was updating** is read first. A copy that holds neither its old text nor its new one is written again, and what it held goes to the sync log as a correction marked "after a crash": it can be Strait's own unfinished write, or someone's edit.
- **A file it was uploading,** an attachment or a release asset, is looked for by its name and size where it was to go, and uploaded again when it isn't there whole. GitLab doesn't say how to link to a file that is already there, so Strait deletes the one left there and uploads it again, unless it is a release asset that its release already links to.
- **A branch or a tag it was pushing** is compared with what was being pushed.
- **A repository it was creating** is recognised in an organization or a GitLab group as long as it is empty. In a personal namespace you may have created it yourself, so Strait never takes it: the repository isn't provisioned, `path_taken`, and the log line says so. If it is empty and isn't yours, delete it, and the next cycle creates the replica.

Three things can stay behind, for you to delete:

- a file uploaded just before the interruption, when the source has removed it by the next run;
- on GitLab before 17.2, a file uploaded just before the interruption, which Strait can't find there: it uploads it again;
- a second copy, when a destination takes a request after Strait gave up on it and looked. Strait keeps one of the two up to date.

## Logs and exit codes

Strait logs to standard error: one line per event, a `cycle done` line at the end of each of the daemon's cycles and a `run done` line at the end of a `--once` run, each with what it did. On a SIGINT or a SIGTERM the daemon logs `daemon stopping`, lets the write under way land, logs `daemon stopped` and exits; a second signal stops it at once, and the next start [resumes what it was writing](#when-strait-is-interrupted). `RUST_LOG=debug` shows more, each pass's estimated and actual cost among it; `RUST_LOG=warn` less. A log never holds a token.

| Exit code | Meaning |
| --- | --- |
| `0` | The run went through, `strait config check` found no problem, or the daemon was stopped by a SIGINT or a SIGTERM. |
| `1` | Something failed: the configuration, a credential, a forge, a write tried again on the next run (`N failures during the run`), or a `failed escape`: GitLab [ran a line of a copy's text as a command](replicas.md#when-gitlab-runs-a-command), which Strait writes so that it can't, and the repository is halted. The log says what. An object the destination [refuses](replicas.md#what-forgejo-refuses) isn't a failure: it is counted in `rejected`, and a branch or tag in `refs_refused`. The daemon goes on through a sync's failures, counting them in its `cycle done` line, and exits `1` only when it can't go on, such as when its data directory fails, or when a credential [is another account now](credentials.md#when-a-credential-becomes-another-accounts) and waits for `strait credential accept`. `strait config check` found a problem. |
| `3` | A usage error: an unknown flag or command, a malformed argument, or a command on something it can't act on, such as a repository name two repositories share. |

For monitoring, alert on the daemon exiting, and on `cycle done` lines that stop coming or count failures; with `--once`, on a run that exits non-zero and on runs that stop happening: with systemd, `systemctl status strait.timer` shows the last and next run. A repository that [halts](replicas.md#visibility) because its replica can't be made private doesn't fail the run: alert on a `halted` count above zero in those lines too, and on an `orphaned` one, which waits for your [decision](#deciding-on-a-replica). The count covers only the repositories that halted in that cycle, so the next line says zero while the replica is still halted: keep the alert until you have made the replica private, or looked at [what a command did](replicas.md#when-gitlab-runs-a-command). The sync log's `halted` entry says which replica it is. A count of `rejected` or `refs_refused` above zero is worth a look too: it covers what the destinations refused in that cycle, so a later line can say zero while an object, a branch or a tag is still refused.

## Deciding on a replica

Two kinds of replica wait for you: an [orphaned](replicas.md#when-the-source-repository-goes) one, whose source repository was deleted or transferred out, and one made private as its repository [left the selection](replicas.md#leaving-the-selection). For each, keep it or delete it:

```sh
strait replica keep acme/api --destination forgejo      # keep it as it is
strait replica delete acme/api --destination forgejo    # delete it on Forgejo
```

The repository is its last GitHub full name, or `id:<n>` for its GitHub id, which tells apart a repository and an orphaned one of the same name. The destination is its key under `[syncs.<name>.destinations]`, or `<sync>.<key>` when two syncs have a destination of that key.

- **`keep`** stops the replica and leaves it as it is: Strait writes nothing more to it, and doesn't make it public again. For an orphaned replica, it prints the visibility its source last had, for you to restore by hand. If its repository comes back into the selection, the replica resumes.
- **`delete`** prints the replica it will delete, with its address and the issues Strait copied there, and asks first; `--yes` skips the question, and without a terminal and without `--yes` it deletes nothing and exits `1`. It deletes the repository on Forgejo, with its issues, comments, releases, branches and tags, and forgets what Strait knew about it: a repository with that id coming back later is a new one. Forgejo lets only an Owner of the organization delete a repository there ([Credentials](credentials.md#a-forgejo-organization)): otherwise Forgejo refuses, the command exits `1`, and Strait keeps the replica and what it knows of it.

A command on a replica that waits for no decision is refused with what state the replica is in, and exits `3`: one Strait is replicating, and one you kept, which waits for nothing more.

## After fixing a refusal

Strait doesn't send again every cycle what a destination refused, since it would be refused the same way:

- **A right its account lacks,** above all a token's scope ([Credentials](credentials.md#a-forgejo-organization)): Strait stops writing what was refused where it applies, such as the whole organization for a scope.
- **An object or a branch** the destination refuses for itself: Strait [sets it aside](replicas.md#what-forgejo-refuses) until something changes.

Once you have fixed the cause, such as a scope or a branch protection, tell it:

```sh
strait retry                               # everything refused
strait retry --destination forgejo         # what was refused on one destination
strait retry acme/api                      # what was refused on that repository's replicas
strait retry --object github:issue:4242    # one rejected object
```

It prints what it found, with why each right or object was refused, and the next run or cycle tries it again. An object is named by its origin, as `strait retry` prints it: the GitHub instance's id in the configuration, the object's kind and its id on GitHub, which isn't its number. An [attachment](replicas.md#attachments)'s id is what follows `user-attachments/assets/` in its URL, or, for a file that isn't an image or a video, the whole path of its URL: `github:attachment:/user-attachments/files/5002/report.pdf`. Where Forgejo refused to delete one, its name ends in the issue or comment that held it, such as `@comment:9001`. It reads nothing on the forges by itself, and lifts a right only when it lies wholly within what you name: a token's scope is refused for the organization, so `strait retry acme/api` doesn't lift it, and what holds for a whole Forgejo instance only a bare `strait retry` lifts. What Strait's own checks find, such as a replica it lacks Admin on, isn't lifted: [the next check](replicas.md#who-may-do-what) that finds it otherwise is.

## Removing a commit from the replicas

When a commit must go, such as one that leaked a secret, remove it from GitHub first: Strait copies what the source holds. Strait still holds it in places of its own: as a kept tip on each replica (`refs/strait/overwritten/` and `refs/strait/rewritten/`) and in its cache. `strait refs purge` deletes those:

```sh
strait refs purge acme/api --commit 1a2b3c4    # every ref of Strait's pointing at that commit
strait refs purge acme/api --ref main          # every kept tip of one branch
```

The repository is its GitHub full name, or `id:<n>` for its GitHub id. The command prints exactly what it will delete and asks first; `--yes` skips the question, and without a terminal and without `--yes` it deletes nothing. It never touches `refs/strait/replica`, Strait's marker on each replica.

A purge deletes refs, not the objects, nor Git LFS objects: Strait's [cache](configuration.md#top-level) keeps a commit's LFS objects under `<instance>/<id>.git/lfs/objects/`, and Forgejo keeps them on its LFS server, where an Admin of the replica deletes them in the repository's *Settings → LFS*. Forgejo keeps unreachable objects until its own garbage collection runs. On your own Forgejo, a site administrator can run it at once from *Site administration → Dashboard*, with its garbage-collection operation on repositories. On a forge you don't run, ask its administrators, and follow its procedure for removing sensitive data.

## A connector on its own

`strait connector serve github`, `forgejo` or `gitlab` runs one of Strait's connectors over its standard input and output, in the connector protocol: JSON-RPC 2.0, one message to a line. It is for working on the protocol, and `strait run` needs none of it.

The process reads no configuration and no token, and sends nothing to a forge: each request it needs, it asks whoever started it to send. It ends with `0` once its input closes, and with `1` on a line that isn't a message. Only messages go to standard output; the log goes to standard error.
