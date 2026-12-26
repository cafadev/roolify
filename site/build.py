#!/usr/bin/env python3
"""Write the site from one template and one set of strings per language.

Run `python3 site/build.py` after changing copy or markup. The home and the
guide pages are committed, so they serve with no build step. The pages under
`en/services/` and the logos they use are not committed: they are written
from `services.json` and `assets/catalog/logos` on every run, so a deploy
runs this script first.

`services.json` lists what Roolify installs. Refresh it when the catalog
changes: `cargo run --example catalog_json > site/services.json`.
"""
import html
import json
import re
import shutil
from pathlib import Path

from pages import MCP_ADD as MCP, MCP_COUNT, MCP_TOOLS, PAGES

# The public origin. The domain is not chosen yet: change it here only.
ORIGIN = "https://roolify.evoheim.com"
REPO = "https://github.com/cafadev/roolify"
INSTALL = "curl -fsSL https://github.com/cafadev/roolify/releases/latest/download/install.sh | sudo bash"
# The house look. Pin the tag: `@main` would move the site without notice.
DS = "https://cdn.jsdelivr.net/gh/cafadev/evoheim-design-system@v2.0.0/evoheim.css"
MARK = '<svg viewBox="0 0 24 24" aria-hidden="true"><rect width="24" height="24" fill="currentColor"/><path d="M8 18V6h4.6a3.6 3.6 0 0 1 1 7.06L16.4 18h-2.5l-2.6-4.7h-1.1V18zm2.2-6.7h2.3a1.6 1.6 0 0 0 0-3.2h-2.3z" fill="var(--evh-page)"/></svg>'
HERE = Path(__file__).parent
SERVICES = json.loads((HERE / "services.json").read_text(encoding="utf-8"))
LOGOS = HERE.parent / "assets" / "catalog" / "logos"

