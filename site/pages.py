"""The guide pages: their paths and copy per language.

Block text is HTML written here by hand. `[[home]]`, `[[migrate]]`, `[[alt]]`
and `[[compare]]` become links to that page in the reader's language.

Facts about Coolify and Dokploy come from their own docs and READMEs, read
on 2026-12-19; each comparison table names its sources under it.
"""

REPO = "https://github.com/cafadev/roolify"
TUNNEL = "ssh -L 8880:127.0.0.1:8880 root@your-server"

SRC_COOLIFY_DOCS = "https://coolify.io/docs/get-started/installation"
SRC_COOLIFY_REPO = "https://github.com/coollabsio/coolify"
SRC_DOKPLOY_DOCS = "https://docs.dokploy.com/docs/core/installation"
SRC_DOKPLOY_REPO = "https://github.com/Dokploy/dokploy"


def sources(label, measured):
    return (
        "p",
        f'<small>{label} <a href="{SRC_COOLIFY_DOCS}">Coolify docs</a>, <a href="{SRC_COOLIFY_REPO}">Coolify README</a>, '
        f'<a href="{SRC_DOKPLOY_DOCS}">Dokploy docs</a>, <a href="{SRC_DOKPLOY_REPO}">Dokploy README</a>, '
        f'<a href="{REPO}#resource-use">Roolify README</a>. {measured}</small>',
    )


