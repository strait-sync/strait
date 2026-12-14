# Running on a schedule

In the preview, `strait run --once` sweeps every source once, brings every replica up to date, and exits: a timer or cron runs it again. `strait run` without `--once` is the daemon, which isn't built yet: it says so and exits.

A run started while another still holds the data directory exits at once and writes nothing, so a run that overruns its interval can't overlap the next. Each run reads the configuration file afresh.

**`--once` carries no latency guarantee.** A change on GitHub reaches the replicas on the first run after it, so how late it lands depends on your schedule and on how long a run takes. A first run on a large namespace can take hours, paced under the forges' rate limits. Don't run Strait from GitHub Actions: a whole-namespace sync on GitHub-hosted runners is doubtful under GitHub's terms for Actions.

## The OCI image

In the image, the configuration file is `/etc/strait/strait.toml` and the data directory `/var/lib/strait`. Strait runs as user `strait` (uid 10001), which must be able to read the file and the secrets. The image's default command is `strait run --once`.

Create the container once, and run it a first time:

```sh
docker create --name strait \
  --volume /srv/strait/strait.toml:/etc/strait/strait.toml:ro \
  --volume /srv/strait/secrets:/run/secrets:ro \
  --volume strait-data:/var/lib/strait \
  ghcr.io/strait-sync/strait:latest
docker start --attach strait
```

with credentials such as:

```toml
[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/run/secrets/github-acme"
```

Then rerun it on a schedule from the host, with cron every 15 minutes:

```cron
*/15 * * * * docker start --attach strait >> /var/log/strait.log 2>&1
```

or with a systemd timer as below, its service running `docker start --attach strait`. Other commands run in a container of their own on the same volumes: `docker run --rm --volumes-from strait ghcr.io/strait-sync/strait:latest <command>`.

## A systemd unit and its timer

An example service for a binary installed as `/usr/local/bin/strait`, running as a system user of its own, and a timer that starts it 15 minutes after its last run ended:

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
Type=oneshot
User=strait
Group=strait
# A oneshot has no start timeout, so a long first sweep isn't cut short.
ExecStart=/usr/local/bin/strait run --once --config /etc/strait/strait.toml --data-dir /var/lib/strait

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
```

`/etc/systemd/system/strait.timer`:

```ini
[Unit]
Description=Run Strait every 15 minutes

[Timer]
OnBootSec=2min
OnUnitInactiveSec=15min

[Install]
WantedBy=timers.target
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
sudo systemctl enable --now strait.timer
sudo systemctl start --no-block strait   # a run now, rather than at the next tick
journalctl --unit strait --follow
```

Commands other than `run` take the same paths: `sudo -u strait strait --config /etc/strait/strait.toml --data-dir /var/lib/strait <command>`.

## Logs and exit codes

Strait logs to standard error: one line per event, and a `run done` line at the end with what the run did. `RUST_LOG=debug` shows more, `RUST_LOG=warn` less. A log never holds a token.

| Exit code | Meaning |
| --- | --- |
| `0` | The run went through. |
| `1` | Something failed: the configuration, a credential, a forge, or some objects (`N failures during the run`). The log says what. |
| `3` | A usage error: an unknown flag or command, or a malformed argument. |

For monitoring, alert on a run that exits non-zero, and on runs that stop happening: with systemd, `systemctl status strait.timer` shows the last and next run.

## Removing a commit from the replicas

When a commit must go, such as one that leaked a secret, remove it from GitHub first: Strait copies what the source holds. Strait still holds it in places of its own: as a kept tip on each replica (`refs/strait/overwritten/` and `refs/strait/rewritten/`) and in its cache. `strait refs purge` deletes those:

```sh
strait refs purge acme/api --commit 1a2b3c4    # every ref of Strait's pointing at that commit
strait refs purge acme/api --ref main          # every kept tip of one branch
```

The repository is its GitHub full name, or `id:<n>` for its GitHub id. The command prints exactly what it will delete and asks first; `--yes` skips the question, and without a terminal and without `--yes` it deletes nothing. It never touches `refs/strait/replica`, Strait's marker on each replica.

A purge deletes refs, not the objects: Forgejo keeps unreachable objects until its own garbage collection runs. On your own Forgejo, a site administrator can run it at once from *Site administration → Dashboard*, with its garbage-collection operation on repositories. On a forge you don't run, ask its administrators, and follow its procedure for removing sensitive data.