T = {
    "en": {
        "title": "Roolify | Lightweight self-hosted PaaS, Coolify alternative",
        "desc": "Open-source PaaS in one Rust binary: Git and Docker deploys, databases, backups and HTTPS on a $4 server. Move over from Coolify one domain at a time.",
        "skip": "Skip to content",
        "nav": [("#move", "Move from Coolify"), ("#features", "Features"), ("#agents", "API and MCP"), ("#server", "Server size"), ("#faq", "FAQ")],
        "nav_label": "Sections",
        "lang_label": "Language",
        "eyebrow": "Open source under Apache-2.0",
        "h1": "The self-hosted PaaS that fits on a $4 server",
        "sub": "Roolify deploys your Git repos, Docker images and databases, with HTTPS and backups included. The panel is a single Rust binary that idles at about 12 to 28 MiB, so a 512 MiB server keeps its memory for your apps.",
        "install_label": "Install on a fresh Ubuntu or Debian server, as root",
        "copy": "Copy",
        "copied": "Copied",
        "cta": "Install in about a minute",
        "cta2": "View on GitHub",
        "shot_alt": "The Roolify panel listing four Apps of a project, all up: a Redis cache, a Postgres database and two web Apps with their HTTPS addresses.",
        "shot_cap": "The panel, as it runs on a rehearsal server. Hostnames changed to example.com.",
        "proof_h": "Measured on a $4 droplet",
        "proof": [("12–28", "MiB", "Panel memory at rest"), ("68", "s", "Install, start to login"), ("6", "s", "Deploy a 100 MB image, pull included"), ("324", "", "One-click services")],
        "proof_note": "DigitalOcean Basic, 512 MiB, 1 vCPU, Ubuntu 24.04, Roolify 0.9.0. One run each, on 2026-12-21.",
        "proof_link": "Read how it was measured",
        "meter_server": "Server memory",
        "meter_label": "The panel's share of a 512 MiB server: at most 28 MiB",
        "move_h": "Leave Coolify one domain at a time",
        "move_p": "Most migrations ask for a weekend and a prayer. Roolify takes ports 80 and 443 from Coolify's proxy and keeps forwarding every domain to it. You move one domain, check it, and send it back if something is off.",
        "terms_h": "Three terms the diagram uses",
        "terms": [("Ports 80 and 443", "Where visitors arrive. One proxy on the server holds them."), ("Coolify's proxy", "The Traefik container Coolify runs. It answers your domains today."), ("Roolify's Caddy", "The proxy Roolify runs. It can answer a domain or forward it to Coolify's.")],
        "dia_label": "Who holds the ports and who answers each domain, step by step",
        "dia_ports": "Ports 80 and 443",
        "dia_c": "Coolify",
        "dia_r": "Roolify",
        "dia_via": "through Caddy",
        "steps": [
            ("Import", "Roolify reads Coolify over its API and creates your Apps and databases. Nothing changes for visitors: Coolify still answers both domains."),
            ("Hand over the ports", "Roolify's Caddy takes ports 80 and 443 and forwards every listed domain to Coolify's proxy. Visitors see the same site."),
            ("Serve one domain", "Deploy the App in Roolify, then serve shop.example.com from it. api.example.com stays on Coolify."),
            ("Send it back if you need to", "One click sends the domain back to Coolify. Restore gives the ports back and leaves the server as it was."),
        ],
        "prev": "Previous",
        "next": "Next",
        "step_of": "Step {n} of 4",
        "move_also": "It also imports from Dokploy, CapRover and Dokku, and from the files of a Heroku, Render, Fly.io or Railway repo. Databases can be adopted in place, without a dump.",
        "move_link": "Read the migration guide",
        "feat_h": "What you already used in Coolify and Dokploy",
        "groups": [
            ("Deploy", [("Git push", "Build with Railpack or your Dockerfile on every push from GitHub, GitLab, Gitea or Forgejo."), ("Docker images and Compose", "Run any image, public or private, or bring your own compose file."), ("Pull request previews", "Each pull request gets its own copy of the App, removed when it closes.")]),
            ("Data", [("Eight database engines", "Postgres, MySQL, MariaDB, MongoDB, Redis, KeyDB, Dragonfly and ClickHouse."), ("Backups to S3", "Scheduled dumps and volume backups, with optional encryption."), ("Restore drills", "Roolify restores a backup into a scratch database to prove it opens.")]),
            ("Network", [("HTTPS without setup", "Caddy gets and renews a certificate for every domain."), ("Several domains per App", "Up to 20 more domains or paths on one component, such as example.com/api."), ("Cloudflare Tunnel", "Serve an App with no open ports on the server.")]),
        ],
        "feat_more": "Also: scheduled jobs, team roles with 2FA and SSO, a container terminal, remote servers over SSH, Docker Swarm, metrics, alerts and an audit log.",
        "feat_link": "See every feature in the README",
        "agents_h": "Your agent can deploy too",
        "agents_p": "Everything the panel does is also a JSON API, a CLI and an MCP server. Claude Code, Cursor or any MCP client can create an App, set its variables, deploy it and read the logs. Destructive tools do nothing until you confirm.",
        "agents_code": "Register the panel in Claude Code",
        "agents_tools": f"Some of the {MCP_COUNT} tools",
        "agents_link": "Read the API reference",
        "agents_guide": "See every tool and how to connect",
        "server_h": "What server do you need?",
        "server_p": "The panel fits anywhere. What sizes the server is building from Git.",
        "server_cols": ("Use", "Memory", "Disk"),
        "server_rows": [("Run apps, databases and Compose services; deploy Docker images", "512 MB", "10 GB"), ("Also build apps from Git", "1 GB", "25 GB")],
        "server_note": "On a 512 MB server, let CI build the image and have Roolify run it.",
        "faq_h": "Questions people ask first",
        "faq": [
            ("Is Roolify free?", "Yes. Roolify is open source under Apache-2.0 and has no paid plan. You pay only for the server you run it on."),
            ("Will it stay free?", "Yes. Every feature that is free today stays free, including SSO, the audit log and backups. If paid things ever arrive, they will be new and separate, such as a panel we host for you. The panel you host yourself stays complete."),
            ("How is it different from Coolify and Dokploy?", "It covers the features most people use from both, in one Rust binary with SQLite. The panel idles at about 12 to 28 MiB on a 512 MiB server. It also imports your Apps and databases from either one."),
            ("Can I go back to Coolify after moving?", "Yes. Each domain goes back to Coolify with one click, and Restore gives ports 80 and 443 back to Coolify's proxy."),
            ("What server do I need?", "512 MB of memory and 10 GB of disk run apps, databases and Docker images. Building from Git on the server needs 1 GB and 25 GB."),
            ("Is 0.9 ready for production?", "Roolify is young: its first release was in December 2026 and it has not reached 1.0. Every release passes about 900 automated tests and a memory gate. Start with a spare server or a non-critical App, and turn on S3 backups."),
        ],
        "end_h": "Try it on the smallest server you have",
        "end_p": "One command, about a minute, and the panel asks for your admin password in the terminal.",
        "foot": "Roolify is open source under Apache-2.0.",
        "foot_links": [("README", REPO + "#readme"), ("Releases", REPO + "/releases"), ("Security", REPO + "/blob/main/SECURITY.md")],
        "more_label": "Guides",
        "services_nav": "Services",
        "services_link": "Browse the 324 services",
        "other": ("es", "Español"),
    },
    "es": {
        "title": "Roolify | PaaS self-hosted ligero, alternativa a Coolify",
        "desc": "PaaS open source en un solo binario de Rust: deploys desde Git y Docker, bases de datos, backups y HTTPS en un servidor de $4. Sal de Coolify dominio por dominio.",
        "skip": "Ir al contenido",
        "nav": [("#move", "Salir de Coolify"), ("#features", "Funciones"), ("#agents", "API y MCP"), ("#server", "Servidor"), ("#faq", "Preguntas")],
        "nav_label": "Secciones",
        "lang_label": "Idioma",
        "eyebrow": "Open source bajo Apache-2.0",
        "h1": "El PaaS self-hosted que cabe en un servidor de $4",
        "sub": "Roolify hace deploy de tus repos de Git, tus imágenes Docker y tus bases de datos, con HTTPS y backups incluidos. El panel es un único binario en Rust que en reposo ocupa entre 12 y 28 MiB, así que un servidor de 512 MiB guarda su memoria para tus apps.",
        "install_label": "Instálalo en un servidor Ubuntu o Debian nuevo, como root",
        "copy": "Copiar",
        "copied": "Copiado",
        "cta": "Instalar en cerca de un minuto",
        "cta2": "Ver en GitHub",
        "shot_alt": "El panel de Roolify con las cuatro Apps de un proyecto, todas activas: un cache Redis, una base de datos Postgres y dos Apps web con su dirección HTTPS.",
        "shot_cap": "El panel, tal como corre en un servidor de ensayo. Los hostnames se cambiaron a example.com.",
        "proof_h": "Medido en un droplet de $4",
        "proof": [("12–28", "MiB", "Memoria del panel en reposo"), ("68", "s", "Instalación, de cero al login"), ("6", "s", "Deploy de una imagen de 100 MB, con su descarga"), ("324", "", "Servicios en un clic")],
        "proof_note": "DigitalOcean Basic, 512 MiB, 1 vCPU, Ubuntu 24.04. El método está en el README.",
        "proof_link": "Lee cómo se midió",
        "meter_server": "Memoria del servidor",
        "meter_label": "La parte del panel en un servidor de 512 MiB: como máximo 28 MiB",
        "move_h": "Sal de Coolify dominio por dominio",
        "move_p": "Casi toda migración pide un fin de semana y algo de fe. Roolify toma los puertos 80 y 443 del proxy de Coolify y le sigue enviando cada dominio. Mueves un dominio, lo compruebas y lo devuelves si algo falla.",
        "terms_h": "Tres términos que usa el diagrama",
        "terms": [("Puertos 80 y 443", "Por donde llegan los visitantes. Un solo proxy del servidor los tiene."), ("Proxy de Coolify", "El contenedor de Traefik que corre Coolify. Hoy responde tus dominios."), ("Caddy de Roolify", "El proxy que corre Roolify. Responde un dominio o lo reenvía al de Coolify.")],
        "dia_label": "Quién tiene los puertos y quién responde cada dominio, paso a paso",
        "dia_ports": "Puertos 80 y 443",
        "dia_c": "Coolify",
        "dia_r": "Roolify",
        "dia_via": "a través de Caddy",
        "steps": [
            ("Importa", "Roolify lee Coolify por su API y crea tus Apps y bases de datos. Para los visitantes nada cambia: Coolify sigue respondiendo los dos dominios."),
            ("Entrega los puertos", "El Caddy de Roolify toma los puertos 80 y 443 y reenvía cada dominio listado al proxy de Coolify. Los visitantes ven el mismo sitio."),
            ("Sirve un dominio", "Haz deploy de la App en Roolify y sirve shop.example.com desde ahí. api.example.com se queda en Coolify."),
            ("Devuélvelo si hace falta", "Un clic devuelve el dominio a Coolify. Restore regresa los puertos y deja el servidor como estaba."),
        ],
        "prev": "Anterior",
        "next": "Siguiente",
        "step_of": "Paso {n} de 4",
        "move_also": "También importa desde Dokploy, CapRover y Dokku, y desde los archivos de un repo de Heroku, Render, Fly.io o Railway. Las bases de datos se pueden adoptar en su sitio, sin dump.",
        "move_link": "Lee la guía de migración",
        "feat_h": "Lo que ya usabas en Coolify y Dokploy",
        "groups": [
            ("Deploy", [("Push a Git", "Build con Railpack o con tu Dockerfile en cada push desde GitHub, GitLab, Gitea o Forgejo."), ("Imágenes Docker y Compose", "Corre cualquier imagen, pública o privada, o trae tu archivo compose."), ("Previews por pull request", "Cada pull request tiene su copia de la App, que se borra al cerrarlo.")]),
            ("Datos", [("Ocho motores de base de datos", "Postgres, MySQL, MariaDB, MongoDB, Redis, KeyDB, Dragonfly y ClickHouse."), ("Backups a S3", "Dumps y backups de volúmenes programados, con cifrado opcional."), ("Pruebas de restore", "Roolify restaura un backup en una base de datos temporal para probar que abre.")]),
            ("Red", [("HTTPS sin configurar nada", "Caddy pide y renueva un certificado para cada dominio."), ("Varios dominios por App", "Hasta 20 dominios o rutas más en un componente, como example.com/api."), ("Cloudflare Tunnel", "Sirve una App sin abrir puertos en el servidor.")]),
        ],
        "feat_more": "Además: jobs programados, roles de equipo con 2FA y SSO, terminal del contenedor, servidores remotos por SSH, Docker Swarm, métricas, alertas y registro de auditoría.",
        "feat_link": "Mira todas las funciones en el README",
        "agents_h": "Tu agente también hace deploy",
        "agents_p": "Todo lo que hace el panel existe también como API JSON, CLI y servidor MCP. Claude Code, Cursor o cualquier cliente MCP puede crear una App, definir sus variables, hacer deploy y leer los logs. Las tools destructivas no hacen nada hasta que confirmas.",
        "agents_code": "Registra el panel en Claude Code",
        "agents_tools": f"Algunas de las {MCP_COUNT} tools",
        "agents_link": "Lee la referencia de la API",
        "agents_guide": "Mira cada tool y cómo conectarte",
        "server_h": "¿Qué servidor necesitas?",
        "server_p": "El panel cabe en cualquier parte. Lo que define el tamaño del servidor es hacer build desde Git.",
        "server_cols": ("Uso", "Memoria", "Disco"),
        "server_rows": [("Correr apps, bases de datos y servicios Compose; deploy de imágenes Docker", "512 MB", "10 GB"), ("Además, build de apps desde Git", "1 GB", "25 GB")],
        "server_note": "En un servidor de 512 MB, deja que tu CI haga el build de la imagen y que Roolify la corra.",
        "faq_h": "Lo primero que la gente pregunta",
        "faq": [
            ("¿Roolify es gratis?", "Sí. Roolify es open source con licencia Apache-2.0 y no tiene plan de pago. Solo pagas el servidor donde lo corres."),
            ("¿Va a seguir siendo gratis?", "Sí. Toda función que hoy es gratis sigue gratis, incluidos SSO, el audit log y los backups. Si algún día hay algo de pago, será nuevo y aparte, como un panel que hospedemos por ti. El panel que hospedas tú sigue completo."),
            ("¿En qué se diferencia de Coolify y Dokploy?", "Cubre las funciones que más se usan de los dos, en un solo binario de Rust con SQLite. El panel ocupa entre 12 y 28 MiB en reposo en un servidor de 512 MiB. Además importa tus Apps y bases de datos desde cualquiera de los dos."),
            ("¿Puedo volver a Coolify después de migrar?", "Sí. Cada dominio vuelve a Coolify con un clic, y Restore devuelve los puertos 80 y 443 al proxy de Coolify."),
            ("¿Qué servidor necesito?", "Con 512 MB de memoria y 10 GB de disco corres apps, bases de datos e imágenes Docker. Para hacer build desde Git en el servidor hacen falta 1 GB y 25 GB."),
            ("¿La 0.9 sirve para producción?", "Roolify es joven: su primer release salió en diciembre de 2026 y todavía no llega a la 1.0. Cada release pasa unos 900 tests automáticos y un límite de memoria. Empieza con un servidor de sobra o una App no crítica, y activa los backups a S3."),
        ],
        "end_h": "Pruébalo en el servidor más pequeño que tengas",
        "end_p": "Un comando, cerca de un minuto, y el panel te pide la contraseña de admin en la terminal.",
        "foot": "Roolify es open source con licencia Apache-2.0.",
        "foot_links": [("README", REPO + "#readme"), ("Releases", REPO + "/releases"), ("Seguridad", REPO + "/blob/main/SECURITY.md")],
        "more_label": "Guías",
        "services_nav": "Servicios",
        "services_link": "Mira los 324 servicios (en inglés)",
        "other": ("en", "English"),
    },
}