MIGRATE = {
    "key": "migrate",
    "path": {"en": "en/migrate-from-coolify/", "es": "es/migrar-desde-coolify/"},
    "en": {
        "nav": "Migrate from Coolify",
        "title": "Migrate from Coolify to Roolify, one domain at a time",
        "desc": "Move a live Coolify server to Roolify without a maintenance window: import your Apps, hand over ports 80 and 443, serve one domain, and send it back if needed.",
        "eyebrow": "Guide",
        "h1": "Migrate from Coolify, one domain at a time",
        "lead": "Roolify installs next to Coolify, on the same server. It takes ports 80 and 443 and keeps sending every domain to Coolify until you move it. Each step can be undone.",
        "sections": [
            ("What you need", [("ul", [
                "A server running Coolify 4, with root access over SSH.",
                "A Coolify API token that can read its applications and databases.",
                "A few minutes in which visitors may see errors for some seconds, during the handover.",
            ])]),
            ("The six steps", [("steps", [
                ("Install Roolify next to Coolify", "Run the install command on the Coolify server. Coolify's proxy still holds ports 80 and 443, so the panel answers only on <code>127.0.0.1:8880</code>. Open it through an SSH tunnel, <code>" + TUNNEL + "</code>, then visit <code>http://localhost:8880</code>."),
                ("Import your Apps", "In Settings &gt; Import &gt; Coolify, give Coolify's address and the token. Roolify shows a preview and creates only what you tick. Nothing deploys yet, and the token is used for that read and never stored."),
                ("Hand over ports 80 and 443", "In Settings &gt; Proxy, the preview says what will change. Roolify's Caddy takes the ports and forwards every listed domain to Coolify's proxy. If the handover fails, Coolify keeps serving."),
                ("Deploy one App and serve its domain", "Deploy the App in Roolify, then press Serve from Roolify on its domain. Every other domain stays on Coolify."),
                ("Check it, and send it back if something is off", "Send back to Coolify returns that domain with one click. Restore Coolify's proxy gives the ports back for every domain."),
                ("Read the leftovers before you switch Coolify off", "Settings &gt; Servers &gt; Coolify leftovers lists what Coolify leaves on the server and marks each item as in use, safe to remove, or to check by hand. It removes nothing."),
            ])]),
            ("What comes over, and what does not", [
                ("ul", [
                    "<strong>Comes over:</strong> applications built with Nixpacks, Railpack, a Dockerfile or as static sites, standalone databases, domains and variables.",
                    "<strong>Databases:</strong> adopt a running database in place, with no dump, or copy its data into a new one.",
                    "<strong>Does not come over:</strong> Docker Compose applications and Coolify's one-click services. Paste the compose file into a new Compose App, or install the service from Roolify's catalog.",
                    "<strong>Scheduled backups</strong> stop with Coolify. Set a backup schedule in Roolify before you switch it off; the leftovers page warns about each database without one.",
                ]),
            ]),
            ("If your domains sit behind a Cloudflare Tunnel", [
                ("p", "Coolify then has them as <code>http://</code>. The import lists those domains as plain HTTP, so Roolify serves them with no redirect to HTTPS and no certificate request. You can switch a listed domain between plain HTTP and HTTPS on the Proxy page."),
            ]),
            ("Coolify on another server", [
                ("p", "Roolify can also run on a server of its own and take over a Coolify server it manages over SSH. The Apps stay where they are and no DNS record changes. The steps are the same, with that server picked at the top of the Proxy page."),
            ]),
            ("Start", [("install",), ("p", f'The full reference is in the <a href="{REPO}#move-from-coolify-on-the-same-server">README</a>. Not sure Roolify fits? Read [[alt]].')]),
        ],
    },
    "es": {
        "nav": "Migrar desde Coolify",
        "title": "Migra de Coolify a Roolify, dominio por dominio",
        "desc": "Pasa un servidor Coolify en producción a Roolify sin ventana de mantenimiento: importa tus Apps, entrega los puertos 80 y 443, sirve un dominio y devuélvelo si hace falta.",
        "eyebrow": "Guía",
        "h1": "Migra desde Coolify, dominio por dominio",
        "lead": "Roolify se instala junto a Coolify, en el mismo servidor. Toma los puertos 80 y 443 y le sigue enviando cada dominio a Coolify hasta que lo muevas. Cada paso se puede deshacer.",
        "sections": [
            ("Lo que necesitas", [("ul", [
                "Un servidor con Coolify 4 y acceso root por SSH.",
                "Un token de la API de Coolify que pueda leer sus aplicaciones y bases de datos.",
                "Unos minutos en los que los visitantes pueden ver errores por unos segundos, durante la entrega de los puertos.",
            ])]),
            ("Los seis pasos", [("steps", [
                ("Instala Roolify junto a Coolify", "Corre el comando de instalación en el servidor de Coolify. El proxy de Coolify sigue con los puertos 80 y 443, así que el panel responde solo en <code>127.0.0.1:8880</code>. Ábrelo por un túnel SSH, <code>" + TUNNEL + "</code>, y entra a <code>http://localhost:8880</code>."),
                ("Importa tus Apps", "En Settings &gt; Import &gt; Coolify, pon la dirección de Coolify y el token. Roolify muestra una vista previa y crea solo lo que marques. Todavía no hace deploy de nada, y el token se usa para esa lectura y no se guarda."),
                ("Entrega los puertos 80 y 443", "En Settings &gt; Proxy, la vista previa dice qué va a cambiar. El Caddy de Roolify toma los puertos y reenvía cada dominio listado al proxy de Coolify. Si la entrega falla, Coolify sigue sirviendo."),
                ("Haz deploy de una App y sirve su dominio", "Haz deploy de la App en Roolify y pulsa Serve from Roolify en su dominio. Los demás dominios se quedan en Coolify."),
                ("Compruébalo, y devuélvelo si algo falla", "Send back to Coolify devuelve ese dominio con un clic. Restore Coolify's proxy regresa los puertos para todos los dominios."),
                ("Lee lo que queda antes de apagar Coolify", "Settings &gt; Servers &gt; Coolify leftovers lista lo que Coolify deja en el servidor y marca cada cosa como en uso, segura de borrar o para revisar a mano. No borra nada."),
            ])]),
            ("Qué pasa a Roolify y qué no", [
                ("ul", [
                    "<strong>Pasa:</strong> aplicaciones con build de Nixpacks, Railpack, Dockerfile o sitios estáticos, bases de datos standalone, dominios y variables.",
                    "<strong>Bases de datos:</strong> adopta una base de datos en su sitio, sin dump, o copia sus datos a una nueva.",
                    "<strong>No pasa:</strong> las aplicaciones Docker Compose ni los servicios de un clic de Coolify. Pega el archivo compose en una App Compose nueva, o instala el servicio desde el catálogo de Roolify.",
                    "<strong>Los backups programados</strong> se detienen con Coolify. Programa los backups en Roolify antes de apagarlo; la página de leftovers avisa de cada base de datos que no tenga uno.",
                ]),
            ]),
            ("Si tus dominios están detrás de un Cloudflare Tunnel", [
                ("p", "En ese caso Coolify los tiene como <code>http://</code>. El import lista esos dominios como plain HTTP, así que Roolify los sirve sin redirect a HTTPS y sin pedir certificado. En la página Proxy puedes cambiar un dominio listado entre plain HTTP y HTTPS."),
            ]),
            ("Coolify en otro servidor", [
                ("p", "Roolify también puede correr en un servidor propio y relevar a un servidor Coolify que gestiona por SSH. Las Apps se quedan donde están y no cambia ningún registro DNS. Los pasos son los mismos, eligiendo ese servidor arriba en la página Proxy."),
            ]),
            ("Empieza", [("install",), ("p", f'La referencia completa está en el <a href="{REPO}#move-from-coolify-on-the-same-server">README</a>. ¿Dudas de si Roolify te sirve? Lee [[alt]].')]),
        ],
    },
}

