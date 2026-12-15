# Roolify and Coolify

Coolify is the project Roolify learned the most from, and Roolify ships its
service templates (Apache-2.0, credited in [NOTICE](../../NOTICE)). This page
says where the two differ, so you can pick the one that fits your server.
Every claim about Coolify links to its own docs or repository, read in
December 2026. If something here is wrong or out of date, open an issue and
it gets fixed.

## Short version

- **Pick Coolify** if you want the larger, older project: more templates that
  need host access, more supported Linux distributions, a hosted Cloud
  option, and a big community to ask.
- **Pick Roolify** if your server is small (512 MB to 1 GB) and you want the
  panel to take as little of it as possible, or you want one signed binary
  with SQLite instead of a set of containers with a separate database.

## What each one runs

| | Roolify | Coolify |
| --- | --- | --- |
| Panel | One Rust binary under systemd | A PHP application in a container ([compose file][c-compose]) |
| Panel database | SQLite file in `/var/lib/roolify` | PostgreSQL container ([compose file][c-compose]) |
| Cache and queue | SQLite | Redis container ([compose file][c-compose]) |
| Reverse proxy | Caddy in a container | "Coolify Proxy" ([install docs][c-install]) |
| License | Apache-2.0 | Apache-2.0 ([repository][c-repo]) |

## Server size

| | Roolify | Coolify |
| --- | --- | --- |
| Stated minimum | 512 MB RAM, 10 GB disk to run apps; 1 GB and 25 GB to also build from Git | "2 CPU cores, 2 GB RAM, and 10 GB disk space" ([install docs][c-install]) |
| Smaller servers | Measured on a 512 MB, 1 vCPU droplet: panel about 12 to 28 MiB RSS, Caddy about 9 to 24 MiB | "can run on smaller servers (for example: 1 CPU core, 512 MB RAM, 4 GB disk), but this is not recommended" ([install docs][c-install]) |
| Operating systems | Ubuntu 22.04, Ubuntu 24.04, Debian 12 (x86_64, aarch64) | Debian, Red Hat, SUSE, Arch and Alpine based, Raspberry Pi OS ([install docs][c-install]) |

Roolify's numbers come from the [Resource use](../../README.md#resource-use)
section of the README and a CI gate that fails if the idle panel passes
40 MiB. We have not measured Coolify ourselves, so this page quotes its docs
instead of a number.

## Features side by side

"Yes" for Roolify means it is in the current release and documented in the
README. For Coolify, see its [docs][c-docs].

| Feature | Roolify | Coolify |
| --- | --- | --- |
| Git deploys with webhooks | GitHub, GitLab, Gitea, Forgejo; Railpack; watch paths | Yes, plus Bitbucket and a GitHub App |
| Docker image deploys, private registries | Yes | Yes |
| Docker Compose | Yes, not yet on remote servers | Yes |
| Pull request previews | Yes, up to 3 per App, fork PRs ignored | Yes ([docs][c-previews]) |
| One-click databases | Postgres, MySQL, MariaDB, MongoDB, Redis, KeyDB, Dragonfly, ClickHouse | The same eight, plus more |
| Service templates | 324 of the 359 templates in the vendored Coolify catalog; the 35 that need host access are refused | Its own catalog, which Roolify vendors |
| Domains and HTTPS | One domain per component plus a www/apex redirect | Several domains per resource, path routing |
| Backups to S3 | Yes, not yet for Apps on remote servers | Yes, plus SFTP, FTPS, WebDAV |
| Remote servers over SSH | Yes, no Compose or backups there yet | Yes |
| Docker Swarm | Yes, image components | Deprecated, to be removed in v5 ([docs][c-swarm]) |
| Build on a separate build server | Yes | Yes |
| Environments | Yes, clone regenerates secrets | Yes |
| Members and roles | Admin, Developer, Viewer | Teams, per-resource access levels ([docs][c-roles]) |
| 2FA, sign-in with GitHub, Google, OIDC | Yes | Yes |
| Audit log | Terminal sessions only | Yes ([docs][c-audit]) |
| Runtime log viewer, start/stop/restart buttons | Not yet | Yes |
| Container file browser | No | Yes ([docs][c-files]) |
| API, CLI, MCP server | Yes, small: about 10 endpoints, 8 MCP tools | Yes, much larger |
| Self-update | minisign signature check, automatic rollback | Yes |
| Hosted cloud version | No | Yes ([coolify.io][c-site]) |

## Where Roolify is different by design

- **Admin created in the terminal.** The installer asks for the admin email
  and password on the server. There is no web sign-up page to race for.
- **Signed releases.** The installer and self-update check a minisign
  signature against a key embedded in the binary.
- **Secrets never shown back.** Variables are sealed with AES-256-GCM and the
  panel does not display them again.
- **A public database port has rules.** Off by default; when an Admin opens
  it, Roolify requires a strong password and the official image, checked by
  registry digest on every deploy.
- **Unsafe templates are refused.** The 35 catalog entries that need
  privileged mode, the host network or the Docker socket show the reason
  instead of installing.

## Moving from Coolify

There is no importer. Recreate each App in Roolify (image, Git or the same
template from the catalog), copy its variables, and restore database data
from a dump. Point DNS at the new server last.

[c-install]: https://coolify.io/docs/get-started/installation
[c-compose]: https://github.com/coollabsio/coolify/blob/main/docker-compose.prod.yml
[c-repo]: https://github.com/coollabsio/coolify
[c-docs]: https://coolify.io/docs
[c-site]: https://coolify.io
[c-previews]: https://coolify.io/docs/applications/deployments/preview-deployments
[c-swarm]: https://coolify.io/docs/core/infrastructure/scaling/docker-swarm
[c-roles]: https://coolify.io/docs/core/team/roles-and-permissions
[c-audit]: https://coolify.io/docs/core/team/audit-log
[c-files]: https://coolify.io/docs/core/container-file-browser