TOOLS = ["create_app", "deploy", "rollback", "set_variable", "set_domains", "get_logs", "backup_now", "import_plan"]
# Who holds the ports, then who answers shop and api, at each step: c or r.
STATES = ["ccc", "rcc", "rrc", "rcc"]


def e(s):
    return html.escape(s, quote=True)


def command(lang, t, ident):
    return f"""<div class="cmd">
        <pre id="{ident}"><code>{e(INSTALL)}</code></pre>
        <button class="evh-btn evh-btn--sm" type="button" data-copy="{ident}" data-done="{e(t['copied'])}">{e(t['copy'])}</button>
      </div>"""


def track(name, key, t, mono=True):
    cls = ' class="evh-mono"' if mono else ""
    return f"""<div class="trk" data-k="{key}">
          <span{cls}>{e(name)}</span>
          <span class="lane"><i></i></span>
        </div>"""


def shell(lang, paths, title, desc, og_title, main, ld):
    """One document. `paths` maps each language to this page's path under the origin."""
    t = T[lang]
    path = paths[lang]
    pre = "../" * path.count("/")
    url = f"{ORIGIN}/{path}"
    other, other_name = t["other"]
    alts = "".join(f'<link rel="alternate" hreflang="{l}" href="{ORIGIN}/{p}">\n' for l, p in paths.items())
    other_path = paths.get(other, other + "/")
    nav = "".join(f'<a href="{pre}{lang}/{h}">{e(n)}</a>' for h, n in t["nav"])
    more = f'<a href="{pre}en/services/">{e(t["services_nav"])}</a>' + "".join(f'<a href="{pre}{p["path"][lang]}">{e(p[lang]["nav"])}</a>' for p in PAGES)
    foot = "".join(f'<a href="{h}">{e(n)}</a>' for n, h in t["foot_links"])
    return f"""<!doctype html>
<html lang="{lang}" data-theme="dark">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{e(title)}</title>
<meta name="description" content="{e(desc)}">
<link rel="canonical" href="{url}">
{alts}<link rel="alternate" hreflang="x-default" href="{ORIGIN}/{paths['en']}">
<meta property="og:type" content="website">
<meta property="og:site_name" content="Roolify">
<meta property="og:title" content="{e(og_title)}">
<meta property="og:description" content="{e(desc)}">
<meta property="og:url" content="{url}">
<meta property="og:image" content="{ORIGIN}/assets/og.png">
<meta property="og:locale" content="{'en_US' if lang == 'en' else 'es_ES'}">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:title" content="{e(og_title)}">
<meta name="twitter:description" content="{e(desc)}">
<meta name="twitter:image" content="{ORIGIN}/assets/og.png">
<meta name="theme-color" content="#141416">
<meta name="color-scheme" content="dark">
<link rel="icon" href="{pre}assets/favicon.svg" type="image/svg+xml">
<link rel="preload" href="{pre}assets/inter-latin-wght.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="{DS}">
<link rel="stylesheet" href="{pre}assets/site.css">
<script type="application/ld+json">{json.dumps(ld, ensure_ascii=False)}</script>
</head>
<body class="evh-base">
<a class="skip" href="#main">{e(t['skip'])}</a>
<header class="top">
  <a class="evh-brand" href="{pre}{lang}/" aria-label="Roolify">{MARK}<b>ROOLIFY</b></a>
  <nav aria-label="{e(t['nav_label'])}">{nav}</nav>
  <div class="top-end">
    <a class="lang" href="{pre}{other_path}" hreflang="{other}" lang="{other}" aria-label="{e(t['lang_label'])}: {e(other_name)}">{e(other_name)}</a>
    <a class="evh-btn evh-btn--sm" href="{REPO}">GitHub</a>
  </div>
</header>
<main id="main">
{main}</main>
<footer class="foot">
  <p>{e(t['foot'])}</p>
  <nav aria-label="{e(t['more_label'])}">{more}</nav>
  <nav aria-label="GitHub">{foot}</nav>
</footer>
<script src="{pre}assets/site.js" defer></script>
</body>
</html>
"""


