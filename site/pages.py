"""The guide pages: their paths and copy per language.

Block text is HTML written here by hand. `[[migrate]]`, `[[alt]]`, `[[compare]]`
and `[[mcp]]` become links to that page in the reader's language.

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

MCP_ADD = (
    "claude mcp add --transport http roolify https://panel.example.com/api/mcp \\\n"
    '  --header "Authorization: Bearer $ROOLIFY_TOKEN"'
)
MCP_JSON = """{
  "mcpServers": {
    "roolify": {
      "type": "http",
      "url": "https://panel.example.com/api/mcp",
      "headers": { "Authorization": "Bearer rlf_..." }
    }
  }
}"""

# Every tool of src/controllers/mcp.rs, grouped for a reader. build.py fails
# when this list and that file disagree on a name or on which tools confirm.
# (name, asks for confirm, English, Spanish)
MCP_TOOLS = [
    (("Look around", "Ver qué hay"), [
        ("list_apps", False, "Components with their kind, domain and current deployment.", "Componentes con su tipo, dominio y deployment actual."),
        ("list_components", False, "Components with their App, role, image, domain and port.", "Componentes con su App, rol, imagen, dominio y puerto."),
        ("get_component", False, "One component: source, port, domains, server and volumes.", "Un componente: fuente, puerto, dominios, servidor y volúmenes."),
        ("list_projects", False, "Projects, by slug and name.", "Proyectos, por slug y nombre."),
        ("list_servers", False, "The servers an App can run on.", "Los servidores donde puede correr una App."),
    ]),
    (("Create and deploy", "Crear y hacer deploy"), [
        ("create_project", False, "Create a project, with a production environment.", "Crea un proyecto, con un entorno production."),
        ("create_environment", False, "Add an environment to a project.", "Agrega un entorno a un proyecto."),
        ("create_app", False, "Create an App, the group its components go in.", "Crea una App, el grupo donde van sus componentes."),
        ("create_component", False, "Add a component to an App, from an image or a Git repository.", "Agrega un componente a una App, desde una imagen o un repositorio Git."),
        ("apply_compose", False, "Keep an App as a docker-compose.yml says, one component per service.", "Mantiene una App como dice un docker-compose.yml, un componente por servicio."),
        ("update_component", False, "Change a component's source, port, domains, role or command.", "Cambia la fuente, el puerto, los dominios, el rol o el comando de un componente."),
        ("add_volume", False, "Add a volume to a component. It mounts on the next deploy.", "Agrega un volumen a un componente. Se monta en el siguiente deploy."),
        ("create_database", False, "Create a database with a volume and a generated password.", "Crea una base de datos con volumen y contraseña generada."),
        ("deploy", False, "Queue a deploy of a component, or of every component of an App.", "Encola el deploy de un componente o de todos los de una App."),
        ("list_deployments", False, "A component's deploys, newest first.", "Los deploys de un componente, del más nuevo al más viejo."),
        ("get_deployment", False, "A deployment's status, error and log lines.", "El estado, el error y los logs de un deployment."),
        ("cancel_deployment", False, "Cancel a queued deploy, or stop one still cloning or building.", "Cancela un deploy en cola, o detiene uno que aún clona o hace build."),
        ("rollback", True, "Serve an earlier successful deploy's image again, without a rebuild.", "Vuelve a servir la imagen de un deploy anterior, sin rebuild."),
    ]),
    (("Run", "Operar"), [
        ("get_logs", False, "The last lines a component's running containers printed.", "Las últimas líneas que imprimieron los contenedores de un componente."),
        ("start", False, "Start a stopped component.", "Arranca un componente detenido."),
        ("restart", False, "Restart a component.", "Reinicia un componente."),
        ("stop", True, "Stop a component.", "Detiene un componente."),
        ("delete_component", True, "Delete a component. Its volumes stay on the server.", "Borra un componente. Sus volúmenes quedan en el servidor."),
    ]),
    (("Variables and domains", "Variables y dominios"), [
        ("list_variables", False, "The names of a component's variables, never their values.", "Los nombres de las variables de un componente, nunca sus valores."),
        ("set_variable", False, "Set a variable. It applies on the next deploy.", "Define una variable. Aplica en el siguiente deploy."),
        ("delete_variable", True, "Remove a variable.", "Quita una variable."),
        ("link_database", True, "Write a database's connection URL as a variable of a component. Asks first only to overwrite.", "Escribe la URL de conexión de una base de datos como variable de un componente. Solo pregunta antes de sobrescribir."),
        ("set_domain", False, "Set a component's domain.", "Define el dominio de un componente."),
        ("set_domains", False, "Replace the extra domains a component also answers on.", "Reemplaza los dominios extra en los que también responde un componente."),
    ]),
    (("Backups and data", "Backups y datos"), [
        ("list_backups", False, "A component's backup schedule and its last ten backups.", "La programación de backups de un componente y sus últimos diez backups."),
        ("backup_now", False, "Back up a component now.", "Hace un backup del componente ahora."),
        ("restore_backup", True, "Put a backup back into its component, replacing its data.", "Restaura un backup en su componente y reemplaza sus datos."),
        ("import_dump", True, "Load a database dump from an https URL or the backup storage.", "Carga un dump de base de datos desde una URL https o el storage de backups."),
        ("get_import", False, "A dump import's status, error and log.", "El estado, el error y el log de la importación de un dump."),
    ]),
    (("Move from another platform", "Venir de otra plataforma"), [
        ("import_plan", False, "Read Coolify, Dokploy, CapRover, Dokku or a repository and plan what Roolify would make. Makes nothing.", "Lee Coolify, Dokploy, CapRover, Dokku o un repositorio y planea lo que Roolify crearía. No crea nada."),
        ("import_apply", True, "Make the picked items of a plan. Nothing deploys.", "Crea los elementos elegidos de un plan. No hace deploy de nada."),
        ("adopt_candidates", False, "The running PostgreSQL and Redis containers Roolify does not manage yet.", "Los contenedores PostgreSQL y Redis en ejecución que Roolify aún no gestiona."),
        ("adopt_database", True, "Adopt a running database container in place. Nothing restarts and no data moves.", "Adopta en su lugar un contenedor de base de datos en ejecución. Nada se reinicia y ningún dato se mueve."),
        ("import_copy", True, "Copy the data of a database Roolify does not manage into an empty one.", "Copia los datos de una base que Roolify no gestiona a una vacía."),
        ("coolify_leftovers", False, "List what Coolify leaves on a server. Removes nothing.", "Lista lo que Coolify deja en un servidor. No borra nada."),
    ]),
]
MCP_COUNT = sum(len(tools) for _, tools in MCP_TOOLS)


def mcp_tables(lang):
    i = 0 if lang == "en" else 1
    head = [("Tool", "What it does"), ("Tool", "Qué hace")][i]
    asks = (" <strong>Asks first.</strong>", " <strong>Pregunta antes.</strong>")[i]
    out = []
    for names, tools in MCP_TOOLS:
        out.append(("p", f"<strong>{names[i]}</strong>"))
        # link_database says when it asks in its own text.
        out.append(("table", head, [(f"<code>{n}</code>", t[i] + (asks if c and n != "link_database" else "")) for n, c, *t in tools], "plain"))
    return out


MCPPAGE = {
    "key": "mcp",
    "path": {"en": "en/mcp/", "es": "es/mcp/"},
    "en": {
        "nav": "MCP server",
        "title": "Roolify MCP server: let your AI agent deploy to your own server",
        "desc": f"Roolify has an MCP server built in. Connect Claude Code, Cursor or any MCP client and it can create Apps, deploy, read logs and run backups through {MCP_COUNT} tools.",
        "eyebrow": "Guide",
        "h1": "Let your AI agent deploy with the Roolify MCP server",
        "lead": f"Every Roolify panel is also an MCP server, at <code>/api/mcp</code>. There is nothing else to install. An agent gets {MCP_COUNT} tools, and the ones that destroy or interrupt something do nothing until you say yes.",
        "sections": [
            ("Connect your agent", [("steps", [
                ("Create a token", "In the panel, open Settings &gt; API and create a token. It is shown once. Pick the Viewer role for an agent that should only read, and limit the token to some projects if you want."),
                ("Register the panel in Claude Code", "Run this on your machine, with your panel's address and the token in <code>ROOLIFY_TOKEN</code>."),
            ]), ("pre", MCP_ADD),
                ("p", "A client that reads an <code>mcpServers</code> file, such as Cursor, takes the same address and header:"),
                ("pre", MCP_JSON),
                ("p", "Then ask in plain words: <em>deploy the blog and show me the logs if it fails</em>."),
            ]),
            ("What the agent cannot do without you", [("ul", [
                "<strong>Destructive tools ask first.</strong> Called without <code>confirm: true</code>, they answer what they would do and change nothing, so the agent can ask you.",
                "<strong>A Viewer token only reads.</strong> It never sees the tools that change something, nor <code>get_logs</code> and <code>get_import</code>, which read what your Apps print.",
                "<strong>A token limited to some projects</strong> reaches only those. Anything else answers <code>not found</code>.",
                "<strong>Secrets stay sealed.</strong> The agent reads the names of your variables, never their values.",
                "<strong>Compose Apps are created in the panel.</strong> The agent cannot create one.",
            ])]),
            (f"The {MCP_COUNT} tools", mcp_tables("en")),
            ("How it speaks", [
                ("p", "The server speaks MCP over Streamable HTTP and answers with JSON. It opens no event stream, takes one JSON-RPC message per request, and refuses a browser request that comes from another site. Each tool calls one endpoint of the JSON API, so anything the agent does, a script can do too."),
            ]),
            ("Start", [("install",), ("p", f'The full reference is in the <a href="{REPO}#mcp-server">README</a>. Coming from Coolify? Read [[migrate]].')]),
        ],
    },
    "es": {
        "nav": "Servidor MCP",
        "title": "Servidor MCP de Roolify: tu agente de IA hace deploy en tu propio servidor",
        "desc": f"Roolify trae un servidor MCP incluido. Conecta Claude Code, Cursor o cualquier cliente MCP y podrá crear Apps, hacer deploy, leer logs y correr backups con {MCP_COUNT} tools.",
        "eyebrow": "Guía",
        "h1": "Deja que tu agente de IA haga deploy con el servidor MCP de Roolify",
        "lead": f"Cada panel de Roolify es también un servidor MCP, en <code>/api/mcp</code>. No hay nada más que instalar. Un agente recibe {MCP_COUNT} tools, y las que destruyen o interrumpen algo no hacen nada hasta que dices que sí.",
        "sections": [
            ("Conecta tu agente", [("steps", [
                ("Crea un token", "En el panel, abre Settings &gt; API y crea un token. Se muestra una sola vez. Elige el rol Viewer para un agente que solo debe leer, y limita el token a algunos proyectos si quieres."),
                ("Registra el panel en Claude Code", "Corre esto en tu máquina, con la dirección de tu panel y el token en <code>ROOLIFY_TOKEN</code>."),
            ]), ("pre", MCP_ADD),
                ("p", "Un cliente que lee un archivo <code>mcpServers</code>, como Cursor, usa la misma dirección y el mismo header:"),
                ("pre", MCP_JSON),
                ("p", "Después pídelo con tus palabras: <em>haz deploy del blog y muéstrame los logs si falla</em>."),
            ]),
            ("Lo que el agente no puede hacer sin ti", [("ul", [
                "<strong>Las tools destructivas preguntan antes.</strong> Sin <code>confirm: true</code> responden qué harían y no cambian nada, así el agente te puede preguntar.",
                "<strong>Un token Viewer solo lee.</strong> Nunca ve las tools que cambian algo, ni <code>get_logs</code> y <code>get_import</code>, que leen lo que imprimen tus Apps.",
                "<strong>Un token limitado a algunos proyectos</strong> solo llega a esos. Todo lo demás responde <code>not found</code>.",
                "<strong>Los secretos quedan sellados.</strong> El agente lee los nombres de tus variables, nunca sus valores.",
                "<strong>Las Apps de Compose se crean en el panel.</strong> El agente no puede crear una.",
            ])]),
            (f"Las {MCP_COUNT} tools", mcp_tables("es")),
            ("Cómo habla", [
                ("p", "El servidor habla MCP sobre Streamable HTTP y responde con JSON. No abre un stream de eventos, recibe un mensaje JSON-RPC por request y rechaza un request de navegador que viene de otro sitio. Cada tool llama a un endpoint de la API JSON, así que todo lo que hace el agente también lo puede hacer un script."),
            ]),
            ("Empieza", [("install",), ("p", f'La referencia completa está en el <a href="{REPO}#mcp-server">README</a>. ¿Vienes de Coolify? Lee [[migrate]].')]),
        ],
    },
}

PAGES = [MIGRATE, ALT, COMPARE, MCPPAGE]