ALT = {
    "key": "alt",
    "path": {"en": "en/coolify-alternative/", "es": "es/alternativa-a-coolify/"},
    "en": {
        "nav": "Coolify alternative",
        "title": "Coolify alternative for small servers | Roolify",
        "desc": "Roolify is an open-source Coolify alternative in one Rust binary. See when it fits, when Coolify is the better choice, and how to try it without leaving Coolify.",
        "eyebrow": "Coolify alternative",
        "h1": "A Coolify alternative that leaves the server to your apps",
        "lead": "Roolify covers the features most people use from Coolify, in a single Rust binary with SQLite. It is younger and smaller. This page says where that helps and where it does not.",
        "sections": [
            ("Roolify fits when the server is small", [
                ("p", "Coolify's docs ask for 2 CPU cores, 2 GB of memory and 10 GB of disk. They add that it can run on 512 MB, \"but this is not recommended\". Roolify's panel idles at about 12 to 28 MiB, measured on a 512 MiB droplet, and that size is a supported one."),
                ("table", ("", "Coolify", "Roolify"), [
                    ("Stated minimum memory", "2 GB", "512 MB to run images; 1 GB to build from Git"),
                    ("Stated minimum disk", "10 GB", "10 GB; 25 GB to build from Git"),
                    ("Panel memory at rest", "Not measured by us", "About 12 to 28 MiB"),
                    ("License", "Apache-2.0", "Apache-2.0"),
                ]),
                sources("Sources, read on 2026-12-19:", "Roolify's figures were measured on a DigitalOcean $4 droplet."),
            ]),
            ("It also fits when you want a way back", [
                ("p", "Roolify imports your Apps and databases from Coolify and takes over a live server one domain at a time. Any domain goes back to Coolify with one click. See [[migrate]]."),
            ]),
            ("Coolify is the better choice when", [
                ("ul", [
                    "<strong>You want a mature project.</strong> Roolify's first release was in December 2026 and it has not reached 1.0. Coolify has years of use behind it and a much larger community.",
                    "<strong>Your server does not run Ubuntu or Debian.</strong> Coolify supports Red Hat based systems, SUSE, Arch, Alpine and Raspberry Pi OS. Roolify supports Ubuntu 22.04, Ubuntu 24.04 and Debian 12.",
                    "<strong>You want someone else to host the panel.</strong> Coolify offers a managed Coolify Cloud. Roolify has no hosted plan.",
                    "<strong>You rely on services that need the host.</strong> Of Coolify's 359 templates, 324 install in Roolify. The other 35 need privileged access, the host network or the Docker socket.",
                ]),
            ]),
            ("Try it without leaving Coolify", [
                ("p", "Install Roolify on the same server, import one App and serve one domain. If you do not like it, Restore gives the ports back to Coolify. For a third option, read [[compare]]."),
                ("install",),
            ]),
        ],
    },
    "es": {
        "nav": "Alternativa a Coolify",
        "title": "Alternativa a Coolify para servidores pequeños | Roolify",
        "desc": "Roolify es una alternativa open source a Coolify en un solo binario de Rust. Mira cuándo conviene, cuándo Coolify es mejor opción y cómo probarlo sin salir de Coolify.",
        "eyebrow": "Alternativa a Coolify",
        "h1": "Una alternativa a Coolify que le deja el servidor a tus apps",
        "lead": "Roolify cubre las funciones que más se usan de Coolify, en un solo binario de Rust con SQLite. Es más joven y más pequeño. Esta página dice dónde eso ayuda y dónde no.",
        "sections": [
            ("Roolify conviene cuando el servidor es pequeño", [
                ("p", "La documentación de Coolify pide 2 núcleos de CPU, 2 GB de memoria y 10 GB de disco. Agrega que puede correr con 512 MB, pero que no lo recomienda. El panel de Roolify ocupa entre 12 y 28 MiB en reposo, medido en un droplet de 512 MiB, y ese tamaño está soportado."),
                ("table", ("", "Coolify", "Roolify"), [
                    ("Memoria mínima declarada", "2 GB", "512 MB para correr imágenes; 1 GB para build desde Git"),
                    ("Disco mínimo declarado", "10 GB", "10 GB; 25 GB para build desde Git"),
                    ("Memoria del panel en reposo", "No la medimos", "Entre 12 y 28 MiB"),
                    ("Licencia", "Apache-2.0", "Apache-2.0"),
                ]),
                sources("Fuentes, leídas el 2026-12-19:", "Las cifras de Roolify se midieron en un droplet de $4 de DigitalOcean."),
            ]),
            ("También conviene si quieres un camino de vuelta", [
                ("p", "Roolify importa tus Apps y bases de datos desde Coolify y releva a un servidor en producción dominio por dominio. Cualquier dominio vuelve a Coolify con un clic. Mira [[migrate]]."),
            ]),
            ("Coolify es mejor opción cuando", [
                ("ul", [
                    "<strong>Quieres un proyecto maduro.</strong> El primer release de Roolify salió en diciembre de 2026 y aún no llega a la 1.0. Coolify lleva años en uso y tiene una comunidad mucho mayor.",
                    "<strong>Tu servidor no corre Ubuntu ni Debian.</strong> Coolify soporta sistemas basados en Red Hat, SUSE, Arch, Alpine y Raspberry Pi OS. Roolify soporta Ubuntu 22.04, Ubuntu 24.04 y Debian 12.",
                    "<strong>Quieres que otro aloje el panel.</strong> Coolify ofrece Coolify Cloud, gestionado. Roolify no tiene plan alojado.",
                    "<strong>Dependes de servicios que necesitan el host.</strong> De los 359 templates de Coolify, 324 se instalan en Roolify. Los otros 35 necesitan acceso privilegiado, la red del host o el socket de Docker.",
                ]),
            ]),
            ("Pruébalo sin salir de Coolify", [
                ("p", "Instala Roolify en el mismo servidor, importa una App y sirve un dominio. Si no te convence, Restore le regresa los puertos a Coolify. Para una tercera opción, lee [[compare]]."),
                ("install",),
            ]),
        ],
    },
}