def howto(steps):
    """Numbered steps as the rows of one panel. Each body is trusted markup."""
    rows = "".join(f'<li class="evh-row"><div class="evh-row__main"><b>{e(h)}</b><small>{p}</small></div></li>' for h, p in steps)
    return f'<div class="evh-panel"><ol class="evh-rows howto">{rows}</ol></div>'


def table(cols, rows, cls=""):
    """A table in a panel. `data-label` names each value when a phone stacks the row."""
    head = "".join(f'<th scope="col">{e(c)}</th>' for c in cols)
    body = "".join(
        f'<tr><th scope="row">{r[0]}</th>' + "".join(f'<td data-label="{e(c)}">{v}</td>' for c, v in zip(cols[1:], r[1:])) + "</tr>"
        for r in rows
    )
    return f'<div class="evh-table-card evh-table-card--p-none"><div class="evh-table-wrap"><table class="evh-table{cls}"><thead><tr>{head}</tr></thead><tbody>{body}</tbody></table></div></div>'


def block(b, lang, t, n):
    """One block of an article: a paragraph, a list, steps, a table or the install command."""
    kind = b[0]
    if kind == "p":
        return f'<p class="evh-text">{b[1]}</p>'
    if kind == "ul":
        return "<ul>" + "".join(f"<li>{x}</li>" for x in b[1]) + "</ul>"
    if kind == "steps":
        return howto(b[1])
    if kind == "pre":
        return f'<pre class="block"><code>{e(b[1])}</code></pre>'
    if kind == "table":
        return table(b[1], b[2], "" if len(b) > 3 else " cmp")
    if kind == "install":
        return command(lang, t, f"cmd-{n}")
    raise ValueError(kind)


