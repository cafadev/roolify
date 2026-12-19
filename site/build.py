#!/usr/bin/env python3
"""Write the landing pages from one template and one set of strings per language.

Run `python3 site/build.py` after changing copy or markup. The output
(`en/`, `es/`, `index.html`, `sitemap.xml`, `robots.txt`, `llms.txt`) is
committed, so serving the folder needs no build step.
"""
import html
import json
from pathlib import Path

from pages import PAGES

# The public origin. The domain is not chosen yet: change it here only.
ORIGIN = "https://roolify.example"
REPO = "https://github.com/cafadev/roolify"
INSTALL = "curl -fsSL https://github.com/cafadev/roolify/releases/latest/download/install.sh | sudo bash"
MCP = (
    "claude mcp add --transport http roolify https://panel.example.com/api/mcp \\\n"
    '  --header "Authorization: Bearer $ROOLIFY_TOKEN"'
)
HERE = Path(__file__).parent

T = {
    "en": {
        "title": "Roolify | Lightweight self-hosted PaaS, Coolify alternative",
        "desc": "Open-source PaaS in one Rust binary: Git and Docker deploys, databases, backups and HTTPS on a $4 server. Move over from Coolify one domain at a time.",
        "skip": "Skip to content",
        "nav": [("#move", "Move from Coolify"), ("#features", "Features"), ("#agents", "API and MCP"), ("#server", "Server size"), ("#faq", "FAQ")],
        "nav_label": "Sections",
        "lang_label": "Language",
        "eyebrow": "Open source · Apache-2.0 · v0.9",
        "h1": "The self-hosted PaaS that fits on a $4 server",
        "sub": "Roolify deploys your Git repos, Docker images and databases, with HTTPS and backups included. The panel is a single Rust binary that idles at about 12 to 28 MiB, so a 512 MiB server keeps its memory for your apps.",
        "install_label": "Install on a fresh Ubuntu or Debian server, as root",
        "copy": "Copy",
        "copied": "Copied",
        "cta": "Install in 96 seconds",
        "cta2": "View on GitHub",
        "shot_alt": "The Roolify panel listing four Apps of a project, all up: a Redis cache, a Postgres database and two web Apps with their HTTPS addresses.",
        "shot_cap": "The panel, as it runs on a rehearsal server. Hostnames changed to example.com.",
        "proof_h": "Measured on a $4 droplet",
        "proof": [("12–28", "MiB", "Panel memory at rest"), ("96", "s", "Install, start to login"), ("2", "s", "Deploy a Docker image"), ("324", "", "One-click services")],
        "proof_note": "DigitalOcean Basic, 512 MiB, 1 vCPU, Ubuntu 24.04. The method is in the README.",
        "proof_link": "Read how it was measured",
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
        "agents_tools": "Some of the 33 tools",
        "agents_link": "Read the API and MCP reference",
        "server_h": "What server do you need?",
        "server_p": "The panel fits anywhere. What sizes the server is building from Git.",
        "server_cols": ("Use", "Memory", "Disk"),
        "server_rows": [("Run apps, databases and Compose services; deploy Docker images", "512 MB", "10 GB"), ("Also build apps from Git", "1 GB", "25 GB")],
        "server_note": "On a 512 MB server, let CI build the image and have Roolify run it.",
        "faq_h": "Questions people ask first",
        "faq": [
            ("Is Roolify free?", "Yes. Roolify is open source under Apache-2.0 and has no paid plan. You pay only for the server you run it on."),
            ("How is it different from Coolify and Dokploy?", "It covers the features most people use from both, in one Rust binary with SQLite. The panel idles at about 12 to 28 MiB on a 512 MiB server. It also imports your Apps and databases from either one."),
            ("Can I go back to Coolify after moving?", "Yes. Each domain goes back to Coolify with one click, and Restore gives ports 80 and 443 back to Coolify's proxy."),
            ("What server do I need?", "512 MB of memory and 10 GB of disk run apps, databases and Docker images. Building from Git on the server needs 1 GB and 25 GB."),
            ("Is 0.9 ready for production?", "Roolify is young: its first release was in December 2026 and it has not reached 1.0. Every release passes about 900 automated tests and a memory gate. Start with a spare server or a non-critical App, and turn on S3 backups."),
        ],
        "end_h": "Try it on the smallest server you have",
        "end_p": "One command, 96 seconds, and the panel asks for your admin password in the terminal.",
        "foot": "Roolify is open source under Apache-2.0.",
        "foot_links": [("README", REPO + "#readme"), ("Releases", REPO + "/releases"), ("Security", REPO + "/blob/main/SECURITY.md")],
        "more_label": "Guides",
        "other": ("es", "Español"),
    },
    "es": {
        "title": "Roolify | PaaS self-hosted ligero, alternativa a Coolify",
        "desc": "PaaS open source en un solo binario de Rust: deploys desde Git y Docker, bases de datos, backups y HTTPS en un servidor de $4. Sal de Coolify dominio por dominio.",
        "skip": "Ir al contenido",
        "nav": [("#move", "Salir de Coolify"), ("#features", "Funciones"), ("#agents", "API y MCP"), ("#server", "Servidor"), ("#faq", "Preguntas")],
        "nav_label": "Secciones",
        "lang_label": "Idioma",
        "eyebrow": "Open source · Apache-2.0 · v0.9",
        "h1": "El PaaS self-hosted que cabe en un servidor de $4",
        "sub": "Roolify hace deploy de tus repos de Git, tus imágenes Docker y tus bases de datos, con HTTPS y backups incluidos. El panel es un único binario en Rust que en reposo ocupa entre 12 y 28 MiB, así que un servidor de 512 MiB guarda su memoria para tus apps.",
        "install_label": "Instálalo en un servidor Ubuntu o Debian nuevo, como root",
        "copy": "Copiar",
        "copied": "Copiado",
        "cta": "Instalar en 96 segundos",
        "cta2": "Ver en GitHub",
        "shot_alt": "El panel de Roolify con las cuatro Apps de un proyecto, todas activas: un cache Redis, una base de datos Postgres y dos Apps web con su dirección HTTPS.",
        "shot_cap": "El panel, tal como corre en un servidor de ensayo. Los hostnames se cambiaron a example.com.",
        "proof_h": "Medido en un droplet de $4",
        "proof": [("12–28", "MiB", "Memoria del panel en reposo"), ("96", "s", "Instalación, de cero al login"), ("2", "s", "Deploy de una imagen Docker"), ("324", "", "Servicios en un clic")],
        "proof_note": "DigitalOcean Basic, 512 MiB, 1 vCPU, Ubuntu 24.04. El método está en el README.",
        "proof_link": "Lee cómo se midió",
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
        "agents_tools": "Algunas de las 33 tools",
        "agents_link": "Lee la referencia de la API y MCP",
        "server_h": "¿Qué servidor necesitas?",
        "server_p": "El panel cabe en cualquier parte. Lo que define el tamaño del servidor es hacer build desde Git.",
        "server_cols": ("Uso", "Memoria", "Disco"),
        "server_rows": [("Correr apps, bases de datos y servicios Compose; deploy de imágenes Docker", "512 MB", "10 GB"), ("Además, build de apps desde Git", "1 GB", "25 GB")],
        "server_note": "En un servidor de 512 MB, deja que tu CI haga el build de la imagen y que Roolify la corra.",
        "faq_h": "Lo primero que la gente pregunta",
        "faq": [
            ("¿Roolify es gratis?", "Sí. Roolify es open source con licencia Apache-2.0 y no tiene plan de pago. Solo pagas el servidor donde lo corres."),
            ("¿En qué se diferencia de Coolify y Dokploy?", "Cubre las funciones que más se usan de los dos, en un solo binario de Rust con SQLite. El panel ocupa entre 12 y 28 MiB en reposo en un servidor de 512 MiB. Además importa tus Apps y bases de datos desde cualquiera de los dos."),
            ("¿Puedo volver a Coolify después de migrar?", "Sí. Cada dominio vuelve a Coolify con un clic, y Restore devuelve los puertos 80 y 443 al proxy de Coolify."),
            ("¿Qué servidor necesito?", "Con 512 MB de memoria y 10 GB de disco corres apps, bases de datos e imágenes Docker. Para hacer build desde Git en el servidor hacen falta 1 GB y 25 GB."),
            ("¿La 0.9 sirve para producción?", "Roolify es joven: su primer release salió en diciembre de 2026 y todavía no llega a la 1.0. Cada release pasa unos 900 tests automáticos y un límite de memoria. Empieza con un servidor de sobra o una App no crítica, y activa los backups a S3."),
        ],
        "end_h": "Pruébalo en el servidor más pequeño que tengas",
        "end_p": "Un comando, 96 segundos, y el panel te pide la contraseña de admin en la terminal.",
        "foot": "Roolify es open source con licencia Apache-2.0.",
        "foot_links": [("README", REPO + "#readme"), ("Releases", REPO + "/releases"), ("Seguridad", REPO + "/blob/main/SECURITY.md")],
        "more_label": "Guías",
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
        <button class="btn btn-ghost" type="button" data-copy="{ident}" data-done="{e(t['copied'])}">{e(t['copy'])}</button>
      </div>"""


def track(name, key, t, mono=True):
    cls = ' class="mono"' if mono else ""
    return f"""<div class="trk" data-k="{key}">
          <span{cls}>{e(name)}</span>
          <span class="lane"><i class="dot"></i></span>
        </div>"""


def shell(lang, paths, title, desc, og_title, main, ld):
    """One document. `paths` maps each language to this page's path under the origin."""
    t = T[lang]
    path = paths[lang]
    pre = "../" * path.count("/")
    url = f"{ORIGIN}/{path}"
    other, other_name = t["other"]
    alts = "".join(f'<link rel="alternate" hreflang="{l}" href="{ORIGIN}/{p}">\n' for l, p in paths.items())
    nav = "".join(f'<a href="{pre}{lang}/{h}">{e(n)}</a>' for h, n in t["nav"])
    more = "".join(f'<a href="{pre}{p["path"][lang]}">{e(p[lang]["nav"])}</a>' for p in PAGES)
    foot = "".join(f'<a href="{h}">{e(n)}</a>' for n, h in t["foot_links"])
    return f"""<!doctype html>
<html lang="{lang}">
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
<link rel="preload" href="{pre}assets/montserrat-400_700.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="{pre}assets/site.css">
<script type="application/ld+json">{json.dumps(ld, ensure_ascii=False)}</script>
</head>
<body>
<a class="skip" href="#main">{e(t['skip'])}</a>
<header class="top">
  <a class="brand" href="{pre}{lang}/" aria-label="Roolify"><span class="mark" aria-hidden="true">R</span>Roolify</a>
  <nav class="nav" aria-label="{e(t['nav_label'])}">{nav}</nav>
  <div class="top-end">
    <a class="lang" href="{pre}{paths[other]}" hreflang="{other}" lang="{other}" aria-label="{e(t['lang_label'])}: {e(other_name)}">{e(other_name)}</a>
    <a class="btn btn-sm" href="{REPO}">GitHub</a>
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


def block(b, lang, t, n):
    """One block of an article: a paragraph, a list, steps, a table or the install command."""
    kind = b[0]
    if kind == "p":
        return f"<p>{b[1]}</p>"
    if kind == "ul":
        return "<ul>" + "".join(f"<li>{x}</li>" for x in b[1]) + "</ul>"
    if kind == "steps":
        return '<ol class="howto">' + "".join(f"<li><h3>{e(h)}</h3><p>{p}</p></li>" for h, p in b[1]) + "</ol>"
    if kind == "pre":
        return f"<pre><code>{e(b[1])}</code></pre>"
    if kind == "table":
        head = "".join(f'<th scope="col">{e(c)}</th>' for c in b[1])
        rows = "".join(
            f'<tr><th scope="row">{r[0]}</th>' + "".join(f"<td>{c}</td>" for c in r[1:]) + "</tr>" for r in b[2]
        )
        return f'<div class="scroll"><table class="cmp"><thead><tr>{head}</tr></thead><tbody>{rows}</tbody></table></div>'
    if kind == "install":
        return command(lang, t, f"cmd-{n}")
    raise ValueError(kind)


def article(p, lang):
    t, c = T[lang], p[lang]
    n = 0
    out = [f'  <article class="doc">\n    <p class="eyebrow">{e(c["eyebrow"])}</p>\n    <h1>{e(c["h1"])}</h1>\n    <p class="sub">{c["lead"]}</p>']
    for h2, blocks in c["sections"]:
        out.append(f"    <h2>{e(h2)}</h2>")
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
    proof = "".join(
        f'<div class="fig"><span class="n">{e(n)}<small>{e(u)}</small></span><span class="l">{e(l)}</span></div>'
        for n, u, l in t["proof"]
    )
    terms = "".join(f"<div><dt>{e(a)}</dt><dd>{e(b)}</dd></div>" for a, b in t["terms"])
    steps = "".join(
        f'<li data-i="{i}"{"" if i == 0 else " hidden"}><h3>{e(h)}</h3><p>{e(p)}</p></li>'
        for i, (h, p) in enumerate(t["steps"])
    )
    groups = "".join(
        f'<div class="grp"><h3>{e(g)}</h3>'
        + "".join(f'<article class="card"><h4>{e(h)}</h4><p>{e(p)}</p></article>' for h, p in cards)
        + "</div>"
        for g, cards in t["groups"]
    )
    rows = "".join(f"<tr><th scope=\"row\">{e(a)}</th><td>{e(b)}</td><td>{e(c)}</td></tr>" for a, b, c in t["server_rows"])
    faq = "".join(f"<details><summary>{e(q)}</summary><p>{e(a)}</p></details>" for q, a in t["faq"])
    tools = "".join(f"<li><code>{x}</code></li>" for x in TOOLS)
    c1, c2, c3 = t["server_cols"]
    pre = "../"
    main = f"""  <section class="hero">
    <p class="eyebrow">{e(t['eyebrow'])}</p>
    <h1>{e(t['h1'])}</h1>
    <p class="sub">{e(t['sub'])}</p>
    <div class="install" id="install">
      <p class="k">{e(t['install_label'])}</p>
      {command(lang, t, 'cmd-top')}
    </div>
    <div class="ctas">
      <a class="btn btn-primary" href="#install" data-copy="cmd-top" data-done="{e(t['copied'])}">{e(t['cta'])}</a>
      <a class="btn" href="{REPO}">{e(t['cta2'])}</a>
    </div>
    <figure class="shot">
      <img src="{pre}assets/projects_rehearsal.webp" width="2400" height="1120" alt="{e(t['shot_alt'])}" fetchpriority="high">
      <figcaption>{e(t['shot_cap'])}</figcaption>
    </figure>
  </section>

  <section class="band" aria-labelledby="proof-h">
    <h2 id="proof-h" class="k">{e(t['proof_h'])}</h2>
    <div class="figs">{proof}</div>
    <p class="note">{e(t['proof_note'])} <a href="{REPO}#resource-use">{e(t['proof_link'])}</a></p>
  </section>

  <section id="move" aria-labelledby="move-h">
    <h2 id="move-h">{e(t['move_h'])}</h2>
    <p class="lead">{e(t['move_p'])}</p>
    <div class="move">
      <div>
        <h3 class="k">{e(t['terms_h'])}</h3>
        <dl class="terms">{terms}</dl>
      </div>
      <div class="stepper" data-stepper data-states="{' '.join(STATES)}" data-of="{e(t['step_of'])}">
        <div class="dia" data-s="{STATES[0]}" role="img" aria-label="{e(t['dia_label'])}">
          <div class="trk head"><span></span><span class="lane"><b>{e(t['dia_c'])}</b><b>{e(t['dia_r'])}</b></span></div>
          {track(t['dia_ports'], 'p', t, mono=False)}
          {track('shop.example.com', 's', t)}
          {track('api.example.com', 'a', t)}
        </div>
        <ol class="steps" aria-live="polite">{steps}</ol>
        <div class="ctl">
          <button class="btn btn-sm" type="button" data-prev disabled>{e(t['prev'])}</button>
          <span class="k" data-count>{e(t['step_of'].format(n=1))}</span>
          <button class="btn btn-sm btn-primary" type="button" data-next>{e(t['next'])}</button>
        </div>
      </div>
    </div>
    <p class="note">{e(t['move_also'])} <a href="{pre}{PAGES[0]['path'][lang]}">{e(t['move_link'])}</a></p>
  </section>

  <section id="features" aria-labelledby="feat-h">
    <h2 id="feat-h">{e(t['feat_h'])}</h2>
    <div class="grps">{groups}</div>
    <p class="note">{e(t['feat_more'])} <a href="{REPO}#features">{e(t['feat_link'])}</a></p>
  </section>

  <section id="agents" class="split" aria-labelledby="agents-h">
    <div>
      <h2 id="agents-h">{e(t['agents_h'])}</h2>
      <p class="lead">{e(t['agents_p'])}</p>
      <p class="note"><a href="{REPO}#api">{e(t['agents_link'])}</a></p>
    </div>
    <div class="card">
      <p class="k">{e(t['agents_code'])}</p>
      <pre><code>{e(MCP)}</code></pre>
      <p class="k">{e(t['agents_tools'])}</p>
      <ul class="tools">{tools}</ul>
    </div>
  </section>

  <section id="server" aria-labelledby="server-h">
    <h2 id="server-h">{e(t['server_h'])}</h2>
    <p class="lead">{e(t['server_p'])}</p>
    <div class="scroll"><table>
      <thead><tr><th scope="col">{e(c1)}</th><th scope="col">{e(c2)}</th><th scope="col">{e(c3)}</th></tr></thead>
      <tbody>{rows}</tbody>
    </table></div>
    <p class="note">{e(t['server_note'])}</p>
  </section>

  <section id="faq" aria-labelledby="faq-h">
    <h2 id="faq-h">{e(t['faq_h'])}</h2>
    <div class="faq">{faq}</div>
  </section>

  <section class="end" aria-labelledby="end-h">
    <h2 id="end-h">{e(t['end_h'])}</h2>
    <p class="lead">{e(t['end_p'])}</p>
    {command(lang, t, 'cmd-end')}
    <div class="ctas"><a class="btn" href="{REPO}">{e(t['cta2'])}</a></div>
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

Measured on a DigitalOcean $4 droplet (512 MiB, 1 vCPU, Ubuntu 24.04): panel memory about 12 to 28 MiB, install in 96 s, an image deploy in 2 s.

Install, on a fresh Ubuntu 22.04, Ubuntu 24.04 or Debian 12 server, as root:

    {install}

## Pages

- [Home, English]({origin}/en/)
- [Inicio, español]({origin}/es/)

## Source and docs

- [Repository]({repo})
- [README: features, install, API, MCP and CLI]({repo}#readme)
- [Moving from Coolify]({repo}#moving-to-roolify)
- [Resource use and server size]({repo}#resource-use)
"""


def main():
    every = [{l: l + "/" for l in T}] + [p["path"] for p in PAGES]
    for lang in T:
        (HERE / lang).mkdir(exist_ok=True)
        (HERE / lang / "index.html").write_text(page(lang), encoding="utf-8")
        for p in PAGES:
            out = HERE / p["path"][lang]
            out.mkdir(parents=True, exist_ok=True)
            (out / "index.html").write_text(article(p, lang), encoding="utf-8")
    (HERE / "index.html").write_text(ROOT.format(origin=ORIGIN), encoding="utf-8")
    urls = "".join(
        f"<url><loc>{ORIGIN}/{paths[lang]}</loc>"
        + "".join(f'<xhtml:link rel="alternate" hreflang="{h}" href="{ORIGIN}/{u}"/>' for h, u in paths.items())
        + "</url>"
        for paths in every
        for lang in T
    )
    (HERE / "sitemap.xml").write_text(
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">'
        f"{urls}</urlset>\n",
        encoding="utf-8",
    )
    (HERE / "robots.txt").write_text(f"User-agent: *\nAllow: /\n\nSitemap: {ORIGIN}/sitemap.xml\n", encoding="utf-8")
    (HERE / "llms.txt").write_text(LLMS.format(origin=ORIGIN, repo=REPO, install=INSTALL), encoding="utf-8")


if __name__ == "__main__":
    main()
