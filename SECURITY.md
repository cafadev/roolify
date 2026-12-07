# Security policy

Roolify runs with root-level access to your servers: Docker, Caddy, SSH keys
and every App's secrets. We treat a security report as the most urgent work
there is.

## Reporting a vulnerability

Report it privately through GitHub:
**[Report a vulnerability](https://github.com/cafadev/roolify/security/advisories/new)**
(the repository's Security tab, then "Report a vulnerability").

Do not open a public issue, pull request or discussion for a vulnerability.

Include what you can of:

- the Roolify version (Admins see it in Settings) and how it was installed;
- what an attacker needs first (network access, a Viewer account, a
  Developer account, a token);
- the steps to reproduce, or a proof of concept;
- what they get: data read, a command run, a role gained.

## What we promise

| When | What |
| --- | --- |
| 24 hours | We confirm we received the report. |
| 72 hours | A fixed release for a confirmed critical or high severity issue, or, when a fix takes longer, a published workaround and a date. |
| 14 days | A fix for a confirmed medium or low severity issue. |

The clock starts when the report arrives. We tell you the severity we
assessed and keep you posted until the fix ships.

After the fix ships we publish a GitHub security advisory, with a CVE when
one applies, and credit you by name unless you ask us not to. Please give us
until the fixed release is out before you publish anything.

## Supported versions

Only the latest release gets security fixes. Settings > Update installs it
with a signature check and rolls back if the new version does not start.

## Scope

In scope: the panel (web UI, JSON API, MCP server, CLI), the installer
(`install.sh`), the self-update, backups and restores, and what the panel
runs on your servers (Docker commands, Caddy configuration, SSH).

Out of scope: the Apps you deploy and their images, the catalog templates'
upstream software, and attacks that need root on the server already.

## Safe harbor

We will not take legal action against research done in good faith that
stays within this policy: test only your own installation, do not access or
change other people's data, and do not degrade a service for others.