def article(p, lang):
    t, c = T[lang], p[lang]
    n = 0
    out = [f'  <article class="doc">\n    <header class="evh-page-head"><p class="evh-page-head__path">{e(c["eyebrow"])}</p><h1 class="evh-title">{e(c["h1"])}</h1><p class="evh-subtitle">{c["lead"]}</p></header>']
    for h2, blocks in c["sections"]:
        out.append(f'    <h2 class="evh-heading">{e(h2)}</h2>')
        for b in blocks:
            n += 1
            out.append("    " + block(b, lang, t, n))
    out.append("  </article>\n")
    ld = {
        "@context": "https://schema.org",
        "@type": "TechArticle",
        "headline": c["h1"],
        "description": c["desc"],
        "inLanguage": lang,
        "url": f"{ORIGIN}/{p['path'][lang]}",
        "about": {"@type": "SoftwareApplication", "name": "Roolify", "url": f"{ORIGIN}/{lang}/"},
    }
    main = "\n".join(out)
    pre = "../" * p["path"][lang].count("/")
    for q in PAGES:
        main = main.replace(f'[[{q["key"]}]]', f'<a href="{pre}{q["path"][lang]}">{e(q[lang]["h1"])}</a>')
    return shell(lang, p["path"], c["title"], c["desc"], c["h1"], main, ld)


def pretty(name):
    """`uptime-kuma` as a title; a word with a digit (`n8n`) stays as written."""
    return " ".join(w if any(c.isdigit() for c in w) else w.capitalize() for w in name.split("-"))


def logo(s, pre):
    if not s["logo"]:
        return f'<span class="lg" aria-hidden="true">{e(pretty(s["name"])[0])}</span>'
    return f'<img class="lg" src="{pre}assets/logos/{e(s["logo"])}" alt="" width="40" height="40" loading="lazy">'


def service(s):
    t = T["en"]
    path = f'en/services/{s["name"]}/'
    pre = "../" * path.count("/")
    name = pretty(s["name"])
    comps = s["components"]
    rows = [
        (f'<code>{e(c["name"])}</code>', f'<code>{e(c["image"])}</code>', "Public, with HTTPS" if c["public"] else "Private to the App", c["volumes"])
        for c in comps
    ]
    one = len(comps) == 1
    made = "one component" if one else f"{len(comps)} components on a private network of their own"
    tested = (
        '<p class="evh-text">Roolify\'s test suite starts this service on every change and checks it runs within 150 MiB of memory.</p>'
        if s["tested"]
        else ""
    )
    steps = [
        ("Install Roolify", "On a fresh Ubuntu or Debian server, as root. It took 68 seconds on a $4 server."),
        (f"Pick {name} in New service", f"Open a project, press New service and search for {e(name)}."),
        ("Deploy", f'Roolify pulls the image{"" if one else "s"}, starts {"it" if one else "each component"} and gives the public address a certificate. Add your own domain in Settings.'),
    ]
    title = f"Self-host {name} in one click | Roolify"
    desc = f"Install {name} on your own server with Roolify: {made}, HTTPS on its public address. {s['slogan']}"[:300]
    main = f"""  <article class="doc">
    <header class="evh-page-head"><p class="evh-page-head__path"><a href="../">One-click services</a> / {e(s['category'])}</p>
    <h1 class="evh-title svc-h">{logo(s, pre)}Self-host {e(name)} with Roolify</h1>
    <p class="evh-subtitle">{e(s['slogan'])}</p></header>
    <h2 class="evh-heading">What Roolify sets up</h2>
    <p class="evh-text">{e(name)} installs as an App with {made}. You can change every image and variable, and generated secrets are filled in for you.</p>
    {table(("Component", "Image", "Reach", "Volumes"), rows)}
    {tested}
    <h2 class="evh-heading">Install {e(name)}</h2>
    {howto(steps)}
    {command("en", t, "cmd-svc")}
    <p class="evh-text"><small>The template comes from Coolify's catalog (Apache-2.0). Coming from Coolify? Read <a href="{pre}{PAGES[0]['path']['en']}">{e(PAGES[0]['en']['h1'])}</a>.</small></p>
  </article>
"""
    ld = {
        "@context": "https://schema.org",
        "@type": "TechArticle",
        "headline": f"Self-host {name} with Roolify",
        "description": desc,
        "inLanguage": "en",
        "url": f"{ORIGIN}/{path}",
    }
    return path, shell("en", {"en": path}, title, desc, f"Self-host {name} with Roolify", main, ld)


