# Roolify

**A self-hosted PaaS whose panel idles in under 30 MiB.** It covers the
features most people use from Coolify and Dokploy (Git and image deploys,
Docker Compose, databases, domains with HTTPS, previews, backups and alerts)
and fits on a $4 server with 512 MB of memory. One signed Rust binary with
SQLite. Open source under Apache-2.0.

```sh
curl -fsSL https://github.com/cafadev/roolify/releases/latest/download/install.sh | sudo bash
```

- **Small.** The panel uses 12 to 28 MiB and Caddy 9 to 24 MiB, measured on
  a 512 MB droplet. CI fails the build if the idle panel passes 40 MiB. See
  [Resource use](#resource-use).
- **Fast.** Install in 96 s; an image deploy in 2 s.
- **Upgrades undo themselves.** Releases and self-updates are
  minisign-signed, and an update that does not start puts the previous
  binary, config and database back. See [Updating](#updating).
- **No web sign-up race.** The admin is created in the terminal, and the
  panel listens on a Unix socket behind Caddy, not on a public port.
- **Every feature free.** SSO, 2FA, roles, previews, Swarm and log drains are
  in the same Apache-2.0 code. There is no paid edition and no license key.

Roolify is young: the first release was v0.1.0 in December 2026, with one
maintainer. How it compares, including what it does not do yet:
[Roolify and Coolify](docs/compare/coolify.md),
[Roolify and Dokploy](docs/compare/dokploy.md).

![The Roolify panel: a project with four Apps, their state, address and last deploy](site/assets/projects_rehearsal.webp)

## Install

On a fresh server, as root:

```sh
curl -fsSL https://github.com/cafadev/roolify/releases/latest/download/install.sh | sudo bash
```

Supported systems: Ubuntu 22.04, Ubuntu 24.04 and Debian 12, on x86_64 or
aarch64.

The script:

1. Installs Docker (with the compose and buildx plugins), git, minisign and
   [railpack](https://github.com/railwayapp/railpack).
2. Adds a swap file when the server has less than 2 GiB of RAM and no swap:
   1 GiB on a disk under 20 GiB, 2 GiB otherwise.
3. Downloads the release tarball and checks its minisign signature before
   using anything in it.
4. Installs the binary to `/usr/local/bin/roolify`, the config to
   `/etc/roolify/config/`, and the data directory at `/var/lib/roolify`.
5. Writes `/etc/roolify/roolify.env` (mode 0600) with a generated session
   secret, and the `roolify.service` systemd unit.
6. Creates the admin and starts the panel.

It asks in the terminal for:

- the panel domain, pointed at the server (leave it empty to use the IP);
- an email for Let's Encrypt notices, if you gave a domain;
- the admin email and password (at least 12 characters). The password is
  asked in the terminal, never over the web.

Without a domain, the panel answers at `http://<ip-with-dashes>.sslip.io`.

On the first install the script prints a **recovery key** once. Store it
offline: together with an S3 backup, it is what restores the panel on a new
server.

Running the script again keeps the data, the secrets and the admin, and
installs the release again.

### Unattended install

Set these variables to skip the questions or change the source:

| Variable | Meaning |
| --- | --- |
| `ROOLIFY_ADMIN_EMAIL` | Admin email |
| `ROOLIFY_ADMIN_PASSWORD` | Admin password |
| `ROOLIFY_PANEL_DOMAIN` | Panel domain; set it empty to use the IP |
| `ROOLIFY_ACME_EMAIL` | Email for Let's Encrypt |
| `ROOLIFY_BASE_DOMAIN` | Base domain of this server (see Base domain per server); empty for none |
| `ROOLIFY_VERSION` | A release tag (default: the latest) |
| `ROOLIFY_REPO` | `owner/name` to download from (default `cafadev/roolify`) |
| `ROOLIFY_TARBALL` | A local release tarball, with its `.minisig` beside it |
| `ROOLIFY_PUBLIC_IP` | The server's IPv4, if the script cannot find it |

The panel domain, the Let's Encrypt email, the base domain and the public
IP can be changed later in Settings, with no restart. A value saved there
wins over its variable.

## Features

- **Git deploys.** Clone and build with railpack, on push through a webhook
  (GitHub, GitLab, Gitea, Forgejo). Private repos use a per-app deploy key.
  Watch paths (globs such as `services/api/**`, one per line) make a push
  deploy only when it changes a file under them; other pushes show as
  skipped in the history. Exclusions (`!docs/**`) are not supported. A
  payload that does not list every changed file always deploys, and so does
  a new branch and a force push that GitHub flags. GitLab, Gitea and
  Forgejo do not flag force pushes: one that drops a commit touching the
  watch paths, and adds none that do, is skipped. Skipping compares
  each push, not what is deployed: after a failed deploy, a later push
  outside the watch paths does not retry it. With a GitHub token in Settings, deploys of GitHub repos
  post a commit status (pending, success or failure) linked to the deploy;
  a status that cannot be posted is logged and never fails the deploy.
- **Pull request previews.** Off by default; turned on from the App page,
  each pull request into the branch a Git component deploys runs as a copy
  of the App at `<app>-pr-<number>` on the sslip.io host (or under the
  server's base domain, with HTTPS), built from the
  pull request's branch. It gets a copy of the App's variables and empty
  volumes of its own, deploys again on new commits, and is removed with its
  containers, volumes and route when the pull request closes or merges. At
  most 3 run per App; the next one waits for one to close, and a failed
  one keeps its turn until its pull request closes or is removed. An App's
  previews follow its first Git component's repository. Pull requests
  from forks are ignored, since a preview runs with the App's variables.
  The webhook takes pull request (merge request) events on the same URL.
  **Warning:** a preview runs the pull request's code, jobs included,
  with a copy of the App's variables. A variable pointing outside the App,
  like a `DATABASE_URL` for an external or managed database, lets a pull
  request's migrations run against that database. Point such variables at
  a component of the App before turning previews on. An App that runs an
  admin's unscreened Compose file (host paths, fixed names or ports) needs
  an Admin to turn previews on, since a preview runs that file a second
  time; until one does, pull requests open no preview of it.
- **Image deploys.** Pull and run any Docker image, public or from a
  private registry with a login saved in Settings > Registries.
- **Apps with components.** Several containers in one App, on the App's
  own network, each deployed with zero downtime, without a compose file.
  See [Apps and components](#apps-and-components).
- **Docker Compose.** Deploy your own compose file; every service joins the
  `roolify` network as `<app>-<service>` only, never by its bare service
  name, so two Apps with a `web` service never answer for each other.
  Every service, databases included, is reachable from other Apps by that
  name, so a component name that would clash with it is refused. Services
  in another's network namespace (`network_mode: host`, `service:x`) stay
  off the network.
  Inside the App, services reach each other by their bare names on the
  App's own network.
- **One-click databases.** Postgres, MySQL, MariaDB, MongoDB, Redis, KeyDB,
  Dragonfly and ClickHouse, with a volume, generated credentials and the
  image version you pick. KeyDB offers only `latest`: the project has had
  no release since 2023. Dragonfly writes a snapshot every five minutes, so
  a crash loses up to five minutes of writes. It refuses to start on any
  `DFLY_*` variable that is not one of its flags, so do not set shared
  (environment or App-level) variables with that prefix. The ClickHouse URL uses the
  native protocol on port 9000; HTTP clients connect on port 8123.
- **Public database port.** Off by default: a database has no public
  address. An Admin can open its port from Public port on its Overview, on a
  host port from 1024 to 65535 that no other database on the same server
  uses (two servers may use the same port), after ticking a warning. A
  database with an open port stays on its server until the port is closed.
  Anyone on the internet can then try the password, so allow only
  your own addresses in the server's firewall. Roolify opens it only while
  the password variable has at least 16 characters with 10 or more different
  ones, and never for a database with a custom command or an Advanced
  `entrypoint` (either can start it without its password). Every deploy
  checks again: a password weakened or a command set later keeps the port
  closed, the deploy log says why, and the old container is removed rather
  than stopped, so a failed deploy cannot start it again with the port.
  The image must be the kind's official one (the repository of its default
  image, such as `postgres` or `eqalpha/keydb`, at any tag), at open, at
  every deploy and on a rollback, even for an Admin. While the port is open
  every deploy and rollback pulls that image and starts the container by the
  pulled image's ID, and only when its registry digest comes from the
  official repository: a local build tagged with the same name never gets
  the port. While the port is open, only an Admin acts on the database at
  all, whatever the page or API: settings, variables (its own,
  its App's and its environment's), volumes, deploys and rollbacks, the
  terminal, backups, the password reveal, delete, move and clone answer a
  Developer with 403. Once open, the card says so: anyone who has seen the
  password can now reach the database from the internet, so change it
  first if you are not sure who has.
  Closing stops and removes the database's container first, then redeploys:
  if that deploy fails, the database stays down, never published. Opening
  or closing restarts the database. A database takes no `ports` in its
  Advanced settings; a database saved with them keeps them until its next
  save.
- **Service catalog.** Coolify's 359 compose templates. 324 install as an App
  with one component per service, every image editable; Compose never runs,
  so a deploy has no downtime unless a component writes a volume. The other
  35 need access to the server itself (privileged, the host network, the
  Docker socket) and show why.
- **Domains and HTTPS.** Caddy routes each app and gets certificates from
  Let's Encrypt. Apps without a domain get an `sslip.io` hostname.
- **More domains and path routing.** Besides its main domain, a public
  component takes up to 20 more under More domains in its Settings, one per
  line: a domain (`shop.example.org`) or a domain and a path
  (`example.com/api`, which takes `/api` and everything under it; the path
  reaches the container unchanged). On one domain the longest path wins and
  the domain without a path takes the rest, so `example.com` on the web
  component and `example.com/api` on the API split one site. Only
  components of the same App share a domain, each on its own path; a name
  another App, the panel, or a redirect uses is refused. Basic auth covers
  every route of the component; the redirect and an uploaded certificate
  apply to the main domain. A component behind the Cloudflare Tunnel takes
  no more domains, since the tunnel carries its main domain only, and a
  sibling's path on a tunnelled domain is served through the tunnel only.
- **Base domain per server.** Point a wildcard DNS record such as
  `*.apps.example.com` at a server and set `apps.example.com` as its base
  domain (Settings > Servers > Base domain, Admin only; for this server,
  `ROOLIFY_BASE_DOMAIN` in the panel's environment). Every public component
  there, previews included, then answers on `<slug>.apps.example.com` over
  HTTPS without a domain of its own, and that is its address on the panel.
  Names one label under a base domain are kept for this: no component takes
  one as a domain, and a server cannot take a base domain a component's
  name already sits under. Off by default; a tunnelled component gets none.
  The panel checks `ROOLIFY_BASE_DOMAIN` at start and logs a warning when a
  name in use sits under it.
- **Deploy context variables.** Every container gets `ROOLIFY_URL` (a
  public component's address: its domain, else its first other route with
  its path, else its base-domain name, else its sslip.io host), `ROOLIFY_COMMIT_SHA` (the commit a Git build resolved),
  `ROOLIFY_ENVIRONMENT` (its environment's name) and `ROOLIFY_PREVIEW`
  (`true` in a pull request preview, else `false`). Variables can use them,
  as in `NEXTAUTH_URL=${ROOLIFY_URL}`, and a variable of the same name wins.
- **Routing options.** A public component's Settings page has a Routing
  card, applied when you save. Redirect www to the apex domain or the
  reverse with a permanent redirect that keeps the path and query; both names
  get certificates. Ask for a username and password before any request
  reaches the app (stored as a bcrypt hash; the panel's own health checks
  reach the container directly). Upload a certificate and key to use instead
  of Let's Encrypt: the panel refuses a key that does not match, an
  expired certificate, or one that does not name the domain and its
  redirect's other name (SAN, or CN when there is none; `*.example.com`
  names one label), seals the key like env vars, and raises an alert 14
  days before the certificate expires, and again when it expires.
  Basic auth is set per component and only guards what Caddy routes: ports
  published on the host (Advanced ports, Compose) skip it. Each wrong
  password costs Caddy one bcrypt check (cost 10), so a stream of bad
  guesses uses CPU on a small server. The panel does not check notBefore.
  A domain change keeps the certificate only if it names the new domain;
  the redirect flips to the mirrored mode when that fits, or turns off, and
  the page says so. Caddy holds the key in plaintext in memory and in its
  autosave, in the root-only `roolify-caddy-config` volume, the same way it
  keeps its own Let's Encrypt keys in `roolify-caddy-data`.
- **Cloudflare Tunnel.** Reach a public component through Cloudflare with
  no port open on the server. In Cloudflare Zero Trust, create a tunnel and
  add a public hostname: the hostname is the component's domain, the
  service is `http://roolify-caddy:8080`. An Admin pastes the tunnel's token
  (or the install command that holds it) on the component's Settings page.
  The panel seals the token, runs `roolify_tunnel_<slug>`
  (`cloudflare/cloudflared:2026.12.0`, token in its environment only) on the
  `roolify-tunnel` network, which only Caddy also joins, and serves the
  domain on Caddy's port 8080, which is not published. A hostname added in
  Cloudflare therefore reaches Caddy and nothing else: no App or database
  directly. While the tunnel is on, the component has no route on ports 80
  and 443 and no `sslip.io` address, even if its domain is cleared, and
  Advanced cannot publish its ports, so nobody goes around Cloudflare's
  Access rules or firewall; Cloudflare serves the certificate. Basic auth
  and the redirect still apply. A Compose file's own `ports:` are not
  checked; leave them out of a tunnelled component. An empty token turns the
  tunnel off and removes the container. A token change that Docker cannot
  start puts the previous tunnel back, and the card says when `cloudflared`
  is not running, when Docker has restarted it (Cloudflare refusing the
  token makes it exit), and when a cleared domain leaves no route. A redeploy keeps the tunnel; deleting the component
  removes it first. Clones and previews never copy the token, and a preview
  cannot have one. Tunnels run on the panel host only: a component of an App
  on a remote server cannot have one. Developers can see the card but not change it. Other
  containers on the `roolify` network can still reach port 8080 directly.
- **Env vars and secrets.** Sealed at rest with AES-256-GCM and never shown
  back in the panel.
- **Two-factor login.** Any member turns it on in Settings > Security with
  an authenticator app (TOTP) and gets 10 one-time recovery codes. Login
  then asks for a code after the password. Turning it on ends your other
  sessions. An admin can reset a member's 2FA: that ends their open
  sessions, revokes their API tokens, and they set it up again at their
  next sign-in. Codes and
  passwords each allow 5 wrong tries per 15 minutes; the count is kept in
  memory, so a restart clears it. That leaves an attacker who already has
  the password about a 4% chance of guessing a code in 30 days.
  An admin who has 2FA on can turn on **Require 2FA for everyone** in
  Settings > Members (off by default). From then on a member without 2FA,
  however they sign in (password or a sign-in provider), and any session
  already open, reaches only Settings > Security until they set it up, and
  their API tokens answer `403` until then.
- **Zero-downtime deploys and rollback.** The previous version serves until
  the new one passes its health check. The last 3 images are kept for rollback.
  A queued deploy can be cancelled, and a Git deploy still cloning or
  building can be stopped (Cancel deploy / Stop build on its page, a
  Developer or above). The running version keeps serving and no channel is
  told. Past the build a deploy runs to its end; roll back instead.
- **Metrics and alerts.** CPU, RAM and disk for the host and each app,
  sampled every 15 s and kept for 24 h. Threshold alerts over 5 minutes,
  and an alert when an uploaded certificate is 14 days from expiry.
- **Health alerts.** Checked every minute: a component whose container
  stays stopped for two checks, or that Docker restarted (crash); 3 or more
  restarts within 10 minutes (restart loop); a server the panel cannot reach
  over SSH, or whose Docker does not answer (this server's own Docker too),
  for two checks in a row; and a backup job with no good backup for 25
  hours. A component a user stopped stays quiet until Start or a deploy,
  and none alerts while a deploy, start, stop or restart of it runs. Each alert is sent once when
  it opens and once when it resolves, and shows on the dashboard. A backup
  that cannot even start (no bucket, a component on another server) is
  reported as a failed backup.
- **Disk.** Settings > Disk (Admin) shows `docker system df` for this server
  and each added one. Clean up removes the build cache and every image no
  deployment names, so Roll back keeps working; Docker refuses an image a
  container uses, and volumes and containers are never touched. It waits
  while a deploy runs.
- **Notifications.** Deploys, alerts, failed backups and failed job runs by
  email (SMTP), webhook, Discord, Telegram, Slack, Microsoft Teams (a
  Workflows or incoming webhook URL), Pushover, ntfy (ntfy.sh or your own
  server, with an optional access token) or Gotify. Tokens and webhook URLs
  are stored encrypted and never shown again.
- **Log drains.** An admin adds a drain in Settings > Log drains: Axiom
  (dataset and API token), New Relic (license key, US or EU) or a custom
  HTTP endpoint (URL and an optional `Authorization` header). While one
  exists, every line an App container prints goes to every drain within
  about 10 seconds, as JSON with the time, message, App slug, container and
  stream (stdout or stderr). The panel reads Docker's logs itself every 5 s,
  four containers at a time; nothing extra runs on the server. Each drain
  posts from its own queue, so a slow drain only holds up itself. Logs are
  best effort, Docker keeps the originals: a post a drain refuses is not
  retried (the drain shows the error), one read keeps at most 1 MiB or 5000
  lines per container and says how much it skipped past that, a drain that
  falls behind drops its oldest lines and says how many, and after a panel
  restart sending starts from then, without replaying. Without a drain, no log line leaves the server. Only
  containers on the panel host are drained for now, not remote servers.
- **Backups.** Scheduled or on demand, to any S3-compatible bucket, an
  SFTP server or a WebDAV server, encrypted in the panel before upload: logical
  dumps for Postgres, MySQL, MariaDB and MongoDB, volume tarballs for the
  rest, taken while the database runs. A ClickHouse tarball can catch a
  merge in progress: for a consistent copy, stop it first or use ClickHouse
  `BACKUP`. The panel database too. Apps restore from the panel; the panel
  itself restores with a CLI task (see below). Every 30 days a restore
  drill proves the newest backup restores (see below).
- **Dump import.** Load a dump from another host into a Postgres, MySQL,
  MariaDB or MongoDB component: upload it, give an https URL, or name a
  file in the backup storage (see below).
- **Self-update.** From Settings > Update, with signature check and automatic
  rollback if the new version does not start. Follow the stable or the edge
  channel, read what changed before installing, and turn on automatic
  updates if you want them (off by default).
- **JSON API.** List apps, trigger a deploy, read its status and logs.
- **Runtime logs, start, stop, restart.** A component's Logs tab shows the
  last 200 lines its running container printed (a Compose App's
  containers together, each line led by its service), then new lines
  every 2 seconds while it runs. Restart, Stop and Start sit beside
  Deploy, on its Overview and Logs tabs, and act on the live container
  without a rebuild, all of an App's containers at once, in the
  background: the header says "Restarting…" until it is done. Stop waits
  the component's grace period, and a stopped container stays stopped
  until started or deployed again. A deploy and a start, stop or
  restart of the same component never overlap: a deploy waits for one
  under way, and one asked for during a deploy is refused, since the
  deploy may have stopped the old container on purpose. A volume restore
  and closing a database's public port hold the component the same way.
  A stop or remove that Docker has not finished 10 s past the grace
  period is given up, so a hung stop never keeps deploys out. A start is
  always awaited to the end (Docker's client gives up after 120 s): one
  that landed after a deploy took over would run two copies. A deploy's
  own Docker calls are bounded the same way while it holds the component:
  listing, inspecting, creating and removing containers, networks and
  services are given up after 10 s, a stop after its grace period plus
  10 s, and an image pull once Docker reports no progress for 2 minutes
  (`pull_idle_secs`). Starting the new container, or a Swarm service, is
  awaited to the end. The
  header says "Deploying…" meanwhile, and the Overview says why an action
  failed for 10 minutes after. The
  same works from the API, the CLI and MCP, on the server the App runs
  on. Logs can hold whatever an App prints, secrets included, so reading
  them takes the Developer role, as the terminal does. A job's runs keep
  their logs under Deployments, and a Swarm service's replicas are not
  covered yet (redeploy to restart one).
- **Container terminal.** A component's Terminal tab opens a shell (bash,
  else sh) in its running container, in the browser. It closes after 15
  minutes without typing or when the page closes; at most 5 are open at
  once. Settings > Terminal lists the last 100 sessions: who, on which
  component, when and for how long; the last 1000 are kept. Typed commands
  are not stored. The shell sees the container's environment, so whoever
  opens it can read the App's secrets with `env`: that is why it takes the
  Developer role.
- **Audit log.** Settings > Audit log (Admin) lists the last 200 changes
  made by members and API tokens: who, what, on which target, when and from
  which IP. It filters by who and what (any part of the text) and by a
  range of UTC days, and **Export CSV** downloads every row the filter
  matches, newest first; the export is itself written to the log. A cell
  that a spreadsheet would run as a formula (it starts with `=`, `+`, `-`
  or `@`) gets a leading `'`. Every request that changes something and succeeds is written,
  from the panel, the API and MCP: deploys, deletes, variables, backups and
  restores, members, invites, tokens, 2FA resets and every Settings form.
  Sign-ins are written too, and failed ones (a wrong password or code) when
  the email is a member's. A row names the route and its target, never a
  form's values, so passwords, variable values and tokens never reach it.
  Rows are kept 90 days; the database refuses to edit them, or to delete
  one sooner. That guards the log against a bug in the panel, not against
  someone with root on the server, who can edit the SQLite file. A POST
  that changes nothing (a storage, channel or drain test, the Coolify
  import preview) writes no row. Deploys a Git push or a schedule starts have no person behind
  them and show in the App's deployments instead. The IP is the one Caddy
  saw. Writing a row never fails the change itself: a row that cannot be
  written goes to the panel's log.
- **Members and roles.** An admin invites people by email from Settings >
  Members as Admin, Developer or Viewer; the invite link (valid 7 days, used
  once) sets their password. It goes out through the first email channel in
  Settings > Alerts; without one, the page shows the link to copy. A Viewer
  reads every App page, a Developer also deploys and edits Apps, and only an
  Admin opens Settings, Members and Update. Pages show each member only the
  buttons and forms their role can use. The sidebar lists every Settings
  section under Infrastructure, Access, Operations and System, one click from
  any page; a Developer or Viewer sees only Security. On a phone the sections
  fold into the Settings icon. Removing a member ends their
  sessions and revokes their API tokens; the last admin cannot be removed.
  **Project access:** the Access button on a member (and the invite form)
  limits a Developer or Viewer to chosen projects. They then see only those
  projects and their Apps, components, deployments and backups; anything
  else answers 404, as if it did not exist, and they cannot create a
  project, or create or move anything into a project outside their list.
  Panel-wide alerts and the panel's own backup are for members who reach
  every project. An Admin always reaches every project.
- **Sign in with GitHub, Google or SSO.** An admin adds an OAuth client in
  Settings > Sign-in (any OpenID Connect provider takes its authorize, token
  and userinfo URLs, all https) and registers the callback URL the page
  shows, which needs a panel domain or public IP. The login page then shows
  a button per provider. The provider's verified email decides who signs
  in: the member with that email, or someone with a pending invite to it,
  who joins with the invite's role. Anyone else is refused, so a provider
  never creates a member on its own. 2FA, the reset hold and the 5-tries
  lockout apply as with a password. The client secret is sealed and never
  shown back. A provider can sign in any member whose email it verifies,
  Admins included, even members who never use it: turn on 2FA for Admins
  and list each provider's allowed email domains (with one domain, Google's
  account picker shows only that Workspace).
- **JSON API and MCP server.** List apps, trigger a deploy, read its status
  and logs, set variables and domains, from a script or an AI agent.
- **Docker Swarm.** Turn a remote server into a Swarm manager, join worker
  nodes, and run a component as a Swarm service with several replicas. See
  [Docker Swarm](#docker-swarm).
- **Environments.** Keep production and staging apart inside one project,
  with variables shared by every App in one, and clone an App from one into
  another. See [Environments](#environments).
- **Remote servers.** Run any component on another machine over SSH, with
  its own Caddy; one App can use several. See
  [Remote servers](#remote-servers).

## Apps and components

An App groups containers, called components. Components of one App on the same server reach
each other by name on the App's network, as in `http://api:8000`. Each
component deploys on its own: the new container joins the App's network
under its name when it starts, so it can reach its siblings while it boots;
Caddy routes to it only after it passes its check, and the old one then gets
SIGTERM and a grace period to finish its work. During that check, siblings
calling it by name may reach either the old or the new container.

| Role | Port | Passes its check when | Route |
| --- | --- | --- | --- |
| `public` | yes | its health path answers, or its port accepts | sslip host and domain |
| `internal` | yes | same as public | none, only its App reaches it |
| `worker` | no | it is still up, with no restart, after 10 s | none |
| `job` | no | it exits with code 0 | none |

- **Image of another component.** A worker can run the web component's
  image with its own command. When the web component gets a new image, its
  workers deploy that image right after.
- **Jobs.** A job runs the image of the component it serves, to the end,
  before that component switches. Use it for migrations. A failed job keeps
  the old version serving.
- **Scheduled jobs.** A job's Settings take a schedule: five cron fields
  read in UTC (`0 2 * * *` runs every night at 02:00). The job then also
  runs on its own at those times, with the image its source serves now and
  the App's variables. Its page shows the schedule in words, the next run,
  the last 50 runs with their logs, and a Run now button. A run starts within
  a minute of its time, outside the deploy queue, so a build never delays
  it. While the previous run is still going, the next one is skipped and
  the skip recorded, also while the job runs in a deploy of its source.
  A tick that runs late, or a minute the database could not record,
  catches up within 5 minutes; past that, the channels hear that the job
  did not run. Times
  missed while the panel was down are not run later: a restart or
  update at 02:00 skips that night's `0 2 * * *` run. A run the panel's
  restart cut short is marked failed and its container removed, not run
  again. A run that fails reaches the notification channels. A run gets the
  same 10 minutes as a job in a deploy. An empty schedule keeps the job to
  deploys only.
- **One at a time.** For anything that must never run twice at once, such
  as a scheduler. The old container stops before the new one starts.
  Databases and components with volumes always work this way.
- **Grace period.** Seconds the old container gets after SIGTERM, 30 by
  default.
- **Resource limits.** CPU in cores (`0.5`) and memory as a size (`512m`).
  They win over `cpus` and `mem_limit` in Advanced, and show next to the
  component's CPU and memory charts.
- **App env vars.** Every component gets them; its own vars win. A value may
  reference another variable as `${NAME}`, `$NAME` or `${NAME:-default}`,
  resolved at deploy; `$$` is a literal `$`, and a name nobody defines stays
  as written. Commands, entrypoints, healthchecks and config files resolve
  them too.
- **Advanced settings.** A block in Compose syntax under Settings:
  `entrypoint`, `user`, `working_dir`, `healthcheck`, `depends_on`, `ports`,
  `container_name`, and the options a shared server can afford (`ulimits`,
  `shm_size`, `init`, `read_only`, `tmpfs`, `net.*` sysctls, `mem_limit`,
  `cpus`, `pids_limit`, `cap_drop`, and `cap_add` for capabilities that do
  not reach the server). Privileged mode, the host network, devices, the
  Docker socket and system paths are refused with the reason. A `healthcheck` makes
  Docker's healthy status the check; published `ports` stop the old
  container first, like volumes. Only an Admin publishes host ports:
  a Developer's `ports` in Advanced settings, in a Compose file, or in a
  catalog template are refused with the reason. A Developer can still save
  the rest of a component an Admin gave ports.
- **Config files.** A component can mount files the panel writes at each
  deploy, edited in Settings. Templates that ship config files use them.
- **Deploy all.** Gets every image, runs the jobs, then switches components
  in `depends_on` order, and internal components, workers and public ones,
  in that order, among those ready. The first failure stops it, and the
  rest keep their old version.

A typical App: `web` (public, from Git), `worker` (worker, image of web,
command `bin/worker`), `scheduler` (worker, image of web, one at a time),
`migrate` (job, image of web, command `bin/migrate`). Roolify's own example
is Orkestrr, a Django and Rust app with Celery, deployed this way.

### From a docker-compose.yml

Write an App as a `docker-compose.yml` and apply it with `roolify up`
(or `POST /api/compose`, or the MCP tool `apply_compose`). Each service
becomes a component of its own. Compose never runs, so each one deploys as
any component does: the new container passes its check before the old one
stops. A component with a volume is the exception, since two containers
cannot write the same data: the old one stops first.

`x-roolify`, which Docker ignores, says where the App goes and what Compose
has no word for:

```yaml
x-roolify:
  project: acme           # made when missing; the default project without it
  app: shop               # or the file's own `name`
  environment: production

services:
  web:
    image: ghcr.io/acme/shop:${TAG:-latest}
    environment:
      DATABASE_URL: postgres://shop:${DB_PASSWORD}@db:5432/shop
    depends_on: [db]
    x-roolify:
      domain: shop.example.com
      port: 3000
  db:
    image: postgres:17
    environment:
      POSTGRES_USER: shop
      POSTGRES_PASSWORD: ${DB_PASSWORD}
    volumes: [data:/var/lib/postgresql/data]

volumes:
  data:
```

A service takes `role` (`public`, `internal` or `worker`), `port`, `domain`,
`domains`, `health_path`, `git_url`, `git_branch` and `server` (a name)
under `x-roolify`. One with a domain is public; the rest are internal.
`ports` is never published on the server: its container port is the one
Caddy or the App's other services use.

- **Applying again** deploys only the services whose lines changed. A new
  domain is served at once, without a deploy.
- **What the file does not say stays:** a variable or volume added in the
  panel, and any `x-roolify` field left out. A variable or volume whose line
  leaves the file is removed, though its data stays in Docker. The settings
  under Advanced follow the file as a whole.
- **A service that leaves the file keeps running.** `up` points it out;
  delete it yourself.
- **`${NAME}`** reads the App's or its environment's variables at each
  deploy. `--env-file` sends the values the file reads and nothing else; a
  name set nowhere is refused. In an `image` it is settled when you apply,
  from `--env-file` or its default. A service's own `env_file` is read
  beside the Compose file.
- **Refused, by name:** `build` without `git_url`, folders and files of your
  computer (`./conf:/etc/x`), a volume two services share, external volumes,
  `extends`, `include`, `configs`, `secrets`, and what reaches the server
  (`privileged`, the host network, devices). A service in a Compose profile
  is left out.
- **A database here is a plain component:** no scheduled backups and no
  Public port. For those, add it from the catalog or `POST /api/databases`.

## Environments

A project starts with one environment, `production`, and every App lands
in it; with only one, the project page looks as it always did. Add more,
such as `staging`, under the project's Settings. Names follow the App name
rules and are unique in their project. The project page then switches
between them, and New app lands in the one shown.

- **Variables as a list or as text.** The variables of a service, an App or
  an environment open as a list, to save or remove one at a time. **Editor**
  shows them as one block of `KEY=value` lines, so a `.env` file can be
  pasted whole. Saved values show as dots: a line left with them keeps its
  value, and a deleted line removes the variable. Quotes hold a value of
  several lines. A line that cannot be read is named and nothing is saved.
- **Environment variables.** Set once per environment, under Settings or
  Variables on the project page. Every App in it receives them, sealed like
  App variables. A component resolves the environment's variables first,
  then its App's, then its own, so the App and the component win. After a
  change, the Apps deployed before it show "Redeploy to apply" until a
  deploy of their services succeeds; a skipped push or a job run does not
  count. When an App in the environment runs an admin's unscreened Compose
  file, only an Admin changes its environment variables.
- **Clone into another environment.** From the App page, copy an App with
  its components, settings and variables, never its data. The copy is
  named after the original and its environment, as `shop (staging)`, and
  gets new volumes, new values for generated secrets (catalog
  `SERVICE_PASSWORD_*` style variables and database passwords), no domain
  and so only its sslip address. Variables that spelled out a regenerated password, the
  original's address or a sibling's name are rewritten to the copy's.
  Variables that name anything else the copy could reach (any name or
  alias on Roolify's Docker network, another App's slug, Compose service,
  domain or sslip host, its database password or generated secrets), or
  the original's domain when the server has no public IP, are not copied:
  the copy's page lists them to set for the new environment, until you
  dismiss the list,
  and lists the ones copied unchanged so you can rotate signing keys. Git
  components keep the deploy key and get a new webhook secret. A job's
  cron schedule is not copied: set it again on the copy if it should run
  there. Nothing deploys until you deploy the copy.
  A bare word such as `redis` counts as an address only under a key that
  names one (`*_HOST`, `*_URL`, `*_DSN`, `*_ADDR`...). Commands, Advanced
  settings, config files and, in Compose files, `environment`, `command`,
  `entrypoint`, `healthcheck.test`, `extra_hosts` and `links` get the same
  rewrite; if one still names something outside the copy, the clone is
  refused and says where, so you edit it or clone by hand. A Compose App
  deployed before Roolify stopped publishing bare service names keeps its
  bare name on the shared network until its next deploy, so the clone
  treats a Compose App's bare service name as outside the copy for its
  other components. Not detected: container IP
  addresses, the server's public IP with a port published in Advanced (a
  database's own public port is detected), and services outside Roolify.
- **Moving an App to another project** moves all its components and its
  previews and puts them in that project's first environment. An App that
  runs an admin's unscreened Compose file needs an Admin to move it.

## Remote servers

Components can run on other machines than the panel's. The server belongs to
the component: projects, environments and Apps only group, so one App can
have its site on one server and its database on another. A component with no
server runs on the panel host, as before.

1. Install Docker on the server. The SSH user must reach
   `/var/run/docker.sock` and `/run/roolify`; root does.
2. In Settings > Servers (Admin only), add it with its name, host, SSH
   port (22) and user (root). The panel makes an ed25519 key for it,
   stores the private half encrypted, and shows the public key. Add that
   line to the user's `~/.ssh/authorized_keys` on the server. Each machine
   is added once: a host another server already has, or the panel host
   itself (its public IP, its domain, `localhost`, a loopback or `0.0.0.0`
   address in any spelling), is refused, since two servers on one address
   would clash on published ports. Names are compared as typed, not
   resolved; add a machine under one name only.
3. Click Check. The panel logs in, asks Docker for its version, starts
   the `roolify` network and a Caddy container on the server (ports 80
   and 443), and records the result and the time. When Coolify's proxy
   (`coolify-proxy`) holds 80 and 443 there, Caddy starts without host
   ports and the page says so, until Settings > Proxy hands them over
   (see [Move from Coolify on a managed server](#move-from-coolify-on-a-managed-server)). The host key the server
   showed on that first login is trusted from then on and shown on the
   page; after rebuilding a server, Forget host key and Check again.
4. Pick the server when you add a component; the form offers the one the
   App's newest component uses. Its Settings can move it until its first
   deploy. A deployed component stays where it runs: moving it would leave
   its container and volumes behind. One that runs another component's image
   is always on that component's server.

An App's private network exists once per server and never crosses to
another. To reach a database on another server, open its public port on its
Overview, then link it: the URL gets that server's address and port instead
of the private name, and the link is refused while the port is closed. That
traffic crosses the internet, and Roolify does not encrypt it: allow only the
reader's address in the database server's firewall, and use TLS or a private
network between the servers when the data needs it.

Deploy all reaches every server of the App before it changes anything; one
that cannot be reached fails the deploy and the App stays as it was. After
that, the first component that fails stops the rest. The ones already
switched keep their new version.

The panel keeps one `ssh` connection per server and reaches the server's
Docker and Caddy through it, so nothing on the server listens beyond SSH,
80 and 443. When the server rejects the panel's key, the panel
waits before it logs in again (15 s, doubling up to 15 minutes), so
fail2ban on the server does not ban the panel's address; Check on the
server page tries at once. Deploys pull, build (Git Apps build on their server), start,
check and switch there; the server's Caddy routes the component's domain and
its sslip.io host, which uses the server's IP when its host is an IPv4
address (with a host name, give it a domain). Terminal, status,
scheduled jobs, backups and restores follow the component to its server: a
database dump or a volume tarball is made by the server's Docker and
streams back to the panel through the same SSH connection, where it is
encrypted and uploaded as for any App. A backup whose server cannot be
reached fails and says so; the panel host's Docker never stands in. The
CPU and memory card reads the server's Docker every 15 s too: CPU is a
share of the server's CPUs and memory a share of its memory, and the
panel host's usage card lists only what runs on the panel host. In clones
and previews each component runs on its original's server.

Not on a server yet: Compose Apps and components with config files (the
panel refuses to place them there). A server a component runs on cannot be deleted.
Deleting a server removes Roolify's Caddy and network there; the panel's
key stays in `authorized_keys` until you remove that line. Deleting an App
on a server removes its containers but leaves its images there; prune them
with `docker image prune -a` on the server.

## Moving to Roolify

Settings > Import (Admins only) brings another platform's Apps over without
retyping them. Each source reads once, shows a preview, and makes only what
you tick, on this server or one Roolify manages. Nothing deploys, and no
data is copied unless you ask for it (below, for Coolify on this server). A credential typed for an import is used for that read and
never stored, logged or shown again. Reading the same place again marks
what came over ("Already imported as" its slug) and never makes it twice.
The same works over the API and MCP (`import_plan`, then `import_apply`)
with an Admin token that reaches every project.

| Source | What you give | What it reads |
| --- | --- | --- |
| Coolify | its address and an API token | applications, standalone databases, domains and variables, through its API v4 (below) |
| Dokploy | its address and an API key | applications, Compose services, databases, domains and variables, through its API |
| CapRover | its address and the panel password | apps (image or captain-definition), variables, custom domains, ports and one-click databases |
| Dokku | a server Roolify manages, or this one | apps, variables, domains, ports and plugin databases, with read-only `dokku` commands over SSH |
| Repository files | a Git URL and branch | Heroku `app.json` and `Procfile`, `render.yaml`, `fly.toml`, `railway.json` or `railway.toml` |

## Move from Coolify on the same server

Roolify can run on the server Coolify already runs on and take its Apps
over one domain at a time. Until then Coolify's proxy (`coolify-proxy`)
holds ports 80 and 443, so the panel answers only on 127.0.0.1:8880 of
the server, in plain HTTP: reach it through an SSH tunnel,
`ssh -L 8880:127.0.0.1:8880 root@<server>`, then open
`http://localhost:8880`.

Settings > Proxy (Admins only):

1. **Hand over ports 80 and 443.** The preview says what will change. On
   confirm Roolify saves how `coolify-proxy` was created, creates it again
   without ports 80 and 443 and, when it is Traefik, with its entrypoints
   trusting forwarded headers from private addresses (every other setting
   kept), and Caddy takes the ports and joins the `coolify` network. Visitors may see errors for a few
   seconds. The work runs in the background, since the panel request
   itself passes through Caddy: the page shows each step and refreshes
   until it is done. Listing no domain first is warned about, because
   every unlisted domain stops answering.
2. **Domains not moved yet** stay with Coolify: Caddy holds their
   certificates and forwards them to `coolify-proxy` over HTTPS on the
   `coolify` network, with the visitor's Host and `X-Forwarded-*` headers
   set. An App still behind Coolify keeps seeing the visitor's address in
   `X-Forwarded-For`: the handoff makes `coolify-proxy` trust what Caddy
   sends. A handoff made by an older Roolify lacks that until you Restore
   and hand over again; so does a `coolify-proxy` that Coolify re-created.
   List them by hand or through the Coolify import, which lists them
   (Coolify's sslip.io names for this server included) before or after the
   handoff. A domain Coolify serves on
   plain HTTP only (tick "plain HTTP only") is forwarded to its HTTP side
   instead, with no certificate. The import ticks it for each domain
   Coolify has as `http://`, and **Use plain HTTP** or **Use HTTPS** on a
   listed domain changes it later. Tick it for a domain behind a Cloudflare
   Tunnel on the host or another proxy that ends TLS: it stays on plain
   HTTP once Roolify serves it, with no redirect to HTTPS and no
   certificate request.
3. **Serve from Roolify** moves one domain once an App deployed in Roolify
   answers on it; **Send back to Coolify** undoes it.
4. **Restore Coolify's proxy** gives the ports back. `coolify-proxy` keeps
   its current settings (a Coolify update since the handoff stays) and gets
   its saved ports 80 and 443 back, without the trust the handoff added; if it is gone, it is created again
   exactly as saved.

Re-creating `coolify-proxy` renames the old container aside and starts it
again if the new one fails, so a failed handoff or restore leaves Coolify
serving.

The page warns when `coolify-proxy` publishes ports 80 or 443 again (a
Coolify update re-created it) or is gone, or when Caddy is missing or off
the `coolify` network: hand over again to finish (every step is safe to
repeat), or Restore. A handoff cut short resumes from the saved record.

### Move from Coolify on a managed server

Roolify can also run on a server of its own and take over a Coolify app
server it manages over SSH, with no DNS change: the Apps stay on that
server. Add the server and Check it (Caddy starts there without ports 80
and 443 while `coolify-proxy` holds them). Then pick the server at the
top of Settings > Proxy: Hand over, Restore, the domain list, Serve from
Roolify and Send back to Coolify work as above, through that server's
Docker and its Caddy, one run per server at a time. Each server keeps its
own handoff and its own domains. In Import > Coolify, pick the server
Coolify's Apps run on: their sslip.io names for that server's address
come over and are listed on its proxy, and the preview makes the Apps
there. An App's Migration tab follows the server it runs on.

### Coolify leftovers

Before switching Coolify off, open Settings > Servers > Coolify leftovers (one link for this server, one per server). It reads the machine and lists Coolify's containers (the panel, its proxy, Apps and databases), the `coolify` network, `/data/coolify`, Coolify's key in root's `authorized_keys` (its comment and SHA256 fingerprint, never the key) and, with Coolify's address and an API token, its scheduled database backups. Each item is In use by Roolify (an adopted database, the network Caddy or an adopted database is on, the proxy and its error pages while a handoff serves domains not yet moved, the panel's own key whatever its server is called), Safe to remove, or Check by hand. The container that publishes a Coolify database's port (`<database uuid>-proxy`) is Check by hand: a standby or an outside client may connect through it. A database Coolify backs up and Roolify has no backup schedule for is warned about first: its backups stop with Coolify. The page removes nothing; the token is used for that read only. Agents use `POST /api/coolify-leftovers` or the MCP tool `coolify_leftovers` with an Admin token.

## Import from Coolify

Settings > Import > Import from Coolify (Admins only) moves a Coolify
setup over without retyping it. Paste Coolify's address and an API token
from Coolify's Keys & Tokens page: `read` is enough to list things, and
`read:sensitive` brings variable values too. The token is used for that
one read and never stored or shown again.

Roolify reads Coolify's API v4 (projects, environments, applications with
their variables, databases) and shows what it would make; you tick what to
bring, and the App each one goes in. It starts with a new App named like the
item, in a project and environment named like Coolify's, made when missing.
Type the same App on several items to keep them together, or one that
already exists to join it. Each picked item becomes a component:

- an application from an image or a Git repository (Nixpacks, Railpack,
  static or Dockerfile), with its port, domains, health check path, base
  directory, Dockerfile and runtime variables (sealed like any other).
  A GitHub source's `owner/repo` becomes its public HTTPS URL; for a
  private repository, switch it to the SSH URL to get a deploy key.
- a standalone PostgreSQL, MySQL, MariaDB, MongoDB, Redis, KeyDB,
  Dragonfly or ClickHouse database with the same image, a data volume and
  a new password. Its public port stays closed.

Nothing deploys on its own. Data is not copied: deploy the database, load
its data with a dump import, then point the Apps' variables at it.

**Copy from a container on the same server.** When the old database still
runs on the server the new component runs on (Coolify on the same machine,
say), an Admin copies it directly from the component's Import dump drawer,
`POST /api/import-copies` or the MCP tool `import_copy`. Roolify lists the
running Postgres, MySQL, MariaDB and MongoDB containers it does not manage
(known by their official image), runs the engine's dump tool in the source
container and pipes it into the restore tool in the component's container
through `docker exec`: no file, nothing over the network, and the source is
only read. Postgres copies the source's `POSTGRES_DB` into the component's
`postgres` database (the source may not be a newer major version); MySQL and
MariaDB copy every database but the system ones; MongoDB every database but
`admin` and `config`, so the component keeps its own users. The component
must be empty unless you choose to replace what is there (`replace` in the
API and MCP): only a Postgres load is one transaction, so a MySQL, MariaDB or
MongoDB copy that stops early leaves part of it, and the copy fails saying
so. A source larger than the import limit is refused before anything runs,
and the form says when a Postgres container holds other databases that stay
behind. The copy holds
the component's lock, stops past `ROOLIFY_IMPORT_MAX_MB` or after two hours,
and logs its steps like a dump import. Redis is listed but not copied.

The preview lists what stays in Coolify and why: Docker Compose applications,
SQLite, preview-only variables, lower-case variable names, build-only
variables and Coolify's generated sslip.io addresses. Coolify services
(one-click templates) are not read; install them from the catalog.

Reading Coolify again is safe: whatever an earlier import made shows as
"Already imported as" its slug, has no box to tick, and is never made a
second time, so nothing ends up as a `-2` copy. Delete the component and
the next import offers it again. Each component an import makes is a row
of its own in the audit log (`import app from coolify`, with its slug).

### Migrating from Coolify on the same server

When Roolify runs on the server Coolify runs on, the preview offers
**Copy the data too** for each Coolify database whose container is on
this server (Coolify names it after the database's uuid). Ticked, the
data is copied container to container once the new database deploys,
into an empty database only; Coolify's copy is only read. A copy is never offered for an import onto
another server.

Each imported App gets a **Migration** tab (Admins only) with what is
left: imported, data copied (with **Copy the data now** or **Try again**
once the database is deployed), deployed, and each domain with who
serves it, Coolify or Roolify, and a button to move it either way once
Roolify's proxy is in front of Coolify's. A banner says whether that
handoff happened. After it, a Coolify import onto this server lists its
Apps' domains as served by Coolify, so they keep answering until moved.

### Adopting a database in place

When a PostgreSQL or Redis database should stay where it runs (a primary
with a streaming standby, say), an Admin adopts its container instead of
copying it: New database > **Adopt it in place**, `GET /api/adopt-candidates`
and `POST /api/adoptions`, or the MCP tools `adopt_candidates` and
`adopt_database` (confirm). The page lists, per server (this one or one
Roolify manages), the running Postgres and Redis containers Roolify does not
manage, known by their official image, with their volumes and networks.

You pick the App it joins; the database stays on the server it is on.
Adopting makes a database component of that App bound to the
container as it is:
nothing restarts, no data moves, and it keeps its networks, so a standby on
another server keeps replicating. It also joins Roolify's network under the
component's name, so Apps on that server reach it like any database. Its password (and
Postgres's `POSTGRES_USER` and `POSTGRES_DB`) are read from the container's
environment once and stored encrypted; the connection URL uses them. Status,
logs, the terminal, start, stop, restart and scheduled backups work on it
(Postgres with `pg_dump`, Redis as a tarball of the volume mounted at its
data path).

A deploy would recreate the container from Roolify's own empty volume, so
deploys of an adopted database are refused, an App deploy skips it, and a
pull request preview of its App is refused. **Release the container** on its
Overview, after ticking the warning, makes it an ordinary database whose next
deploy starts fresh. Deleting the component in Roolify leaves the container
running.

If Coolify created the container, switch Coolify off rather than deleting the
resource there: deleting it in Coolify deletes the container and its volume.

A Coolify import offers **Adopt** for each database whose container (named
after its uuid) runs on this server or on one Roolify manages, ticked by
default on a managed server. An adopted database is not made again, and is
not copied.

## Import from Dokku

Settings > Import > Import from Dokku (Admins only) reads a Dokku server.
Pick one of your servers (Settings > Servers) or this one. Roolify runs
only Dokku's read-only commands there, over the server's existing SSH
connection (`apps:list`, `config:export`, and the `apps`, `domains`,
`ports`, `git`, `builder`, `ps` and `storage` reports of each app, then
`list` and `info` of the postgres, mysql, mariadb, mongo and redis
plugins installed). The SSH user must be able to run `dokku` (root, or a
user with sudo to the `dokku` user). Names that are not Dokku app names
are never passed to a command; they show as skipped. Nothing changes on
the Dokku server.

Each picked item becomes a component in the App you name (one of its own
unless you change it), in a project named Dokku:

- an app synced with `git:sync` becomes a Git App on its repository and
  deploy branch, built from its build directory. An app deployed with
  `git:from-image` runs that image. Any other app (pushed with
  `git push`, or from an archive) runs `dokku/<app>:latest`, the image
  Dokku built, which exists only on that server: run the component there,
  push the image to a registry, or switch it to its Git repository.
- its variables, without Dokku's own (`DOKKU_*`, `GIT_REV`). A variable a
  database link set (`DATABASE_URL`, `REDIS_URL`...) is linked to the
  imported database instead, once both are made.
- its domains (sslip.io and nip.io ones stay behind), its HTTP container
  port and its start command. Other port maps, storage mounts, worker
  processes and extra web containers are listed as notes.
- each postgres, mysql, mariadb, mongo or redis service, with the same
  image and a new password. `dokku <plugin>:export <service>` gives a dump
  to load with Import dump.
## Import from Dokploy

Settings > Import > Import from Dokploy (Admins only) works the same way.
Paste Dokploy's address and an API key an owner or admin created under
Settings > Profile > API/CLI Keys. The key goes in the `x-api-key` header
of that one read and is never stored, logged or shown again. Dokploy
v0.25 or later (with environments) is needed.

Roolify reads `project.all`, then each service's `one`, and offers:

- an application from GitHub, GitLab (self-hosted too), Bitbucket, Gitea,
  a plain Git URL or a Docker image, with its branch, build path,
  Dockerfile, domains (host and path), the domains' container port and its
  variables. `${{project.X}}` and `${{environment.X}}` references are
  filled in as Dokploy does; one that names nothing becomes a "Set X
  before deploying" note. A variable whose URL points at a Dokploy
  database of the same read is linked to that database once both are made.
  Dokploy builds a Dockerfile in its own folder, so that folder becomes
  the base directory. Nixpacks, Heroku, Paketo and static builds become
  Railpack builds.
- a Compose service whose file was typed into Dokploy, with its
  variables. Its domains are listed to set on the services afterwards.
- a PostgreSQL, MySQL, MariaDB, MongoDB or Redis database with the same
  image and a new password.

The preview names what stays in Dokploy: uploaded (drop) applications,
Compose files kept in Git, Swarm stacks, libSQL, mounts and their data,
Swarm settings, replicas, Traefik middlewares and certificate resolvers,
basic auth, redirects, registry logins, SSH keys, command overrides,
build args and secrets (by name only), and the generated traefik.me
addresses. Reading again marks what came over, as with Coolify.

## Import from Heroku, Render, Fly.io or Railway

Settings > Import > Repository files (Admins only) reads the platform files
a repository already has and previews what they become. Give a Git URL
and a branch (`main` when empty). An HTTPS URL must be public; an SSH URL
clones with the deploy key of the newest App that already deploys it.
Roolify clones the branch shallow with the builder's git, reads only these
files at its root (each up to 1 MiB, plain files only, not symlinks) and
removes the clone:

- **Heroku** `app.json` and `Procfile`: the `web` process becomes the App
  (port 8080 and `PORT=8080`), other processes become worker components
  and `release` a job that runs in every deploy, all on the web image.
  `env` values come over; `generator: secret` gets a new random value;
  required variables without a value are listed to set before deploying.
  `heroku-postgresql` and `heroku-redis` add-ons become databases whose
  URL is written into `DATABASE_URL` and `REDIS_URL` (or `<as>_URL`).
- **Render** `render.yaml`: `web`, `pserv` and `worker` services become
  Apps (public, internal, worker) with their root directory, Dockerfile,
  start command, health check path, domains and `envVars`;
  `generateValue` gets a new value, `sync: false` is listed to set,
  `fromDatabase` and Key Value `fromService` connection strings link the
  new database, `fromGroup` brings the group's variables. A `cron`
  service becomes a scheduled job of the service that builds the same
  source; `preDeployCommand` a job that runs in every deploy.
  `databases` become PostgreSQL at the same major version.
- **Fly.io** `fly.toml`: the app with its image or Dockerfile, `[env]`,
  `internal_port`, first HTTP check path, `[processes]` as workers and
  `release_command` as a job.
- **Railway** `railway.json` or `railway.toml`: the builder, Dockerfile
  path, start command, health check path, watch patterns and
  `preDeployCommand` as a job. Railway keeps variables outside the
  repository: set them before deploying.

The preview notes what stays behind: build commands (Railpack finds its
own, or set `RAILPACK_BUILD_CMD`), buildpacks, instance counts, volumes
and disks, other add-ons and static sites. Data is not copied.

## Import from CapRover

Settings > Import > CapRover (Admins only) takes the dashboard address,
the panel password and, when CapRover has two-factor on, a one-time code.
Roolify logs in once, reads the app definitions and projects, and drops the
password and CapRover's login token right after. Neither is stored, logged
or shown again.

Each picked app becomes a component in the App you name (one of its own
unless you change it), in a project named like its CapRover project
(`default` when it has none), with the same preview, re-import and
audit rules as Coolify:

- an app deployed from a Git repository (its push webhook) becomes a Git
  App on that branch, built from the directory of its `captain-definition`
  with the Dockerfile there or Railpack. CapRover's Git login stays behind:
  for a private repository, use the SSH URL and Roolify's deploy key.
- an app running an image from a registry becomes an image App with that
  image.
- a one-click PostgreSQL, MySQL, MariaDB, MongoDB or Redis app (recognised
  by its official image) becomes a database with the same image and a new
  password. A variable whose URL points at it (`srv-captain--<name>`)
  becomes a link to the new database's connection URL.

Variables, custom domains and the container HTTP port come along; an app
not exposed as a web app becomes an internal component. The preview notes
what stays behind: persistent data, instance counts, host ports, HTTP basic
auth, custom nginx config, pre-deploy functions and the `<app>.<root
domain>` address. Apps never deployed, and apps whose image CapRover built
from an upload into its own registry, are skipped with the reason.

## Docker Swarm

A remote server's Swarm page (Settings, Admin only) has a **Turn on Swarm**
button. It makes the server a Swarm manager, and the page then shows the
`docker swarm join` command to run on each machine you add as a worker
node, and lists the nodes. The command carries the cluster's join token:
the panel reads it from the manager when the page loads and never stores
or logs it. Nodes need TCP 2377, TCP and UDP 7946 and UDP 4789 open
between them, and only between them: never open these ports to the
internet. Traffic between nodes on the panel's overlay networks is
encrypted. The server must be saved by its IP address, which Swarm
advertises to the nodes. Add only clean Docker hosts as workers: a
machine that served as a Roolify server keeps a local `roolify` network,
and Docker rejects every replica placed on it. Turn on Swarm removes the
manager's unused App networks left from earlier Apps, and a deploy
replaces a leftover local network that no container uses with an
overlay, or fails naming the containers that still use it.

Turn Swarm on before the server runs any App: the panel refuses
otherwise. It rebuilds the server's Caddy and its `roolify` network, and
from then on every network it creates there is an attachable overlay, so
services on any node, containers on the manager and Caddy reach each other
by name.

On a Swarm server, an image component with role public, internal or
worker runs as a Swarm service named after the component, with the
**Replicas** of its Settings (1 to 20). Caddy routes its domain to the
service, and Swarm spreads requests over the replicas. A deploy starts
new replicas before stopping old ones, replaces every replica even when
the image tag did not change, gives the old ones the component's grace
period, and succeeds once every replica of that deploy runs within the
health timeout; with a healthcheck in
Advanced, a replica counts only once Docker says it is healthy. The
health path is not probed for a service. A deploy that does not get
there, or whose replica a node rejects, fails with Docker's reason, the service goes back to its previous version (a service
the deploy created is removed), and that version keeps serving. Deleting
the component removes the service, and so does a deploy that turns it
back into a container.

Everything else stays a container on the manager, and its Settings say
why: Git builds (worker nodes cannot pull an image built on the manager),
jobs, databases, Compose, components with volumes, config files,
published ports or One at a time, and Advanced settings a service does
not take (`shm_size`, `tmpfs`, `security_opt`, `extra_hosts`). Logs,
metrics and the terminal do not cover a service's replicas yet.

## Architecture

The panel runs on the host as a systemd service and listens on a Unix
socket, `/run/roolify/web.sock`. Caddy runs in a container on the `roolify`
Docker network and is the only thing listening on ports 80 and 443. The panel
rebuilds Caddy's whole config from the database and loads it through Caddy's
admin API on another Unix socket, `/run/roolify/caddy-admin.sock`, which only
the host can reach. Apps run as containers on the same network. State lives
in SQLite under `/var/lib/roolify`, and the job queue is SQLite too.

```
            :80 / :443
                |
   +------------v------------+        +-----------------------------+
   | Caddy (container)       |<-------| roolify panel (systemd)     |
   | admin: caddy-admin.sock |  JSON  | web.sock, SQLite, workers   |
   +------------+------------+ config | /var/lib/roolify            |
                |                     +--------------+--------------+
                | roolify network                    | docker CLI / API
   +------------v-----------------------------------v-+
   | app containers, databases, compose services      |
   +--------------------------------------------------+
```

## Resource use

Measured on a DigitalOcean $4 droplet (512 MiB RAM, 1 vCPU, 10 GiB disk,
Ubuntu 24.04):

| What | Result |
| --- | --- |
| Install, from the command to the login page | 68 s |
| Deploy `traefik/whoami` (19 MB) | 4.5 s with its pull, 1.5 s after |
| Deploy `nginx:alpine` (103 MB) | 5.8 s with its pull, 3.1 s after |
| Deploy `gitea/gitea:1.22` (242 MB) | 12.1 s with its pull, 8.9 s after |
| Build and deploy a Node app from Git (railpack) | about 3.5 min |
| Panel memory (RSS) | about 12 to 28 MiB |
| Caddy memory | about 9 to 24 MiB |

How the install and the image deploys were measured, on 2026-12-21 with
Roolify 0.9.0, one run each:

- **Install.** On a droplet just created, with the admin email and password
  set as in [Unattended install](#unattended-install): the time from
  starting the install command until `/login` answered `200`. It includes
  installing Docker, and it depends on the network of the day.
- **Deploy.** Each image is an App of its own made over the API, then
  deployed with `POST /api/apps/{slug}/deploy`. The time is `finished_at`
  minus `created_at` of the deployment, as `GET /api/deployments/{id}`
  gives them, so it counts the wait in the queue, the pull, the start, the
  health check and the switch. The first deploy pulls the image; the next
  one finds it on the server. Sizes are what `docker images` prints.
- **Panel memory.** `VmRSS` of the panel's process read 16 MiB after two
  idle minutes with those three Apps running, inside the range above. The
  server was using swap, which lowers that number.

The Git build and the two memory ranges come from an earlier run, on
2026-12-02, whose steps were not written down.

The panel itself fits anywhere. What sizes the server is building from Git:
a Node build needs about 2.6 GB of build cache while it runs, plus swap on
512 MB of memory. On the 10 GB server it worked with 1.2 GB to spare.

Container logs are capped: every container the panel creates (App
components, job runs, previews, databases, Caddy, backup runs) and every
Compose service keeps at most 3 log files of 10 MB, so about 30 MB each. A
Compose service that sets its own `logging` keeps it. The installer writes
the same default to `/etc/docker/daemon.json` when that file does not exist
yet, so other containers on the server are capped too; an existing file is
left alone.

## Server size

| Use | Memory | Disk |
| --- | --- | --- |
| Run apps, databases and Compose services; deploy Docker images | 512 MB | 10 GB |
| Also build apps from Git (Railpack or a Dockerfile) | 1 GB | 25 GB |

The installer and the "New app" page warn when the server is below the
second row. Approximate monthly prices, Linux, on demand, US regions, as of
December 2026. Check each provider before you buy:

| Provider | 512 MB memory | 1 GB memory |
| --- | --- | --- |
| DigitalOcean | Basic droplet, 10 GB disk: $4 | Basic droplet, 25 GB disk: $6 |
| AWS Lightsail | 20 GB disk: $5 ($3.50 IPv6 only) | 40 GB disk: $7 ($5 IPv6 only) |
| Azure | B1ls: about $3.80, plus disk and public IP | B1s: about $7.60, plus disk and public IP |
| Google Cloud | No 512 MB machine type | e2-micro: about $6.10, plus disk; one is free in us-west1, us-central1 or us-east1 |

DigitalOcean and Lightsail prices include the disk, a public IPv4 address
(except the IPv6-only Lightsail plans) and transfer. Azure and Google Cloud
charge the disk and the public IP apart from the VM.

### Build in CI, deploy the image

On a 512 MB server, let CI build the image and have Roolify run it. Create
the app as a Docker image (for example `ghcr.io/you/app:latest`), create an
API token in Settings > API, and save it as the `ROOLIFY_TOKEN` secret:

```yaml
name: Deploy
on:
  push:
    branches: [main]
jobs:
  deploy:
    runs-on: ubuntu-latest
    permissions:
      contents: read
      packages: write
    steps:
      - uses: actions/checkout@v4
      - uses: docker/login-action@v3
        with:
          registry: ghcr.io
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}
      - uses: docker/build-push-action@v6
        with:
          push: true
          tags: ghcr.io/${{ github.repository }}:latest
      - run: >
          curl -fsS -X POST -H "Authorization: Bearer ${{ secrets.ROOLIFY_TOKEN }}"
          https://panel.example.com/api/apps/my-app/deploy
```

Each deploy pulls the tag again. For a private image, add a login in
Settings > Registries: the registry host (`ghcr.io`), a username and a
token that can read packages. A deploy sends the login only to the
registry its image comes from. Compose apps do not use these logins yet.

### Build settings

A Git component's Settings > Build sets how its repository becomes an
image, on the panel host and on a build server alike:

- **Base directory**: the folder the build runs in (`services/api` in a
  monorepo). Empty is the repository root.
- **Dockerfile**: relative to the base directory (`docker/Prod.Dockerfile`).
  Empty uses the base directory's `Dockerfile`, or Railpack without one.
  Both must stay inside the repository, also through symlinks.
- **Build args**: `KEY=VALUE` lines, passed as `--build-arg`. They stay in
  the image's history, so keep tokens out of them.
- **Build secrets**: `KEY=VALUE` lines, stored sealed with the panel key
  and shown back by name only. They reach `docker build` as BuildKit
  secrets through the `docker` process's environment, never its arguments,
  so nothing lands in the image or its history. A Dockerfile reads one as a
  file during one step:
  `RUN --mount=type=secret,id=NPM_TOKEN NPM_TOKEN=$(cat /run/secrets/NPM_TOKEN) npm ci`. Their values
  (4 characters or more) are masked in the deploy log and in a failed
  build's error. Saving the field replaces them all; empty keeps them.

Without a Dockerfile, Railpack plans with the build args' values and only
the secrets' names (a placeholder stands in for each value), then gets both
as BuildKit secrets. `RAILPACK_*` settings change the plan, so they go in
build args, not secrets. Stopping a build kills its whole process group, the
buildx plugin and git's ssh included.

### Build on a build server

A Git component can build on one of your servers instead of where it runs,
so a 512 MB panel deploys Git apps without building them. In the
component's Settings > Build server, pick the server and an image
repository such as `ghcr.io/acme/web` (no tag). The repository's registry
needs a login in Settings > Registries with push rights. A Developer can
pick any repository that login can write to, so save a login scoped to one
repository or namespace (a fine-grained token) rather than one for the whole
account.

A deploy then clones on the panel, builds on the build server (it only
needs Docker; Railpack plans on the panel), tags the image
`<repository>:<component>_<deployment>`, pushes it, and the server the
component runs on pulls it with the same login. The push logs in through a
throwaway Docker config in the panel's data directory, removed after the
push (and at the next start if the panel stopped mid-push), so the password
never lands on the build server. A deploy builds where it was queued to
build: one queued for a build server that was cleared since fails and asks
to deploy again. The build server keeps its build cache under 2 GB and drops
the pushed tag; the server that runs the component keeps the last three
tags for rollbacks. Pushed images stay in the registry: Roolify does not
delete them there. A server something builds on cannot be deleted until
those components build elsewhere.

CI enforces a RAM gate (`scripts/ram-gate.sh`): with five apps registered,
the panel must idle within 40 MiB and Caddy within 24 MiB.

## Updating

Open Settings > Update in the panel. It shows the newest release on the
panel's channel, the release notes of every release between the running
version and that one, and a pre-flight check. The Update button stays off
until every check passes:

- the panel runs under the systemd unit that `install.sh` writes, which
  restarts it and rolls it back;
- the last update has stayed up 90 seconds;
- no deploy is queued or running and no backup is running, since the
  restart would cut them short;
- the data folder has room for the database snapshot plus 256 MiB;
- the folder of the `roolify` binary is writable.

Then Roolify downloads the release, verifies its minisign signature against
the key embedded in the binary, checks that the signature's trusted comment
names the same tag (so an older signed release cannot pass as a newer one),
snapshots `roolify.db`, keeps the current
binary and config as `.prev`, swaps in the new ones and restarts. If the new
version fails to start, the `roolify-rollback.service` unit puts the
previous binary, config and database back.

**Channels.** *Stable*, the default, gets releases only. *Edge* also gets
pre-releases (`v0.4.0-rc.1`), which come out earlier and carry more risk.
Versions compare as semver, so `v0.4.0-rc.2` comes before `v0.4.0`. A panel
that moves from edge back to stable stays on its pre-release until a stable
release is newer.

**Automatic updates** are off by default. Turned on (Edit update settings),
the panel looks for a release on its channel every 6 hours and installs it
when the pre-flight passes; a check that fails waits for the next round and
is logged. A release that was installed and then rolled back is not tried
again automatically; the page says so, and the Update button still installs
it by hand.

The panel reads up to 300 releases, following the list's pages. When the
newest release has no signed build for the server's CPU yet, it offers the
newest one that has.

`ROOLIFY_RELEASES_API` points the panel at another releases list (the
GitHub API's `/repos/<owner>/<name>/releases` format). It replaces
`ROOLIFY_RELEASE_API` from v0.3.0 and earlier, which pointed at
`/releases/latest` and is no longer read: a panel that still has it set logs
a warning at start. Remove it, or set `ROOLIFY_RELEASES_API` to the list.

## Backups and restoring the panel

Add the backup storage in Settings, then set a schedule or run a backup
now, for the panel and for each app with data. A backup is a folder in the
storage, `roolify/<app>/<id>/`. The storage can be:

- an S3-compatible bucket (AWS S3, DigitalOcean Spaces, Backblaze B2, MinIO):
  endpoint URL, region, bucket, access key and secret key;
- an SFTP server: host (with `:port` when not 22), user and an optional
  folder. The panel makes an SSH key for it; add the public key Settings
  shows to the user's `~/.ssh/authorized_keys`. That key is sealed in the
  panel's database and is lost with the panel, so also authorize a key you
  keep yourself (or use S3): a disaster restore needs it. The server's host
  key is trusted on first use and pinned in root's `~/.ssh/known_hosts`. If
  the SFTP server is rebuilt, remove the old one with
  `sudo ssh-keygen -R '[host]:port'` (or `sudo ssh-keygen -R host` on port 22);
- a WebDAV server (Nextcloud, ownCloud, a NAS): URL, user, password and an
  optional folder. Use `https://`: Settings warns when the URL is `http://`
  outside a private network, since whoever reads the password can replace or
  delete your backups. WebDAV takes each file in one upload, so a file is
  stored as numbered parts of at most 8 MiB (`dump.000`, `dump.001`, ...); a
  missing or reordered part is refused on restore.

Every file is encrypted in the panel before it leaves, with AES-256-GCM
under a key derived from the recovery key. The storage only ever holds
ciphertext, and a backup that was changed, cut short or swapped is refused
on restore. Each file has a key of its own, derived with HKDF-SHA256 from
the recovery key and a random salt. Keep the recovery key: without it no
backup can be opened, and changing it is not supported yet. Backups made
before encryption (Roolify 0.3 and earlier) still restore.

### Restore drills

A backup is only proven once it restored. After a scheduled backup, every
30 days by default (set per backup job next to the schedule; 0 turns it
off), the panel restores the newest backup into a throwaway container and
checks it:

- Postgres, MySQL, MariaDB and MongoDB: a container of the component's own
  image, on the component's own server, with a password of its own, no
  network, one CPU and at most 512 MiB of memory (half the server's free
  memory when that is less). The dump loads (Postgres without owners and grants, whose roles
  live outside the dump), the drill counts the tables (databases for
  MongoDB), and the container goes with its volumes. The running component
  is not touched, and no component lock is taken.
- Other components: each volume tarball is read whole in a helper
  container with no network, and its files are counted.
- The panel: its backup opens as SQLite, passes `PRAGMA integrity_check`,
  and holds the panel's tables.

The backup section shows the last drill: passed or failed, when, and what
it found or why it failed. **Drill now** runs one at once. A failed drill
opens an alert (sent to the notification channels like any alert) until a
drill passes or drills are turned off; it is tried again after the next
backup. When the server has less free disk than twice the backup, the
drill is skipped and says so, with no alert, and is tried again after the
next backup. A drill's database gets at least 128 MiB: when the server
cannot spare twice that, the drill is skipped the same way. After three
skipped drills in a row, a warning alert says the server never has room
for one; it resolves when a drill runs. Drills run one at a time, in the
background, so a long one holds up no backup. A
throwaway container a panel restart left behind is removed when the panel
starts, on the panel host and on the server of the App whose drill was
cut short; a server out of reach then is cleaned before its next drill.

To move the panel to a new server:

1. Install Roolify on the new server with `install.sh`.
2. Stop the panel and load its environment:

   ```sh
   systemctl stop roolify
   set -a; . /etc/roolify/roolify.env; set +a
   ```

3. Restore from the storage. The secrets come from the environment so they
   stay out of the process list and shell history:

   ```sh
   read -rsp 'Bucket secret key: ' ROOLIFY_S3_SECRET; echo
   read -rsp 'Recovery key: ' ROOLIFY_RECOVERY_KEY; echo
   export ROOLIFY_S3_SECRET ROOLIFY_RECOVERY_KEY
   cd /var/lib/roolify
   roolify -e production task restore_panel \
     endpoint:https://s3.example.com region:us-east-1 bucket:my-bucket \
     access_key:<key id> [from:<backup id>] [force:true]
   ```

   `region` defaults to `us-east-1`. For SFTP add `kind:sftp`, give the host
   as `endpoint`, the user as `access_key`, the folder as `bucket` and
   `key_file:<path>` for your own private key that the server accepts (no
   `ROOLIFY_S3_SECRET`); the panel's own key went with the old panel. For
   WebDAV add `kind:webdav`, give the URL as `endpoint`, the user as
   `access_key`, the folder as `bucket`, and the password in
   `ROOLIFY_WEBDAV_PASSWORD` instead of `ROOLIFY_S3_SECRET`.
   Without `from`, the newest panel backup is used. A panel backup made
   before encryption needs `unencrypted:true`. Use it only for a backup you
   made with 0.3 or earlier: anyone with write access to the storage could
   plant a plaintext one, and one numbered after an encrypted backup is
   always refused. `force:true` is needed only if the new panel already has
   apps, tokens or a bucket. The replaced `roolify.db` and `secret.key` are kept
   beside the new ones with an `.old` suffix.

4. Start it again: `systemctl start roolify`.

### Opening a backup without a panel

`roolify backup decrypt` opens one backup file with the recovery key alone,
on any machine with the `roolify` binary. Copy the file out of the storage
keeping its path, so the command can read the name it was sealed under:

```sh
read -rsp 'Recovery key: ' ROOLIFY_RECOVERY_KEY; echo; export ROOLIFY_RECOVERY_KEY
roolify backup decrypt roolify/blog/12/dump --out blog.dump
```

Saved somewhere else, give that name with
`--name roolify/blog/12/dump`. For WebDAV parts, put `dump.000`,
`dump.001`, ... side by side and name `dump`. Without `--out`, the plaintext
goes to `<file>.decrypted`; an existing file is never written over, and
nothing is left behind when the file was changed or the key is wrong. A
Postgres dump then loads with `pg_restore`, a MySQL or MariaDB one with
`mysql`, a MongoDB one with `mongorestore --archive`, and a volume backup
is a `.tar.gz`.

## Importing a database dump

A database component's Settings tab has **Import a dump**, for a Developer
or an Admin. It loads a dump made elsewhere (Coolify, Heroku, Render, a
VPS) into the running database, inside its own container, the way a
restore does:

| Engine | Takes | Loaded with |
| --- | --- | --- |
| Postgres | a pg_dump custom-format dump (`-Fc`) | `pg_restore --single-transaction --clean --if-exists --no-owner --no-privileges` into `postgres` |
| Postgres | a plain SQL dump of one database | `psql --single-transaction -v ON_ERROR_STOP=1` into `postgres` |
| MySQL, MariaDB | a plain SQL dump | the `mysql` or `mariadb` client as root |
| MongoDB | a `mongodump --archive` | `mongorestore --archive --drop` |

Any of them can be gzipped. A Postgres import is one transaction: it
lands whole or not at all. A plain SQL dump runs as it is, so one that
sets owners needs those roles; dump with `--no-owner`, or use the
custom format, which skips owners and grants. A MySQL dump must name its
database (`mysqldump --databases app` or `--all-databases`). zip, xz,
bzip2, zstd, tar and other binary files are refused with what to use
instead; a plain SQL dump must be text (UTF-8, not UTF-16).

The dump comes from one of:

- **an upload**, from the drawer or `POST /api/apps/{slug}/import/upload`;
- **an https URL** on a public address. Every address the host resolves to
  must be public (no private, loopback, link-local or shared ones), the
  download connects only to the addresses checked, and a redirect is
  refused: give the final URL. A download that takes over 30 minutes is
  stopped. A presigned S3 link works; the panel shows and keeps only its
  host and path, never its query;
- **a file in the backup storage**, by its path: a dump you put there
  yourself. Roolify's own backups (anything under `roolify/`) are refused,
  and a sealed object is never decrypted by an import: use Restore for
  those, which checks who may restore what.

The file streams to the data dir, never whole in memory, and is refused
past 10 GiB, before and after unpacking; set `ROOLIFY_IMPORT_MAX_MB` in
`roolify.env` for another limit. The load holds the component as a
restore does, so no deploy, start, stop or restart, restore or second
import runs beside it. The Settings tab shows each import's steps while
it runs, and what failed and why. The log can quote a database's rows in
an error, so only a Developer or an Admin sees it. For a component on
another server, the file is fetched by the panel and loaded through that
server's Docker, as backups are.

## API

Create a token in Settings > API. The token is shown once and can be
revoked. Every call sends it as `Authorization: Bearer <token>`. Settings >
API shows each token's owner.

A token has a role, and acts with the lower of its role and its owner's.
It can also be limited to some projects when it is made: it then reaches
those projects only, and never more than its owner reaches. Lists leave
out the rest, and a call that names an App, component, deployment, backup
or project outside them answers `404` (over MCP, the tool text
`not found`).
Admin and Developer tokens read and change; a Viewer token, or any token of
a Viewer, only reads, and any change answers `403`. A token whose owner was
removed answers `401`, while 2FA is required a token whose owner has not
turned it on answers `403`, and resetting a member's 2FA revokes their tokens
(tokens with no owner, made before roles existed, are not touched).
Tokens made before roles existed are Admin tokens. The variables of an App
that runs an admin's unscreened Compose file answer `403` to a token that
is not Admin, as in the panel.

| Method | Path | Does |
| --- | --- | --- |
| `GET` | `/api/apps` | List components: slug, kind, domain, current deployment |
| `POST` | `/api/apps` | Create an App with no components yet from `{"name"}`, also its slug, and optionally `project` (a slug) and `environment`. Answers `201` with the App. Every component and database belongs to one |
| `POST` | `/api/components` | Add component `name` to App `app`, both required, from `{"image"}` or `{"git_url", "git_branch"}`. Also takes `port`, `domain`, `domains` (a list), `health_path`, `role`, `command` and `server`. `server` is an id from `/api/servers`, or 0 for the panel's host; without it, where the App's newest component runs. Its slug is `<app>-<name>`, or the App's when both names match. Answers `201` with the component; a Git SSH URL also gets a `deploy_key` to add to the repository. Compose stays in the panel. Deploy it next |
| `DELETE` | `/api/apps/{slug}` | Delete a component: containers, route, variables and history; its volumes stay. Its App goes with its last component, unless `?keep_app=true`. `422` while another component runs its image |
| `GET` | `/api/components` | List components with their App, role, image, domain and port; `?app=<App slug>` keeps one App's |
| `GET`, `PATCH` | `/api/components/{slug}` | Read a component, volumes included, or change its `image`, `git_url`, `git_branch`, `port`, `domain`, `domains`, `health_path`, `role` or `command`. A field left out stays, `""` (`0` for the port) clears it. Domains are served now, the rest on the next deploy. An image component cannot become a Git one, or the other way round |
| `GET`, `POST` | `/api/components/{slug}/volumes` | List a component's volumes, or add one from `{"name", "mount_path"}`; it mounts on the next deploy. `422` for a Compose component |
| `DELETE` | `/api/components/{slug}/volumes/{name}` | Stop mounting a volume from the next deploy on; its data stays in Docker |
| `POST` | `/api/databases` | Add a database to an App from `{"app", "name", "kind"}` (and `image` and `server`, as for a component) and queue its first deploy; answers `201` with the deploy id, a `connection_url` with `<password>` in place of the password, and `password_variable`, the variable that holds it. The password itself is never returned |
| `GET` | `/api/projects` | The projects, by slug and name, to pass as `project` when creating |
| `POST` | `/api/projects` | Create a project from `{"name"}`, and optionally `slug` (made from the name without it) and `description`; `201` with its `production` environment. `403` for a token limited to some projects |
| `GET`, `PATCH`, `DELETE` | `/api/projects/{slug}` | Read, change or delete a project. A field left out of the patch stays. `422` on delete while it has Apps, and for the default project |
| `GET`, `POST` | `/api/projects/{slug}/environments` | List a project's environments, or add one from `{"name"}` |
| `DELETE` | `/api/projects/{slug}/environments/{name}` | Delete an environment and its variables; `422` while it has Apps or is the project's only one |
| `GET`, `PUT` | `/api/projects/{slug}/environments/{name}/variables` | The names of the variables every App in the environment gets, or set one from `{"key", "value"}` |
| `DELETE` | `/api/projects/{slug}/environments/{name}/variables/{key}` | Remove one of them |
| `GET` | `/api/groups` | List Apps with their project, environment and component slugs |
| `GET`, `DELETE` | `/api/groups/{slug}` | Read an App, or delete it with its variables; `422` while it has components |
| `POST` | `/api/compose` | Keep an App as the `docker-compose.yml` in `{"compose"}` says, one component per service (see [From a docker-compose.yml](#from-a-docker-composeyml)). `variables` gives values for the `${NAME}`s it reads; `dry_run: true` answers the changes without making them |
| `POST` | `/api/apps/{slug}/link` | Write database `{"database"}`'s connection URL, password included, as a sealed variable of the component (`?app=true`: of its App), `DATABASE_URL` unless `variable` names another. The value is never returned and applies on the next deploy. Only a database of the same project; from another server the URL goes through its public port, and `422` says to open it when it is closed. A variable already set answers `409` unless `overwrite` is `true` |
| `GET` | `/api/servers` | The servers a component can run on: id, name, host, status, Swarm, base domain. One on none runs on the panel's host |
| `POST` | `/api/apps/{slug}/deploy` | Queue a deploy of a component; answers `202` with its id and URL |
| `POST` | `/api/apps/{slug}/deploy?all=true` | Deploy all for the App of that component (or of an App slug); answers `202` with `app_deployment.id` and the component deployment ids |
| `POST` | `/api/apps/{slug}/rollback` | Serve the last successful deploy before the live one again, without a rebuild, or `?deployment=<id>`; answers `202` with the new deployment and `from`. `422` when there is none or its image was pruned |
| `GET` | `/api/apps/{slug}/deployments` | A component's deploys, newest first, `?per_page=` (1 to 100, default 20) at a time from `?page=1`, with `has_more` and which one is `live` |
| `GET` | `/api/deployments/{id}` | Status, source, commit, image, error, times and logs |
| `POST` | `/api/deployments/{id}/cancel` | Cancel a queued deploy, or stop one still cloning or building |
| `GET` | `/api/apps/{slug}/variables` | A component's variable names. Values are never returned |
| `PUT` | `/api/apps/{slug}/variables` | Set one variable from `{"key", "value"}`; it applies on the next deploy |
| `DELETE` | `/api/apps/{slug}/variables/{key}` | Remove one variable; a key that does not exist also answers `200` with the current list |
| `PUT` | `/api/apps/{slug}/domain` | Serve a public component on `{"domain"}` now; the field is required and `""` removes it. As in the panel, the www/apex redirect moves with the domain (or turns off) and an uploaded certificate that does not name the new domain is removed; `notices` in the reply says which |
| `PUT` | `/api/apps/{slug}/domains` | Replace a public component's More domains with `{"domains": [...]}` and serve them now, checked as in its Settings; the field is required and `[]` removes them |
| `GET` | `/api/apps/{slug}/logs` | The last lines a component's running containers printed (`?lines=`, 1 to 1000, default 200), with `running`. Needs a Developer token; a job or a Swarm service answers `400` with why |
| `POST` | `/api/apps/{slug}/start`, `/stop`, `/restart` | Start, stop or restart a component's containers without a deploy. It runs in the background: `202` once started; `400` with why while a deploy or another action holds the component |
| `GET` | `/api/apps/{slug}/backups` | A component's backup schedule and its last ten backups, newest first |
| `POST` | `/api/apps/{slug}/backups` | Back up a component now; `202` once started, `422` without a bucket |
| `POST` | `/api/backups/{id}/restore` | Put a backup back into its component, replacing its data; answers once done. `409` while another restore of it runs |
| `POST` | `/api/apps/{slug}/import` | Import a dump into a database component from `{"url"}` (https, public addresses only) or `{"key"}` (a file in the backup storage); answers `202` with the import's id and URL |
| `POST` | `/api/apps/{slug}/import/upload` | The same, with the dump as the request body |
| `GET` | `/api/imports/{id}` | An import's status, error and log. Needs a Developer token |
| `POST` | `/api/import-plans` | Read another platform from `{"source", ...}` (see [Moving to Roolify](#moving-to-roolify)) and answer the plan: its `id`, the `items` to pick by `key` (an earlier import's are marked `imported`), what is `skipped` and why, and for Coolify the `adoptable` databases (`key`, `server`). With `"server"` (an id) a Coolify read keeps the Apps' sslip.io names for that server as domains. Makes nothing. Needs an Admin token that reaches every project |
| `POST` | `/api/import-plans/{plan}/apply` | Make the plan's items named in `{"keys": [...]}`, on `"server"` (an id) or this server, once; keys also listed in `"adopt"` are adopted in place instead of made. Each item goes in the App its `app` names in the plan, or the one `"apps"` gives its key (`{"<key>": "shop"}`): one that exists, or a new one. Each outcome is `made`, `already` or `failed` with its `problem`. Only the token owner that read the plan applies it, within 30 minutes |
| `POST` | `/api/mcp` | The MCP server, below |
| `GET` | `/api/openapi.json` | This API as an OpenAPI 3.1 document, built from the same table that routes the calls. Needs no token |

The variable calls take `?app=true` to reach the App's variables, which
every component of the App gets, instead of the component's own. An App
slug that is not also a component slug reaches the App's variables without
it. Errors answer `{"error": "..."}` with `400`, `401`, `403`, `404`,
`409`, `415` or `422`, including a body that is not the JSON a call
expects; the calls that create or change something from a form's fields also answer `errors`, the same
reasons by field. Their bodies refuse fields they do not know, so a typo
never drops a setting. A
failure inside the panel (database, Docker, Caddy) answers `500` with
`{"error": "internal error"}`, and over MCP the tool text `internal error`;
the cause goes to the panel's log only.

```sh
curl -X POST -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"name":"blog"}' \
  https://panel.example.com/api/apps
# {"app":{"slug":"blog","name":"blog","project":"default"}}

curl -X POST -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"app":"blog","name":"blog","image":"ghcr.io/acme/blog:1","port":8080,"domain":"blog.example.com"}' \
  https://panel.example.com/api/components
# {"component":{"slug":"blog","app":"blog","url":"https://blog.example.com",...}}

curl -X POST -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  https://panel.example.com/api/apps/blog/deploy
# {"deployment":{"id":42,"url":"/api/deployments/42"}}

curl -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  https://panel.example.com/api/deployments/42

curl -X POST -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  https://panel.example.com/api/deployments/42/cancel
# {"deployment":{"id":42,"status":"cancelled"}}, or 409 past its build

curl -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  "https://panel.example.com/api/components?app=shop"
# {"components":[{"slug":"shop-web","name":"web","app":"shop","role":"public",
#   "kind":"image","image":"ghcr.io/acme/shop:1","domain":"shop.example.com",
#   "port":8080,"current_deployment_id":41}, ...]}

curl -X PUT -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"key":"DATABASE_URL","value":"postgres://app:pw@shop-db/app"}' \
  https://panel.example.com/api/apps/shop-web/variables
# {"variables":["DATABASE_URL"]}

curl -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  "https://panel.example.com/api/apps/shop/variables?app=true"
# {"variables":["SECRET_KEY_BASE","SMTP_HOST"]}

curl -X DELETE -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  https://panel.example.com/api/apps/shop-web/variables/DATABASE_URL
# {"variables":[]}

curl -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  "https://panel.example.com/api/apps/shop-web/logs?lines=100"
# {"component":"shop-web","running":true,"lines":[{"at":"2026-12-06T10:00:00Z",
#   "stream":"stdout","text":"listening on :8080"}, ...]}

curl -X POST -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  https://panel.example.com/api/apps/shop-web/restart
# {"component":{"slug":"shop-web","action":"restart"}}    (also /start and /stop)

curl -X PUT -H "Authorization: Bearer $ROOLIFY_TOKEN" \
  -H "Content-Type: application/json" -d '{"domain":"shop.example.com"}' \
  https://panel.example.com/api/apps/shop-web/domain
# {"component":{"slug":"shop-web","domain":"shop.example.com","url":"https://shop.example.com"}}

curl -X POST -H "Authorization: Bearer $ROOLIFY_TOKEN" --data-binary @app.dump.gz \
  https://panel.example.com/api/apps/shop-db/import/upload
# {"import":{"id":7,"url":"/api/imports/7"}}
```

### MCP server

`/api/mcp` lets an AI agent work the panel: list Apps, components and
servers, create Apps and add components (from an image or Git) and
databases to them, deploy, roll
back or cancel a deploy, read a deploy's status and logs, read what a
component prints, start, stop or restart it, set variables, domains and More
domains, back up, restore, import a database dump, import Apps from another
platform and delete. It speaks MCP over Streamable HTTP and
takes the same token. Each tool calls one endpoint above, and an API error
comes back as the tool's text. A Viewer token only sees the read tools, and
not `get_logs` or `get_import`. Send one JSON-RPC message per request: batches answer
`-32600`. The server answers with JSON and opens no event stream, and it
refuses a browser request whose `Origin` is another site.

The tools that destroy, interrupt or make many things at once
(`delete_component`, `delete_variable`, `rollback`, `restore_backup`,
`import_dump`, `import_apply`, `adopt_database`, `import_copy` and `stop`,
and `link_database` with
`overwrite: true`) carry MCP's `destructiveHint` and do nothing until
called with `confirm: true`: without it they answer, as an
error, what they would do, so the agent can ask you first. The REST calls
take no `confirm`.

| Tool | Endpoint |
| --- | --- |
| `list_apps` | `GET /api/apps` |
| `list_components` | `GET /api/components` |
| `get_component` | `GET /api/components/{slug}` |
| `update_component` | `PATCH /api/components/{slug}` |
| `add_volume` | `POST /api/components/{slug}/volumes` |
| `list_servers` | `GET /api/servers` |
| `create_app` | `POST /api/apps` |
| `create_component` | `POST /api/components` |
| `create_database` | `POST /api/databases` |
| `list_projects` | `GET /api/projects` |
| `create_project` | `POST /api/projects` |
| `create_environment` | `POST /api/projects/{slug}/environments` |
| `apply_compose` | `POST /api/compose` |
| `link_database` (confirm to overwrite) | `POST /api/apps/{slug}/link` |
| `list_deployments` | `GET /api/apps/{slug}/deployments` |
| `delete_component` (confirm) | `DELETE /api/apps/{slug}` |
| `deploy` | `POST /api/apps/{slug}/deploy` |
| `rollback` (confirm) | `POST /api/apps/{slug}/rollback` |
| `get_deployment` | `GET /api/deployments/{id}` |
| `cancel_deployment` | `POST /api/deployments/{id}/cancel` |
| `list_variables` | `GET /api/apps/{slug}/variables` |
| `set_variable` | `PUT /api/apps/{slug}/variables` |
| `delete_variable` (confirm) | `DELETE /api/apps/{slug}/variables/{key}` |
| `set_domain` | `PUT /api/apps/{slug}/domain` |
| `set_domains` | `PUT /api/apps/{slug}/domains` |
| `get_logs` | `GET /api/apps/{slug}/logs` |
| `start`, `stop` (confirm), `restart` | `POST /api/apps/{slug}/start` (`/stop`, `/restart`) |
| `list_backups` | `GET /api/apps/{slug}/backups` |
| `backup_now` | `POST /api/apps/{slug}/backups` |
| `restore_backup` (confirm) | `POST /api/backups/{id}/restore` |
| `import_dump` (confirm) | `POST /api/apps/{slug}/import` (a URL or a file in the backup storage) |
| `get_import` | `GET /api/imports/{id}` |
| `import_plan` | `POST /api/import-plans` |
| `import_apply` (confirm) | `POST /api/import-plans/{plan}/apply` |
| `adopt_candidates` | `GET /api/adopt-candidates` |
| `adopt_database` (confirm) | `POST /api/adoptions` |
| `import_copy` (confirm) | `POST /api/import-copies` |
| `coolify_leftovers` | `POST /api/coolify-leftovers` |

Register it in Claude Code:

```sh
claude mcp add --transport http roolify https://panel.example.com/api/mcp \
  --header "Authorization: Bearer $ROOLIFY_TOKEN"
```

Or in a client that reads an `mcpServers` JSON file, such as Cursor:

```json
{
  "mcpServers": {
    "roolify": {
      "type": "http",
      "url": "https://panel.example.com/api/mcp",
      "headers": { "Authorization": "Bearer rlf_..." }
    }
  }
}
```

### CLI

The `roolify` binary is also a client for that API, from any machine:

```sh
roolify login https://panel.example.com   # asks for the token; saves both
roolify apps                              # slug, kind, domain, current deployment
roolify deploy blog --wait                # prints the logs until the deploy ends
roolify deploy blog --all                 # deploys every component of the App blog is in
roolify up --plan                         # what ./docker-compose.yml would change
roolify up --env-file prod.env --wait     # applies it and waits for the deploys
roolify logs 42                           # status and logs of deployment 42
roolify logs blog -n 100                  # the last 100 lines blog's containers printed
roolify logs blog --follow                # then each new line, until blog's containers stop
roolify logs 42 --follow                  # deployment 42's logs as they come, until it ends
roolify restart blog                      # also `roolify stop blog`, `roolify start blog`
roolify backup decrypt roolify/blog/12/dump  # no panel needed; see "Opening a backup without a panel"
```

`login` checks the token, then writes the URL and token to
`~/.config/roolify/config.json` (or `$XDG_CONFIG_HOME/roolify/`), readable
by you only. It reads the token from `ROOLIFY_TOKEN` or stdin when set,
else prompts. In CI, skip `login`: with `ROOLIFY_URL` and `ROOLIFY_TOKEN`
set, a deploy is one command. `deploy --wait` exits non-zero when a
deployment fails and names the ids to pass to `roolify logs`; it gives up
after `--timeout` seconds (default 1800), while the deploy goes on.
`logs` exits non-zero when the deployment failed. `logs --follow` (`-f`)
asks the panel every 2 seconds: for a deployment it stops when the
deployment ends, exiting non-zero unless it succeeded; for a component it
prints each line once and stops when its containers stop. Every command exits
non-zero when the call fails. The CLI never follows a redirect: if an
`http://` URL redirects to `https://`, it says so and asks you to log in
with the new URL.

## Development

Roolify is a [Loco](https://loco.rs) app. Read `AGENTS.md` and
`.claude/skills/loco/` before changing code.

Prerequisites: a stable Rust toolchain, and Docker for the integration tests.

Before you push, run the same gates as CI:

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests that need Docker are `#[ignore]`d. On Linux, as root (they create
`/run/roolify` and bind Caddy to ports 80 and 443):

```sh
sudo -E env "PATH=$PATH" cargo test --test engine_docker --test e2e -- --ignored --test-threads=1
```

The catalog smoke test starts a tested template, checks it answers HTTP and
stays under 150 MiB. CI runs it for the 15 templates in `TESTED`
(`src/catalog.rs`):

```sh
SMOKE=uptime-kuma cargo test --test smoke_templates -- --ignored --nocapture
```

To run the whole stack (panel, Caddy and apps) on a Docker host the way
production runs it, including Docker Desktop on macOS:

```sh
scripts/dev-stack.sh up
ROOLIFY_ADMIN_PASSWORD=... scripts/dev-stack.sh admin you@example.com
# open http://127-0-0-1.sslip.io
scripts/dev-stack.sh logs
scripts/dev-stack.sh down
```

## Releasing

1. Bump `version` in `Cargo.toml`.
2. Push a tag that matches it. The release workflow fails if they differ.
   - `vX.Y.Z` is a **stable** release: panels on either channel get it, and
     `releases/latest` (what `install.sh` installs) points at it.
   - `vX.Y.Z-rc.N` (any tag with a hyphen, so a semver pre-release) is an
     **edge** release: the workflow publishes it as a GitHub pre-release,
     which only panels on the edge channel see. To install one on a new
     server, set `ROOLIFY_VERSION` to its tag.

GitHub's pre-release flag decides the channel; promote or demote a release
by editing that flag on GitHub.

The workflow builds static musl binaries for x86_64 and aarch64, packs each
with `scripts/package-release.sh`, signs them with minisign, and publishes
them with `install.sh` as a GitHub release. It needs the
`MINISIGN_SECRET_KEY` repository secret. The matching public key is
`packaging/minisign.pub`; it is also embedded in the binary and in
`install.sh`.

## Security

Report a vulnerability privately through GitHub, never in a public issue.
[SECURITY.md](SECURITY.md) has the steps and our promise: within 72 hours
of a report of a confirmed critical or high severity issue, a fixed release,
or, when a fix takes longer, a published workaround and a date.

## What stays free

Everything Roolify does today is free, and it stays free. That covers every
feature in this README, including sign in with SSO, the audit log, backups,
remote servers, the imports and the API. A feature that ships in a free
release never moves behind a payment later.

Roolify stays under Apache-2.0. If paid things ever arrive, they will be new
and separate from the panel you host yourself, such as a panel we host for
you or hands-on help with a migration. The self-hosted panel stays complete.

## Credits and license

Roolify is licensed under the [Apache License 2.0](LICENSE).

The service catalog bundles the compose templates and app logos from
[Coolify](https://github.com/coollabsio/coolify) (Apache-2.0), vendored at
the commit in `assets/catalog/COOLIFY_COMMIT`. Each logo belongs to its
project. Roolify is built on [Loco](https://loco.rs) (Apache-2.0). See
[NOTICE](NOTICE).
