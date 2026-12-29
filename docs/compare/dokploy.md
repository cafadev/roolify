# Roolify and Dokploy

Dokploy and Roolify cover much of the same ground: Git and image deploys,
Compose, databases, backups, previews, several servers. This page says where
they differ. Every claim about Dokploy links to its own docs, install script
or repository, read in December 2026. If something here is wrong or out of
date, open an issue and it gets fixed.

## Short version

- **Pick Dokploy** if you want a larger project with a bigger community,
  a hosted control plane, a much larger API, and features Roolify lacks such
  as a runtime log viewer, several domains per service, DNS provider
  integrations, and (on the paid edition) audit logs and whitelabeling.
- **Pick Roolify** if your server is small (512 MB to 1 GB), or you want SSO
  and sign-in with GitHub or Google under a plain Apache-2.0 license.

## What each one runs

| | Roolify | Dokploy |
| --- | --- | --- |
| Panel | One Rust binary under systemd | A TypeScript application run as a Swarm service ([install script][d-install-sh]) |
| Panel database | SQLite file in `/var/lib/roolify` | PostgreSQL as a Swarm service ([install script][d-install-sh]) |
| Reverse proxy | Caddy in a container | Traefik ([install docs][d-install]) |
| Docker mode | Plain Docker; Swarm is opt-in per remote server | Docker Swarm, initialized by the installer ([install script][d-install-sh]) |

## Server size

| | Roolify | Dokploy |
| --- | --- | --- |
| Stated minimum | 512 MB RAM, 10 GB disk to run apps; 1 GB and 25 GB to also build from Git | "at least 2GB of RAM and 30GB of disk space" ([install docs][d-install]) |
| Measured | On a 512 MB, 1 vCPU droplet: panel about 12 to 28 MiB RSS, Caddy about 9 to 24 MiB | Not measured by us |
| Operating systems | Ubuntu 22.04, Ubuntu 24.04, Debian 12 | Ubuntu 18.04 to 24.04, Debian 10 to 12, Fedora 40, CentOS 8 and 9 ([install docs][d-install]) |

## License

Roolify is Apache-2.0 throughout, with no paid tier and no license keys.

Dokploy's [license file][d-license] puts the repository under Apache-2.0,
except code in a `/proprietary` folder, which falls under the
[Dokploy Source Available license][d-dsal]. That license says the code "may
only be used in production, if you ... have agreed to, and are in compliance
with, a valid commercial agreement from Dokploy." In December 2026 the
proprietary folder holds, among others, sign-in with GitHub and Google, OIDC
and SAML SSO, custom roles, audit logs and license keys
([folder][d-proprietary]).

In Roolify, sign-in with GitHub, Google or any OIDC provider, 2FA and the
Admin, Developer and Viewer roles are part of the Apache-2.0 code.

## Features side by side

"Yes" for Roolify means it is in the current release and documented in the
README. Dokploy's column comes from its [README][d-readme], [docs][d-docs] and
[edition matrix][d-editions]; "Enterprise" means a paid license.

| Feature | Roolify | Dokploy |
| --- | --- | --- |
| Git and image deploys | Yes; Railpack, private registries | Yes; Railpack, Nixpacks, buildpacks, Bitbucket |
| Docker Compose | Yes, not yet on remote servers | Yes, also on remote servers |
| Pull request previews | Yes, Compose included | Yes |
| Rollbacks | Last 3 images kept | Registry-based |
| Databases | Postgres, MySQL, MariaDB, MongoDB, Redis, KeyDB, Dragonfly, ClickHouse | Postgres, MySQL, MariaDB, MongoDB, Redis, libSQL |
| S3 backups | One bucket | Several destinations, encryption |
| Templates | 324 installable (Coolify's catalog) | 700+ ([templates repo][d-templates]) |
| Environments | Yes, clone regenerates secrets | Yes |
| Scheduled jobs | Yes | Yes |
| Notifications | Email, webhook, Discord, Telegram, Slack, Teams, Pushover, ntfy, Gotify | Similar set, plus Lark, Resend, Mattermost |
| Log drains | Axiom, New Relic, custom HTTP | Via Vector, several targets |
| Multi server | Over SSH | Over SSH |
| Multi node | Swarm, opt-in per server | Swarm, the default |
| Cloudflare Tunnel | Built in, per component | Guide in the docs |
| Runtime log viewer, start/stop/restart | Not yet | Yes |
| Several domains per service, path routing | Not yet | Yes |
| DNS provider integrations | No | Yes |
| API, CLI, MCP server | Small: about 10 endpoints, 8 MCP tools, built into the binary | Large: full API, separate MCP package and CLI |
| Sign-in with GitHub, Google, OIDC | Yes, Apache-2.0 | Enterprise |
| SAML, SCIM | No | Enterprise |
| Custom roles | No; Admin, Developer, Viewer | Enterprise |
| Audit logs | Terminal sessions only | Enterprise |
| Whitelabeling | No | Enterprise |
| Hosted control plane | No | Dokploy Cloud |

## Where Roolify is different by design

- **The panel is not on a public port.** It listens on a Unix socket behind
  Caddy. The admin is created in the terminal during install, so there is no
  web sign-up page on a fresh server.
- **Signed releases.** The installer and self-update check a minisign
  signature against a key embedded in the binary, and self-update rolls back
  if the new version does not start.
- **A public database port has rules.** Off by default; when an Admin opens
  it, Roolify requires a strong password and the official image, checked by
  registry digest on every deploy.
- **Swarm is optional.** A single server runs plain Docker; Swarm is turned
  on per remote server when you need replicas.

## Moving from Dokploy

There is no importer. Recreate each App in Roolify, copy its variables,
restore database data from a dump, and point DNS at the new server last.

[d-install]: https://docs.dokploy.com/docs/core/installation
[d-install-sh]: https://dokploy.com/install.sh
[d-license]: https://github.com/Dokploy/dokploy/blob/canary/LICENSE.MD
[d-dsal]: https://github.com/Dokploy/dokploy/blob/canary/LICENSE_PROPRIETARY.md
[d-proprietary]: https://github.com/Dokploy/dokploy/tree/canary/apps/dokploy-next/components/proprietary
[d-readme]: https://github.com/Dokploy/dokploy#readme
[d-docs]: https://docs.dokploy.com
[d-editions]: https://docs.dokploy.com/docs/core/differences
[d-templates]: https://github.com/Dokploy/templates