def services_index():
    t = T["en"]
    path = "en/services/"
    groups = {}
    for s in SERVICES:
        groups.setdefault(s["category"], []).append(s)
    body = ""
    for cat in sorted(groups):
        cards = "".join(
            f'<a class="svc evh-card evh-card--p-sm" href="{e(s["name"])}/" data-q="{e((s["name"] + " " + s["slogan"] + " " + cat).lower())}">'
            f'{logo(s, "../../")}<span><b>{e(pretty(s["name"]))}</b><small>{e(s["slogan"])}</small></span></a>'
            for s in groups[cat]
        )
        body += f'<section class="svcs" data-group><h2 class="evh-heading">{e(cat)}</h2><div class="svc-grid">{cards}</div></section>'
    n = len(SERVICES)
    title = f"{n} one-click services you can self-host | Roolify"
    desc = f"{n} open-source services Roolify installs in one click on your own server, each with HTTPS: databases, analytics, automation, media and more."
    main = f"""  <div class="doc wide">
    <header class="evh-page-head"><p class="evh-page-head__path">One-click services</p>
    <h1 class="evh-title">{n} services, one click each</h1>
    <p class="evh-subtitle">Each one installs as an App on your server, with HTTPS and every image editable.</p></header>
    <label class="evh-field find"><span class="evh-field__label">Find a service</span><input class="evh-input" type="search" id="svc-q" placeholder="uptime, postgres, analytics" autocomplete="off"></label>
    <p class="evh-note" id="svc-none" hidden>No service matches. Any Docker image or compose file also deploys as an App.</p>
    {body}
  </div>
"""
    ld = {"@context": "https://schema.org", "@type": "CollectionPage", "name": title, "description": desc, "url": f"{ORIGIN}/{path}"}
    return path, shell("en", {"en": path}, title, desc, f"{n} services, one click each", main, ld)