COMPARE = {
    "key": "compare",
    "path": {"en": "en/compare/coolify-vs-dokploy/", "es": "es/comparar/coolify-vs-dokploy/"},
    "en": {
        "nav": "Coolify vs Dokploy",
        "title": "Coolify vs Dokploy vs Roolify: an honest comparison",
        "desc": "Coolify, Dokploy and Roolify side by side: server requirements, license, proxy, previews, MCP, multi-server and migration, each row with its source.",
        "eyebrow": "Comparison",
        "h1": "Coolify vs Dokploy, and where Roolify fits",
        "lead": "All three are open-source panels that deploy your apps on your own server. This table keeps to what each project states in its own docs, plus what we measured for Roolify. We make Roolify, so read it with that in mind.",
        "sections": [
            ("Side by side", [
                ("table", ("", "Coolify", "Dokploy", "Roolify"), [
                    ("License", "Apache-2.0", "Apache-2.0, with a proprietary directory under its own license", "Apache-2.0"),
                    ("Stated minimum server", "2 cores, 2 GB memory, 10 GB disk", "2 GB memory, 30 GB disk", "512 MB memory, 10 GB disk; 1 GB and 25 GB to build from Git"),
                    ("Reverse proxy", "Not named in its README", "Traefik", "Caddy"),
                    ("Supported systems", "Debian and Ubuntu, Red Hat based, SUSE, Arch, Alpine, Raspberry Pi OS", "Ubuntu 18.04 to 24.04, Debian 10 to 12, Fedora 40, CentOS 8 and 9", "Ubuntu 22.04 and 24.04, Debian 12"),
                    ("Pull request previews", "Yes", "Yes", "Yes"),
                    ("MCP server for AI agents", "Yes", "Yes", "Yes, built into the panel"),
                    ("Several servers over SSH", "Yes", "Yes", "Yes"),
                    ("Docker Swarm", "Not found in the pages we read", "Yes", "Yes"),
                    ("Import from another platform", "Not found in the pages we read", "Dokploy to Dokploy", "Coolify, Dokploy, CapRover, Dokku, and Heroku, Render, Fly.io or Railway files"),
                    ("Hosted plan", "Coolify Cloud", "Dokploy Cloud", "None"),
                ]),
                sources("Sources, read on 2026-12-19:", "\"Not found\" means the pages we read do not say it, not that the feature is missing."),
            ]),
            ("Pick Coolify when", [("p", "you want the largest community, the widest choice of operating systems, or a managed cloud that runs the panel for you.")]),
            ("Pick Dokploy when", [("p", "you want Docker Swarm and multi-node setups documented from the installer on, and Traefik as the proxy you already know.")]),
            ("Pick Roolify when", [
                ("p", "the server is small, or you are already on Coolify or Dokploy and want to move without a maintenance window. The panel idles at about 12 to 28 MiB on a 512 MiB droplet, and it imports from both. Accept that it is young."),
                ("p", "Next: [[migrate]], or the longer case in [[alt]]."),
                ("install",),
            ]),
        ],
    },
    "es": {
        "nav": "Coolify vs Dokploy",
        "title": "Coolify vs Dokploy vs Roolify: una comparación honesta",
        "desc": "Coolify, Dokploy y Roolify lado a lado: requisitos del servidor, licencia, proxy, previews, MCP, varios servidores y migración, cada fila con su fuente.",
        "eyebrow": "Comparación",
        "h1": "Coolify vs Dokploy, y dónde encaja Roolify",
        "lead": "Los tres son paneles open source que hacen deploy de tus apps en tu propio servidor. Esta tabla se limita a lo que cada proyecto declara en su documentación, más lo que medimos de Roolify. Roolify es nuestro, así que léela con eso en mente.",
        "sections": [
            ("Lado a lado", [
                ("table", ("", "Coolify", "Dokploy", "Roolify"), [
                    ("Licencia", "Apache-2.0", "Apache-2.0, con un directorio propietario bajo su propia licencia", "Apache-2.0"),
                    ("Servidor mínimo declarado", "2 núcleos, 2 GB de memoria, 10 GB de disco", "2 GB de memoria, 30 GB de disco", "512 MB de memoria, 10 GB de disco; 1 GB y 25 GB para build desde Git"),
                    ("Reverse proxy", "Su README no lo nombra", "Traefik", "Caddy"),
                    ("Sistemas soportados", "Debian y Ubuntu, basados en Red Hat, SUSE, Arch, Alpine, Raspberry Pi OS", "Ubuntu 18.04 a 24.04, Debian 10 a 12, Fedora 40, CentOS 8 y 9", "Ubuntu 22.04 y 24.04, Debian 12"),
                    ("Previews por pull request", "Sí", "Sí", "Sí"),
                    ("Servidor MCP para agentes de IA", "Sí", "Sí", "Sí, dentro del panel"),
                    ("Varios servidores por SSH", "Sí", "Sí", "Sí"),
                    ("Docker Swarm", "No aparece en las páginas que leímos", "Sí", "Sí"),
                    ("Importar desde otra plataforma", "No aparece en las páginas que leímos", "De Dokploy a Dokploy", "Coolify, Dokploy, CapRover, Dokku, y archivos de Heroku, Render, Fly.io o Railway"),
                    ("Plan alojado", "Coolify Cloud", "Dokploy Cloud", "Ninguno"),
                ]),
                sources("Fuentes, leídas el 2026-12-19:", "\"No aparece\" significa que las páginas que leímos no lo dicen, no que la función falte."),
            ]),
            ("Elige Coolify cuando", [("p", "quieres la comunidad más grande, la mayor variedad de sistemas operativos o una nube gestionada que corra el panel por ti.")]),
            ("Elige Dokploy cuando", [("p", "quieres Docker Swarm y varios nodos documentados desde el instalador, y Traefik como el proxy que ya conoces.")]),
            ("Elige Roolify cuando", [
                ("p", "el servidor es pequeño, o ya estás en Coolify o Dokploy y quieres mudarte sin ventana de mantenimiento. El panel ocupa entre 12 y 28 MiB en reposo en un droplet de 512 MiB, e importa desde los dos. Acepta que es joven."),
                ("p", "Sigue con [[migrate]], o con el caso completo en [[alt]]."),
                ("install",),
            ]),
        ],
    },
}

PAGES = [MIGRATE, ALT, COMPARE]