def page(lang):
    t = T[lang]
    ld = [
        {
            "@context": "https://schema.org",
            "@type": "SoftwareApplication",
            "name": "Roolify",
            "applicationCategory": "DeveloperApplication",
            "operatingSystem": "Ubuntu 22.04, Ubuntu 24.04, Debian 12",
            "description": t["desc"],
            "url": f"{ORIGIN}/{lang}/",
            "inLanguage": lang,
            "license": "https://www.apache.org/licenses/LICENSE-2.0",
            "codeRepository": REPO,
            "offers": {"@type": "Offer", "price": "0", "priceCurrency": "USD"},
        },
        {
            "@context": "https://schema.org",
            "@type": "FAQPage",
            "inLanguage": lang,
            "mainEntity": [
                {"@type": "Question", "name": q, "acceptedAnswer": {"@type": "Answer", "text": a}}
                for q, a in t["faq"]
            ],
        },
    ]
    (mem_n, mem_u, mem_l), *rest = t["proof"]
    stats = "".join(
        f'<div class="evh-stat"><div class="evh-stat__value">{e(n)}<small>{e(u)}</small></div><div class="evh-stat__label">{e(l)}</div></div>'
        for n, u, l in rest
    )
    terms = "".join(f'<li class="evh-row"><div class="evh-row__main"><b>{e(a)}</b><small>{e(b)}</small></div></li>' for a, b in t["terms"])
    marks = "".join(f'<li{" class=\"is-active\"" if i == 0 else ""}>{e(h)}</li>' for i, (h, _) in enumerate(t["steps"]))
    steps = "".join(
        f'<li data-i="{i}"{"" if i == 0 else " hidden"}><h3 class="evh-subheading">{e(h)}</h3><p>{e(p)}</p></li>'
        for i, (h, p) in enumerate(t["steps"])
    )
    groups = "".join(
        f'<div class="evh-panel"><div class="evh-panel__head"><h3 class="evh-panel__title">{e(g)}</h3></div><ul class="evh-rows">'
        + "".join(f'<li class="evh-row"><div class="evh-row__main"><b>{e(h)}</b><small>{e(p)}</small></div></li>' for h, p in cards)
        + "</ul></div>"
        for g, cards in t["groups"]
    )
    faq = "".join(f"<details><summary>{e(q)}</summary><p>{e(a)}</p></details>" for q, a in t["faq"])
    tools = "".join(f'<li class="evh-tag evh-mono">{x}</li>' for x in TOOLS)
    pre = "../"
    main = f"""  <section class="hero">
    <div class="hero-text">
      <p class="evh-tag evh-tag--primary"><span class="evh-tag__dot"></span>{e(t['eyebrow'])}</p>
      <h1 class="evh-title">{e(t['h1'])}</h1>
      <p class="evh-subtitle">{e(t['sub'])}</p>
      <div class="install" id="install">
        {command(lang, t, 'cmd-top')}
        <p class="evh-label">{e(t['install_label'])}</p>
      </div>
      <div class="evh-actions">
        <a class="evh-btn evh-btn--primary" href="#install" data-copy="cmd-top" data-done="{e(t['copied'])}">{e(t['cta'])}</a>
        <a class="evh-btn" href="{REPO}">{e(t['cta2'])}</a>
      </div>
    </div>
    <div class="evh-panel measure" aria-labelledby="proof-h">
      <div class="evh-panel__head"><h2 id="proof-h" class="evh-panel__title">{e(t['proof_h'])}</h2></div>
      <div class="evh-meter">
        <div class="evh-meter__track" role="img" aria-label="{e(t['meter_label'])}"><div class="evh-meter__bar" style="width: 5.5%"></div></div>
        <div class="evh-meter__legend">
          <span class="evh-meter__item"><span class="evh-dot evh-dot--primary"></span><span class="evh-meter__item-label">{e(mem_l)}</span><span class="evh-meter__item-value">{e(mem_n)} {e(mem_u)}</span></span>
          <span class="evh-meter__item"><span class="evh-dot evh-dot--muted"></span><span class="evh-meter__item-label">{e(t['meter_server'])}</span><span class="evh-meter__item-value">512 MiB</span></span>
        </div>
      </div>
      <div class="evh-stats">{stats}</div>
      <p class="evh-panel__foot">{e(t['proof_note'])} <a href="{REPO}#resource-use">{e(t['proof_link'])}</a></p>
    </div>
    <figure class="shot">
      <img src="{pre}assets/projects_rehearsal.webp" width="2400" height="1120" alt="{e(t['shot_alt'])}" fetchpriority="high">
      <figcaption>{e(t['shot_cap'])}</figcaption>
    </figure>
  </section>

  <section id="move" aria-labelledby="move-h">
    <div class="sec-h">
      <h2 id="move-h" class="evh-heading">{e(t['move_h'])}</h2>
      <p class="evh-text">{e(t['move_p'])}</p>
    </div>
    <div class="move">
      <div class="evh-panel stepper" data-stepper data-states="{' '.join(STATES)}" data-of="{e(t['step_of'])}">
        <div class="evh-panel__head"><span class="evh-panel__note" data-count>{e(t['step_of'].format(n=1))}</span></div>
        <ol class="evh-steps" aria-hidden="true">{marks}</ol>
        <div class="dia" data-s="{STATES[0]}" role="img" aria-label="{e(t['dia_label'])}">
          <div class="trk trk-head"><span></span><span class="lane"><b>{e(t['dia_c'])}</b><b>{e(t['dia_r'])}</b></span></div>
          {track(t['dia_ports'], 'p', t, mono=False)}
          {track('shop.example.com', 's', t)}
          {track('api.example.com', 'a', t)}
        </div>
        <ol class="says" aria-live="polite">{steps}</ol>
        <div class="evh-panel__foot">
          <button class="evh-btn evh-btn--sm" type="button" data-prev disabled>{e(t['prev'])}</button>
          <button class="evh-btn evh-btn--sm" type="button" data-next>{e(t['next'])}</button>
        </div>
      </div>
      <div class="evh-panel">
        <div class="evh-panel__head"><h3 class="evh-panel__title">{e(t['terms_h'])}</h3></div>
        <ul class="evh-rows">{terms}</ul>
      </div>
    </div>
    <p class="more" style="margin-top: 24px">{e(t['move_also'])} <a href="{pre}{PAGES[0]['path'][lang]}">{e(t['move_link'])}</a></p>
  </section>

  <section id="features" aria-labelledby="feat-h">
    <div class="sec-h"><h2 id="feat-h" class="evh-heading">{e(t['feat_h'])}</h2></div>
    <div class="evh-grid evh-grid--3 evh-grid--stretch">{groups}</div>
    <p class="more" style="margin-top: 24px">{e(t['feat_more'])} <a href="{REPO}#features">{e(t['feat_link'])}</a></p>
    <p class="more" style="margin-top: 8px"><a href="{pre}en/services/">{e(t['services_link'])}</a></p>
  </section>

  <section id="agents" class="split" aria-labelledby="agents-h">
    <div class="sec-h">
      <h2 id="agents-h" class="evh-heading">{e(t['agents_h'])}</h2>
      <p class="evh-text">{e(t['agents_p'])}</p>
      <p class="more"><a href="{pre}{lang}/mcp/">{e(t['agents_guide'])}</a></p>
      <p class="more"><a href="{REPO}#api">{e(t['agents_link'])}</a></p>
    </div>
    <div class="evh-panel">
      <div class="evh-panel__head"><h3 class="evh-panel__title">{e(t['agents_code'])}</h3></div>
      <pre class="block"><code>{e(MCP)}</code></pre>
      <div class="evh-panel__head"><h3 class="evh-panel__title">{e(t['agents_tools'])}</h3></div>
      <ul class="tools">{tools}</ul>
    </div>
  </section>

  <section id="server" aria-labelledby="server-h">
    <div class="sec-h">
      <h2 id="server-h" class="evh-heading">{e(t['server_h'])}</h2>
      <p class="evh-text">{e(t['server_p'])}</p>
    </div>
    {table(t['server_cols'], [tuple(e(c) for c in r) for r in t['server_rows']])}
    <p class="more" style="margin-top: 24px">{e(t['server_note'])}</p>
  </section>

  <section id="faq" aria-labelledby="faq-h">
    <div class="sec-h"><h2 id="faq-h" class="evh-heading">{e(t['faq_h'])}</h2></div>
    <div class="evh-panel faq">{faq}</div>
  </section>

  <section class="end" aria-labelledby="end-h">
    <div class="evh-card">
      <h2 id="end-h" class="evh-heading">{e(t['end_h'])}</h2>
      <p class="evh-text">{e(t['end_p'])}</p>
      {command(lang, t, 'cmd-end')}
      <a class="evh-btn" href="{REPO}">{e(t['cta2'])}</a>
    </div>
  </section>
"""
    return shell(lang, {l: l + "/" for l in T}, t["title"], t["desc"], t["h1"], main, ld)


ROOT = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Roolify</title>
<meta name="robots" content="noindex">
<link rel="canonical" href="{origin}/en/">
<script>location.replace((navigator.language || "").toLowerCase().indexOf("es") === 0 ? "es/" : "en/")</script>
<meta http-equiv="refresh" content="0; url=en/">
</head>
<body><p><a href="en/">English</a> · <a href="es/" lang="es">Español</a></p></body>
</html>
"""

LLMS = """# Roolify

> Roolify is an open-source (Apache-2.0) self-hosted PaaS: one Rust binary with SQLite that deploys Git repos, Docker images, Compose files and databases on a small server, with HTTPS and backups. It imports from Coolify, Dokploy, CapRover and Dokku, and can take over a live Coolify server one domain at a time, with rollback.

Measured on a DigitalOcean $4 droplet (512 MiB, 1 vCPU, Ubuntu 24.04): panel memory about 12 to 28 MiB, install in 68 s, a 100 MB image deployed in 6 s with its pull and in 3 s once it is on the server.

Install, on a fresh Ubuntu 22.04, Ubuntu 24.04 or Debian 12 server, as root:

    {install}

## Pages

- [Home, English]({origin}/en/)
- [Inicio, español]({origin}/es/)
{guides}

## Source and docs

- [Repository]({repo})
- [README: features, install, API, MCP and CLI]({repo}#readme)
- [Moving from Coolify]({repo}#moving-to-roolify)
- [Resource use and server size]({repo}#resource-use)
"""


def check_mcp_tools():
    """The MCP page lists the tools the server has, and marks the ones that confirm."""
    src = (HERE.parent / "src" / "controllers" / "mcp.rs").read_text(encoding="utf-8")
    real = {}
    for chunk in src.split("    Tool {")[1:]:
        real[re.search(r'name: "(\w+)"', chunk).group(1)] = "confirm: Some" in chunk
    listed = {name: confirm for _, tools in MCP_TOOLS for name, confirm, *_ in tools}
    assert listed == real, f"site/pages.py MCP_TOOLS differs from mcp.rs: {sorted(set(listed.items()) ^ set(real.items()))}"


def main():
    check_mcp_tools()
    every = [{l: l + "/" for l in T}] + [p["path"] for p in PAGES]
    for lang in T:
        (HERE / lang).mkdir(exist_ok=True)
        (HERE / lang / "index.html").write_text(page(lang), encoding="utf-8")
        for p in PAGES:
            out = HERE / p["path"][lang]
            out.mkdir(parents=True, exist_ok=True)
            (out / "index.html").write_text(article(p, lang), encoding="utf-8")
    # Generated on every run and not committed: see the note at the top.
    shutil.rmtree(HERE / "en" / "services", ignore_errors=True)
    shutil.rmtree(HERE / "assets" / "logos", ignore_errors=True)
    shutil.copytree(LOGOS, HERE / "assets" / "logos")
    for path, doc in [services_index()] + [service(s) for s in SERVICES]:
        (HERE / path).mkdir(parents=True, exist_ok=True)
        (HERE / path / "index.html").write_text(doc, encoding="utf-8")
        every.append({"en": path})
    (HERE / "index.html").write_text(ROOT.format(origin=ORIGIN), encoding="utf-8")
    urls = "".join(
        f"<url><loc>{ORIGIN}/{paths[lang]}</loc>"
        + "".join(f'<xhtml:link rel="alternate" hreflang="{h}" href="{ORIGIN}/{u}"/>' for h, u in paths.items())
        + "</url>"
        for paths in every
        for lang in paths
    )
    (HERE / "sitemap.xml").write_text(
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">'
        f"{urls}</urlset>\n",
        encoding="utf-8",
    )
    (HERE / "robots.txt").write_text(f"User-agent: *\nAllow: /\n\nSitemap: {ORIGIN}/sitemap.xml\n", encoding="utf-8")
    (HERE / "llms.txt").write_text(LLMS.format(origin=ORIGIN, repo=REPO, install=INSTALL, guides="\n".join(f"- [{p['en']['h1']}]({ORIGIN}/{p['path']['en']})" for p in PAGES)), encoding="utf-8")


if __name__ == "__main__":
    main()
