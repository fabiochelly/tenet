//! Traductions des descriptions des clés de settings.json (tirées des commentaires de
//! `Settings`) : anglais et espagnol, lues par `t_doc`.

pub const TABLE: &[(&str, &str, &str)] = &[
    (
        "Multibuffer (résultats, problèmes, modifications réunis dans un onglet éditable) : lignes de contexte montrées de part et d'autre de chaque endroit.",
        "Multibuffer (results, problems, changes gathered in one editable tab): lines of context shown on each side of every place.",
        "Multibuffer (resultados, problemas, cambios reunidos en una pestaña editable): líneas de contexto mostradas a cada lado de cada lugar.",
    ),
    (
        "Multibuffer : lignes ajoutées à un extrait par ses boutons ↑ et ↓.",
        "Multibuffer: lines added to an excerpt by its ↑ and ↓ buttons.",
        "Multibuffer: líneas añadidas a un extracto con sus botones ↑ y ↓.",
    ),
    (
        "Langue de l'interface : « auto » (celle du système), « fr », « en » ou « es ».",
        "Interface language: “auto” (the system's), “fr”, “en” or “es”.",
        "Idioma de la interfaz: «auto» (el del sistema), «fr», «en» o «es».",
    ),
    (
        "Police de code (famille fontconfig) ; à défaut, la première de MonoLisa, JetBrains Mono…",
        "Code font (fontconfig family); otherwise the first of MonoLisa, JetBrains Mono…",
        "Fuente del código (familia fontconfig); si no, la primera de MonoLisa, JetBrains Mono…",
    ),
    (
        "Police de l'interface (menus, onglets, panneaux) : un nom de famille installée. À défaut, celle du système : San Francisco sur macOS, Segoe UI sur Windows, Inter sur Linux.",
        "Interface font (menus, tabs, panels): the name of an installed family. Otherwise the system's: San Francisco on macOS, Segoe UI on Windows, Inter on Linux.",
        "Fuente de la interfaz (menús, pestañas, paneles): el nombre de una familia instalada. Si no, la del sistema: San Francisco en macOS, Segoe UI en Windows, Inter en Linux.",
    ),
    (
        "Taille de la police de code, en points (Ctrl-molette la change le temps de la session).",
        "Code font size, in points (Ctrl-wheel changes it for the session).",
        "Tamaño de la fuente del código, en puntos (Ctrl-rueda lo cambia durante la sesión).",
    ),
    (
        "Taille de la police de l'interface, en points.",
        "Interface font size, in points.",
        "Tamaño de la fuente de la interfaz, en puntos.",
    ),
    (
        "Taille de la police du terminal, en points ; à défaut, celle du code.",
        "Terminal font size, in points; otherwise the code's.",
        "Tamaño de la fuente del terminal, en puntos; si no, el del código.",
    ),
    (
        "Hauteur de ligne de l'éditeur, en multiple de la taille de police.",
        "Editor line height, as a multiple of the font size.",
        "Altura de línea del editor, como múltiplo del tamaño de la fuente.",
    ),
    (
        "Fine ligne entre les méthodes, comme IntelliJ.",
        "Thin line between methods, like IntelliJ.",
        "Línea fina entre los métodos, como en IntelliJ.",
    ),
    (
        "Rainbow brackets : parenthèses, crochets et accolades colorés selon leur profondeur (quatre couleurs du thème, en cycle), pour voir d'un coup d'œil quel signe ferme lequel. Ni ceux des chaînes ni ceux des commentaires.",
        "Rainbow brackets: parentheses, brackets and braces colored by depth (four theme colors, in a cycle), to see at a glance which one closes which. Not those in strings or comments.",
        "Rainbow brackets: paréntesis, corchetes y llaves coloreados según su profundidad (cuatro colores del tema, en ciclo), para ver de un vistazo cuál cierra cuál. Ni los de las cadenas ni los de los comentarios.",
    ),
    (
        "Retour à la ligne automatique : extensions des fichiers dont les longues lignes se coupent au bord de la fenêtre dès l'ouverture (ex. : [\"md\", \"txt\"]). Pour un onglet, Affichage › Retour à la ligne automatique l'active ou le désactive.",
        "Soft wrap: extensions of the files whose long lines wrap at the window edge when opened (e.g. [\"md\", \"txt\"]). For one tab, View › Soft Wrap turns it on or off.",
        "Ajuste de línea: extensiones de los archivos cuyas líneas largas se cortan en el borde de la ventana al abrirlos (p. ej. [\"md\", \"txt\"]). Para una pestaña, Ver › Ajuste de línea lo activa o desactiva.",
    ),
    (
        "Défilement amorti (molette, touches, sauts) ; le pavé tactile reste direct.",
        "Smooth scrolling (wheel, keys, jumps); the trackpad stays direct.",
        "Desplazamiento suave (rueda, teclas, saltos); el panel táctil sigue directo.",
    ),
    (
        "Défilement collant : les lignes d'en-tête des blocs englobants (classe, méthode, if, foreach, fonction anonyme…) restent figées en haut de l'éditeur quand elles en sortent ; un clic y mène.",
        "Sticky scroll: the header lines of the enclosing blocks (class, method, if, foreach, anonymous function…) stay pinned at the top of the editor once they scroll out; a click goes to them.",
        "Desplazamiento fijo: las líneas de cabecera de los bloques que contienen el código (clase, método, if, foreach, función anónima…) quedan fijas arriba del editor cuando salen de la vista; un clic lleva a ellas.",
    ),
    (
        "Nombre maximal de lignes figées par le défilement collant.",
        "Maximum number of lines pinned by sticky scroll.",
        "Número máximo de líneas fijadas por el desplazamiento fijo.",
    ),
    (
        "Minimap à droite de l'éditeur, comme Sublime Text : le fichier en miniature, la zone visible surlignée (clic et glisser pour s'y déplacer).",
        "Minimap on the right of the editor, like Sublime Text: the file in miniature, the visible area highlighted (click and drag to move around).",
        "Minimapa a la derecha del editor, como en Sublime Text: el archivo en miniatura, con la zona visible resaltada (clic y arrastrar para moverse).",
    ),
    (
        "Largeur de la minimap, en points.",
        "Minimap width, in points.",
        "Ancho del minimapa, en puntos.",
    ),
    (
        "Apparence de la minimap : « blocks » (un bloc par caractère, les mots d'un seul tenant) ou « characters » (un pavé par caractère, plus grand).",
        "Minimap look: “blocks” (one block per character, words in one piece) or “characters” (one larger tile per character).",
        "Aspecto del minimapa: «blocks» (un bloque por carácter, las palabras de una pieza) o «characters» (una baldosa por carácter, más grande).",
    ),
    (
        "Lignes par cran de molette.",
        "Lines per wheel notch.",
        "Líneas por paso de la rueda.",
    ),
    (
        "Pavé tactile : multiplicateur de vitesse, et élan au lâcher.",
        "Trackpad: speed multiplier, and inertia on release.",
        "Panel táctil: multiplicador de velocidad e inercia al soltar.",
    ),
    (
        "Aide aux paramètres pendant la saisie d'un appel, et documentation au survol.",
        "Parameter hints while typing a call, and documentation on hover.",
        "Ayuda de parámetros al escribir una llamada, y documentación al pasar el ratón.",
    ),
    (
        "Débogueur, pendant une pause : la valeur de la variable (ou de la sélection) sous la souris, en tête de l'infobulle, dépliable.",
        "Debugger, while paused: the value of the variable (or selection) under the mouse, at the top of the tooltip, expandable.",
        "Depurador, en pausa: el valor de la variable (o de la selección) bajo el ratón, al principio de la información emergente, desplegable.",
    ),
    (
        "Un guillemet ou une parenthèse tapé sur une sélection l'encadre.",
        "A quote or bracket typed over a selection wraps it.",
        "Una comilla o un paréntesis escrito sobre una selección la rodea.",
    ),
    (
        "Emmet : Tab déploie l'abréviation avant le curseur (`ul>li*3`, `div.a#b`, `m10`, `df`) en HTML, en JSX et en CSS ; la liste de complétion la montre déployée.",
        "Emmet: Tab expands the abbreviation before the cursor (`ul>li*3`, `div.a#b`, `m10`, `df`) in HTML, JSX and CSS; the completion list shows it expanded.",
        "Emmet: Tab despliega la abreviatura antes del cursor (`ul>li*3`, `div.a#b`, `m10`, `df`) en HTML, JSX y CSS; la lista de autocompletado la muestra desplegada.",
    ),
    (
        "Où Emmet s'applique : « html », « php » (hors de `<?php ?>`), « twig », « blade », « vue », « jsx », « tsx », « js », « css », « scss », « sass », « less ».",
        "Where Emmet applies: “html”, “php” (outside `<?php ?>`), “twig”, “blade”, “vue”, “jsx”, “tsx”, “js”, “css”, “scss”, “sass”, “less”.",
        "Dónde se aplica Emmet: «html», «php» (fuera de `<?php ?>`), «twig», «blade», «vue», «jsx», «tsx», «js», «css», «scss», «sass», «less».",
    ),
    (
        "Durées de frappe et d'image dans la barre d'état (diagnostic).",
        "Keystroke and frame times in the status bar (diagnostics).",
        "Tiempos de tecleo y de fotograma en la barra de estado (diagnóstico).",
    ),
    (
        "Noms des paramètres devant les valeurs littérales des appels.",
        "Parameter names before the literal values of calls.",
        "Nombres de los parámetros delante de los valores literales de las llamadas.",
    ),
    (
        "Pastilles sur les occurrences du nom sous le curseur.",
        "Marks on the occurrences of the name under the cursor.",
        "Marcas en las apariciones del nombre bajo el cursor.",
    ),
    (
        "Variables inutilisées et code mort atténués, variables réaffectées soulignées.",
        "Unused variables and dead code dimmed, reassigned variables underlined.",
        "Variables sin usar y código muerto atenuados, variables reasignadas subrayadas.",
    ),
    (
        "Requêtes SQL écrites sur plusieurs lignes : trait lumineux à leur gauche et étiquette « SQL » (avec la base qui les valide).",
        "SQL queries written over several lines: a glowing line on their left and an “SQL” label (with the database that validates them).",
        "Consultas SQL escritas en varias líneas: trazo luminoso a su izquierda y etiqueta «SQL» (con la base que las valida).",
    ),
    (
        "Inspections de tenet (PHP) : appels, noms inconnus, erreurs fatales, fautes de frappe.",
        "Tenet's inspections (PHP): calls, unknown names, fatal errors, typos.",
        "Inspecciones de Tenet (PHP): llamadas, nombres desconocidos, errores fatales, erratas.",
    ),
    (
        "Inspections désactivées partout, par code (« possibly-null-array-access »…). Pour un fichier, une fonction ou une ligne : un commentaire `@noinspection code` (Alt-Entrée).",
        "Inspections disabled everywhere, by code (“possibly-null-array-access”…). For a file, a function or a line: a `@noinspection code` comment (Alt-Enter).",
        "Inspecciones desactivadas en todas partes, por código («possibly-null-array-access»…). Para un archivo, una función o una línea: un comentario `@noinspection code` (Alt-Intro).",
    ),
    (
        "Aperçu des changements, fichier par fichier, avant d'appliquer une suppression sûre, une intégration de méthode, un déplacement de membres ou une extraction d'interface.",
        "Preview of the changes, file by file, before applying a safe delete, an inline method, a member move or an interface extraction.",
        "Vista previa de los cambios, archivo por archivo, antes de aplicar una eliminación segura, una integración de método, un movimiento de miembros o una extracción de interfaz.",
    ),
    (
        "Erreurs PHP réellement survenues, lues dans le journal du projet (fichier `error_log`, `php_errors.log`… ou journaux des conteneurs Docker du projet) et montrées sur leur ligne, avec une marque dans la marge.",
        "PHP errors that really happened, read from the project's log (an `error_log` or `php_errors.log` file… or the logs of the project's Docker containers) and shown on their line, with a mark in the gutter.",
        "Errores PHP realmente ocurridos, leídos en el registro del proyecto (archivo `error_log`, `php_errors.log`… o registros de los contenedores Docker del proyecto) y mostrados en su línea, con una marca en el margen.",
    ),
    (
        "Failles connues des paquets installés (composer.lock) : les noms des paquets, et eux seuls, sont confrontés une fois par jour aux avis de sécurité publics de Packagist ; les paquets touchés sont signalés sur leur ligne de composer.json et composer.lock.",
        "Known vulnerabilities of installed packages (composer.lock): the package names, and only them, are checked once a day against Packagist's public security advisories; affected packages are flagged on their line in composer.json and composer.lock.",
        "Fallos conocidos de los paquetes instalados (composer.lock): los nombres de los paquetes, y solo ellos, se comparan una vez al día con los avisos de seguridad públicos de Packagist; los paquetes afectados se señalan en su línea de composer.json y composer.lock.",
    ),
    (
        "Le journal d'erreurs PHP à suivre (chemin absolu ou relatif au projet) ; vide : cherché dans le projet, puis dans les conteneurs Docker du projet.",
        "The PHP error log to follow (absolute path or relative to the project); empty: looked for in the project, then in the project's Docker containers.",
        "El registro de errores PHP a seguir (ruta absoluta o relativa al proyecto); vacío: se busca en el proyecto y luego en los contenedores Docker del proyecto.",
    ),
    (
        "Nombre d'usages en fin de ligne des classes, fonctions et méthodes (clic : les usages).",
        "Number of usages at the end of the line of classes, functions and methods (click: the usages).",
        "Número de usos al final de la línea de clases, funciones y métodos (clic: los usos).",
    ),
    (
        "Fil d'Ariane au-dessus de l'éditeur (fichier › espace de noms › classe › méthode), en PHP, Python, JavaScript et TypeScript. Désactivé par défaut.",
        "Breadcrumbs above the editor (file › namespace › class › method), in PHP, Python, JavaScript and TypeScript. Off by default.",
        "Ruta de navegación sobre el editor (archivo › espacio de nombres › clase › método), en PHP, Python, JavaScript y TypeScript. Desactivada por defecto.",
    ),
    (
        "Look des onglets : « neon » (lueur néon bleue au pied, par défaut), « pill » (boutons), « ember » (lueur orange au pied), « chrome » (onglet actif fondu dans l'éditeur), « segmented » (contrôle segmenté), « minimal » (texte seul, trait fondu au pied), « prism » (contour dégradé), « inset » (onglet enfoncé), « glass » (verre fumé), « ice » (verre teinté cyan), « obsidian » (verre noir, lumière d'accent). Survoler une valeur au-dessus de settings.json montre un aperçu.",
        "Tab look: “neon” (blue neon glow at the bottom, default), “pill” (buttons), “ember” (orange glow at the bottom), “chrome” (active tab blended into the editor), “segmented” (segmented control), “minimal” (text only, faded line at the bottom), “prism” (gradient outline), “inset” (sunken tab), “glass” (smoked glass), “ice” (cyan-tinted glass), “obsidian” (black glass, accent light). Hovering a value above settings.json shows a preview.",
        "Aspecto de las pestañas: «neon» (brillo neón azul abajo, por defecto), «pill» (botones), «ember» (brillo naranja abajo), «chrome» (pestaña activa fundida con el editor), «segmented» (control segmentado), «minimal» (solo texto, trazo difuminado abajo), «prism» (contorno degradado), «inset» (pestaña hundida), «glass» (cristal ahumado), «ice» (cristal teñido de cian), «obsidian» (cristal negro, luz de acento). Pasar el ratón sobre un valor encima de settings.json muestra una vista previa.",
    ),
    (
        "Occurrences du nom sous le curseur : « fill », « underline », « halo », « frame », « brackets », ou une forme et une couleur : « brackets-white » « brackets-pink » « brackets-gold » « brackets-blue » « frame-white » « frame-pink » « frame-gold » « frame-blue ».",
        "Occurrences of the name under the cursor: “fill”, “underline”, “halo”, “frame”, “brackets”, or a shape and a color: “brackets-white” “brackets-pink” “brackets-gold” “brackets-blue” “frame-white” “frame-pink” “frame-gold” “frame-blue”.",
        "Apariciones del nombre bajo el cursor: «fill», «underline», «halo», «frame», «brackets», o una forma y un color: «brackets-white» «brackets-pink» «brackets-gold» «brackets-blue» «frame-white» «frame-pink» «frame-gold» «frame-blue».",
    ),
    (
        "Pouce de la barre de défilement : « frame » (cadre d'accent), « frame-white » (le même cadre, en blanc), « pill » (pilule fine qui s'élargit au survol), « line » (trait d'accent qui devient un pouce au survol, par défaut).",
        "Scrollbar thumb: “frame” (accent outline), “frame-white” (the same outline, in white), “pill” (thin pill that widens on hover), “line” (accent line that turns into a thumb on hover, default).",
        "Control de la barra de desplazamiento: «frame» (marco de acento), «frame-white» (el mismo marco, en blanco), «pill» (píldora fina que se ensancha al pasar el ratón), «line» (trazo de acento que se convierte en control al pasar el ratón, por defecto).",
    ),
    (
        "Rayon des coins du pouce de la barre de défilement, en pixels (7 par défaut, 0 : angles droits, 11 au plus).",
        "Corner radius of the scrollbar thumb, in pixels (7 by default, 0: square corners, 11 at most).",
        "Radio de las esquinas del control de la barra de desplazamiento, en píxeles (7 por defecto, 0: esquinas rectas, 11 como máximo).",
    ),
    (
        "Apparence des sélections : « classic », « soft », « outline », « glow », « violet », « cyan », « graphite ».",
        "Look of selections: “classic”, “soft”, “outline”, “glow”, “violet”, “cyan”, “graphite”.",
        "Aspecto de las selecciones: «classic», «soft», «outline», «glow», «violet», «cyan», «graphite».",
    ),
    (
        "Couleurs du code : « graphite », « tokyo », « darcula », « vscode », « catppuccin », « rosepine », « kanagawa », « neon », « onedark », « dracula », « alabaster ». Survoler une valeur au-dessus de settings.json montre un aperçu.",
        "Code colors: “graphite”, “tokyo”, “darcula”, “vscode”, “catppuccin”, “rosepine”, “kanagawa”, “neon”, “onedark”, “dracula”, “alabaster”. Hovering a value above settings.json shows a preview.",
        "Colores del código: «graphite», «tokyo», «darcula», «vscode», «catppuccin», «rosepine», «kanagawa», «neon», «onedark», «dracula», «alabaster». Pasar el ratón sobre un valor encima de settings.json muestra una vista previa.",
    ),
    (
        "Autocomplétion par l'IA (texte fantôme, Tab), jamais dans settings.json ; modèle local (llama.cpp) par défaut, voir ai_completion_provider : serveur (hôte:port, démarré par tenet s'il ne répond pas), modèle GGUF (vide : Qwen2.5-Coder 1.5B dans ~/.local/share/tenet), lignes au plus, pause de frappe avant la demande (350 ms au moins pour une IA distante).",
        "AI completion (ghost text, Tab), never in settings.json; local model (llama.cpp) by default, see ai_completion_provider: server (host:port, started by tenet if it does not answer), GGUF model (empty: Qwen2.5-Coder 1.5B in ~/.local/share/tenet), max lines, typing pause before the request (at least 350 ms for a remote AI).",
        "Autocompletado por IA (texto fantasma, Tab), nunca en settings.json; modelo local (llama.cpp) por defecto, ver ai_completion_provider: servidor (host:puerto, lo inicia tenet si no responde), modelo GGUF (vacío: Qwen2.5-Coder 1.5B en ~/.local/share/tenet), líneas como máximo, pausa de tecleo antes de la petición (350 ms como mínimo para una IA remota).",
    ),
    (
        "Qui propose l'autocomplétion : « local » (modèle sur la machine, rien n'en sort), « gemini » (clé gemini_key, modèle gemini_completion_model) ou « claude » (Claude Code et votre abonnement, sans clé ; modèle claude_completion_model). Seules quelques dizaines de lignes autour du curseur partent, jamais le fichier entier ; chaque demande compte dans le quota ou les limites de l'abonnement.",
        "Who provides completion: “local” (model on the machine, nothing leaves it), “gemini” (key gemini_key, model gemini_completion_model) or “claude” (Claude Code and your subscription, no key; model claude_completion_model). Only a few dozen lines around the cursor are sent, never the whole file; each request counts against the quota or the subscription limits.",
        "Quién propone el autocompletado: «local» (modelo en la máquina, nada sale de ella), «gemini» (clave gemini_key, modelo gemini_completion_model) o «claude» (Claude Code y tu suscripción, sin clave; modelo claude_completion_model). Solo se envían unas decenas de líneas alrededor del cursor, nunca el archivo entero; cada petición cuenta en la cuota o en los límites de la suscripción.",
    ),
    (
        "Modèle Gemini de l'autocomplétion (tout identifiant accepté ; tarif affiché au survol). Vide : gemini-3.1-flash-lite. Proposés : « gemini-3.1-flash-lite » « gemini-3.5-flash-lite » « gemini-2.5-flash-lite » « gemini-3-flash-preview ».",
        "Gemini model for completion (any identifier accepted; price shown on hover). Empty: gemini-3.1-flash-lite. Suggested: “gemini-3.1-flash-lite” “gemini-3.5-flash-lite” “gemini-2.5-flash-lite” “gemini-3-flash-preview”.",
        "Modelo Gemini del autocompletado (se acepta cualquier identificador; precio al pasar el ratón). Vacío: gemini-3.1-flash-lite. Propuestos: «gemini-3.1-flash-lite» «gemini-3.5-flash-lite» «gemini-2.5-flash-lite» «gemini-3-flash-preview».",
    ),
    (
        "Modèle Claude de l'autocomplétion : « haiku » « sonnet » (ou un identifiant complet). Vide : haiku, le plus rapide.",
        "Claude model for completion: “haiku” “sonnet” (or a full identifier). Empty: haiku, the fastest.",
        "Modelo Claude del autocompletado: «haiku» «sonnet» (o un identificador completo). Vacío: haiku, el más rápido.",
    ),
    (
        "Qui rédige les messages de commit (plus rares, ils demandent un meilleur texte) : « local » (modèle sur la machine, rien n'en sort), « gemini » (clé gemini_key, modèle gemini_commit_model) ou « claude » (Claude Code et votre abonnement, sans clé ; modèle claude_commit_model).",
        "Who writes commit messages (rarer, they call for better text): “local” (model on the machine, nothing leaves it), “gemini” (key gemini_key, model gemini_commit_model) or “claude” (Claude Code and your subscription, no key; model claude_commit_model).",
        "Quién redacta los mensajes de commit (más escasos, piden un texto mejor): «local» (modelo en la máquina, nada sale de ella), «gemini» (clave gemini_key, modelo gemini_commit_model) o «claude» (Claude Code y tu suscripción, sin clave; modelo claude_commit_model).",
    ),
    (
        "Qui rédige les textes courants, fréquents (PHPDoc, corriger, expliquer, failles) : « local », « gemini » (modèle gemini_model) ou « claude » (modèle claude_doc_model). L'autocomplétion a son propre choix : ai_completion_provider.",
        "Who writes everyday, frequent texts (PHPDoc, fix, explain, vulnerabilities): “local”, “gemini” (model gemini_model) or “claude” (model claude_doc_model). Completion has its own choice: ai_completion_provider.",
        "Quién redacta los textos habituales, frecuentes (PHPDoc, corregir, explicar, vulnerabilidades): «local», «gemini» (modelo gemini_model) o «claude» (modelo claude_doc_model). El autocompletado tiene su propia elección: ai_completion_provider.",
    ),
    (
        "Fichier du modèle local instruct (chemin d'un .gguf), quand commit_model ou doc_model vaut local. Vide : Marlin-4B s'il est dans ~/.local/share/tenet/models, sinon un fichier dont le nom contient instruct, sinon le modèle de l'autocomplétion (plus sommaire).",
        "Local instruct model file (path to a .gguf), when commit_model or doc_model is local. Empty: Marlin-4B if it is in ~/.local/share/tenet/models, otherwise a file whose name contains instruct, otherwise the completion model (more basic).",
        "Archivo del modelo local instruct (ruta de un .gguf), cuando commit_model o doc_model vale local. Vacío: Marlin-4B si está en ~/.local/share/tenet/models, si no un archivo cuyo nombre contiene instruct; si no, el modelo del autocompletado (más sencillo).",
    ),
    (
        "Clé de l'API Gemini (aistudio.google.com). Vide : la variable d'environnement GEMINI_API_KEY.",
        "Gemini API key (aistudio.google.com). Empty: the GEMINI_API_KEY environment variable.",
        "Clave de la API de Gemini (aistudio.google.com). Vacía: la variable de entorno GEMINI_API_KEY.",
    ),
    (
        "Modèle Gemini des textes courants (tout identifiant accepté ; tarif affiché au survol). Vide : gemini-3.1-flash-lite. Proposés : « gemini-3.1-flash-lite » « gemini-3.5-flash-lite » « gemini-2.5-flash-lite » « gemini-3-flash-preview » « gemini-3.6-flash » « gemini-3.8-flash » « gemini-4-hydrogen » « gemini-4-neon » « gemini-4-carbon » « gemini-3.1-pro-preview ».",
        "Gemini model for everyday texts (any identifier accepted; price shown on hover). Empty: gemini-3.1-flash-lite. Suggested: “gemini-3.1-flash-lite” “gemini-3.5-flash-lite” “gemini-2.5-flash-lite” “gemini-3-flash-preview” “gemini-3.6-flash” “gemini-3.8-flash” “gemini-4-hydrogen” “gemini-4-neon” “gemini-4-carbon” “gemini-3.1-pro-preview”.",
        "Modelo Gemini de los textos habituales (se acepta cualquier identificador; precio al pasar el ratón). Vacío: gemini-3.1-flash-lite. Propuestos: «gemini-3.1-flash-lite» «gemini-3.5-flash-lite» «gemini-2.5-flash-lite» «gemini-3-flash-preview» «gemini-3.6-flash» «gemini-3.8-flash» «gemini-4-hydrogen» «gemini-4-neon» «gemini-4-carbon» «gemini-3.1-pro-preview».",
    ),
    (
        "Modèle Gemini des messages de commit (tout identifiant accepté ; tarif affiché au survol). Vide : gemini-3.8-flash. Proposés : « gemini-3.8-flash » « gemini-3.6-flash » « gemini-3.5-flash-lite » « gemini-3.1-flash-lite » « gemini-4-hydrogen » « gemini-4-neon » « gemini-4-carbon » « gemini-3.1-pro-preview ».",
        "Gemini model for commit messages (any identifier accepted; price shown on hover). Empty: gemini-3.8-flash. Suggested: “gemini-3.8-flash” “gemini-3.6-flash” “gemini-3.5-flash-lite” “gemini-3.1-flash-lite” “gemini-4-hydrogen” “gemini-4-neon” “gemini-4-carbon” “gemini-3.1-pro-preview”.",
        "Modelo Gemini de los mensajes de commit (se acepta cualquier identificador; precio al pasar el ratón). Vacío: gemini-3.8-flash. Propuestos: «gemini-3.8-flash» «gemini-3.6-flash» «gemini-3.5-flash-lite» «gemini-3.1-flash-lite» «gemini-4-hydrogen» «gemini-4-neon» «gemini-4-carbon» «gemini-3.1-pro-preview».",
    ),
    (
        "Modèle Claude des messages de commit : « sonnet » « opus » « haiku » (ou un identifiant complet). Vide : sonnet.",
        "Claude model for commit messages: “sonnet” “opus” “haiku” (or a full identifier). Empty: sonnet.",
        "Modelo Claude de los mensajes de commit: «sonnet» «opus» «haiku» (o un identificador completo). Vacío: sonnet.",
    ),
    (
        "Modèle Claude des textes courants : « haiku » « sonnet » « opus ». Vide : haiku.",
        "Claude model for everyday texts: “haiku” “sonnet” “opus”. Empty: haiku.",
        "Modelo Claude de los textos habituales: «haiku» «sonnet» «opus». Vacío: haiku.",
    ),
    (
        "Met en valeur la méthode où se trouve le curseur.",
        "Highlights the method the cursor is in.",
        "Resalta el método donde está el cursor.",
    ),
    (
        "Fond de la méthode mise en valeur : « glass » (carte vitrée), « raised » (carte pleine un rien plus claire), « dark », « tint », « none ».",
        "Background of the highlighted method: “glass” (glass card), “raised” (solid card, slightly lighter), “dark”, “tint”, “none”.",
        "Fondo del método resaltado: «glass» (tarjeta de cristal), «raised» (tarjeta sólida algo más clara), «dark», «tint», «none».",
    ),
    (
        "Cadre arrondi de la méthode mise en valeur : « thin » (trait fin), « dotted », « none ».",
        "Rounded frame of the highlighted method: “thin” (thin line), “dotted”, “none”.",
        "Marco redondeado del método resaltado: «thin» (trazo fino), «dotted», «none».",
    ),
    (
        "Réappliquer une mise de côté (shelf) en retire les fichiers réappliqués, comme IntelliJ ; false : elle reste entière dans la liste.",
        "Reapplying a shelf removes the reapplied files from it, as IntelliJ does; false: it stays whole in the list.",
        "Volver a aplicar un cambio apartado (shelf) quita de él los archivos aplicados, como IntelliJ; false: se queda entero en la lista.",
    ),
    (
        "Ctrl-Maj-N et Ctrl-Maj-F cherchent aussi dans les fichiers ignorés par git.",
        "Ctrl-Shift-N and Ctrl-Shift-F also search files ignored by git.",
        "Ctrl-Mayús-N y Ctrl-Mayús-F buscan también en los archivos ignorados por git.",
    ),
    (
        "Dossiers lourds jamais parcourus par l'index, la recherche ni Mago (dépôts, caches, sorties de compilation), par nom.",
        "Heavy folders never walked by the index, search or Mago (repositories, caches, build output), by name.",
        "Carpetas pesadas que nunca recorren el índice, la búsqueda ni Mago (repositorios, cachés, salidas de compilación), por nombre.",
    ),
    (
        "Dossiers qui ne servent que de stubs, par nom (dépendances : vendor, node_modules, .venv, site-packages…) : ni parcourus par l'index et la recherche, ni analysés ni signalés ; Mago n'y lit que les classes que le projet utilise. Un dossier retiré de la liste est analysé comme le projet.",
        "Folders used only as stubs, by name (dependencies: vendor, node_modules, .venv, site-packages…): not walked by the index or search, never analyzed or reported; Mago reads only the classes the project uses. A folder removed from the list is analyzed like the project.",
        "Carpetas que solo sirven de stubs, por nombre (dependencias: vendor, node_modules, .venv, site-packages…): ni recorridas por el índice y la búsqueda, ni analizadas ni señaladas; Mago solo lee las clases que usa el proyecto. Una carpeta quitada de la lista se analiza como el proyecto.",
    ),
    (
        "Analyseurs actifs : mago, phpstan (PHP), ruff, ty, basedpyright (Python), oxlint (JS / TS). Les erreurs de syntaxe (tous langages) sont toujours signalées.",
        "Active analyzers: mago, phpstan (PHP), ruff, ty, basedpyright (Python), oxlint (JS / TS). Syntax errors (all languages) are always reported.",
        "Analizadores activos: mago, phpstan (PHP), ruff, ty, basedpyright (Python), oxlint (JS / TS). Los errores de sintaxis (todos los lenguajes) siempre se señalan.",
    ),
    (
        "Serveurs de langage, par famille (« php », « typescript », « python », « rust ») : la commande à lancer, ou [] pour n'en utiliser aucun. Absent : le premier trouvé.",
        "Language servers, by family (“php”, “typescript”, “python”, “rust”): the command to run, or [] to use none. Absent: the first one found.",
        "Servidores de lenguaje, por familia («php», «typescript», «python», «rust»): el comando que se ejecuta, o [] para no usar ninguno. Ausente: el primero que se encuentre.",
    ),
    (
        "Mémoire donnée à PHPStan.",
        "Memory given to PHPStan.",
        "Memoria asignada a PHPStan.",
    ),
    (
        "Chemins des outils, quand ils ne sont ni dans le PATH ni dans les dossiers habituels (vendor/bin, node_modules/.bin, Mason, Zed). Ex. : { \"phpstan\": \"/opt/phpstan.phar\" }.",
        "Tool paths, when they are neither in the PATH nor in the usual folders (vendor/bin, node_modules/.bin, Mason, Zed). E.g.: { \"phpstan\": \"/opt/phpstan.phar\" }.",
        "Rutas de las herramientas, cuando no están ni en el PATH ni en las carpetas habituales (vendor/bin, node_modules/.bin, Mason, Zed). P. ej.: { \"phpstan\": \"/opt/phpstan.phar\" }.",
    ),
    (
        "Commande des tests PHP (PHPUnit, Pest) quand ils ne tournent que dans un conteneur, par projet : clé = chemin ou nom du dossier du projet, « * » pour tous. Tenet y ajoute ses arguments (--teamcity, --filter, le fichier relatif à ce dossier) et la lance depuis le dossier de phpunit.xml ou de composer.json. Ex. : { \"monprojet\": \"docker compose exec -T php vendor/bin/phpunit\" }. Absent : vendor/bin/pest ou vendor/bin/phpunit du projet.",
        "PHP test command (PHPUnit, Pest) when tests only run in a container, per project: key = path or name of the project folder, “*” for all. Tenet appends its arguments (--teamcity, --filter, the file relative to that folder) and runs it from the folder of phpunit.xml or composer.json. E.g.: { \"myproject\": \"docker compose exec -T php vendor/bin/phpunit\" }. Absent: the project's vendor/bin/pest or vendor/bin/phpunit.",
        "Comando de los tests PHP (PHPUnit, Pest) cuando solo se ejecutan en un contenedor, por proyecto: clave = ruta o nombre de la carpeta del proyecto, «*» para todos. Tenet añade sus argumentos (--teamcity, --filter, el archivo relativo a esa carpeta) y lo ejecuta desde la carpeta de phpunit.xml o de composer.json. P. ej.: { \"miproyecto\": \"docker compose exec -T php vendor/bin/phpunit\" }. Ausente: vendor/bin/pest o vendor/bin/phpunit del proyecto.",
    ),
    (
        "Diagnostics montrés, du plus laxiste au plus sévère : « none » (aucun, sauf la syntaxe), « errors », « warnings » (erreurs et avertissements : le plus simple pour ne plus voir les faibles), « weak » (en plus, les faibles en pointillé discret, non comptés : le défaut ; ancien nom « important »), « all » (tout, jusqu'aux informations, faibles comptés).",
        "Diagnostics shown, from most lenient to strictest: “none” (none, except syntax), “errors”, “warnings” (errors and warnings: the simplest way to stop seeing weak ones), “weak” (plus weak ones as a discreet dotted line, not counted: the default; former name “important”), “all” (everything, down to information, weak ones counted).",
        "Diagnósticos mostrados, del más permisivo al más estricto: «none» (ninguno, salvo la sintaxis), «errors», «warnings» (errores y advertencias: lo más sencillo para dejar de ver las débiles), «weak» (además, las débiles en punteado discreto, sin contarlas: el valor por defecto; antiguo nombre «important»), «all» (todo, hasta la información, débiles contadas).",
    ),
    (
        "Seuil propre à un analyseur, par nom de source (mago, phpstan, tenet, sql, ty, ruff, oxlint…) : mêmes mots que diagnostics_level ; le plus laxiste des deux s'applique.",
        "Threshold of its own for an analyzer, by source name (mago, phpstan, tenet, sql, ty, ruff, oxlint…): same words as diagnostics_level; the more lenient of the two applies.",
        "Umbral propio de un analizador, por nombre de origen (mago, phpstan, tenet, sql, ty, ruff, oxlint…): mismas palabras que diagnostics_level; se aplica el más permisivo de los dos.",
    ),
    (
        "Fichier du modèle de l'agent local (chemin d'un .gguf), pour « IA : agent local… ». Vide : le plus gros .gguf de ~/.local/share/tenet/models (Gemma 4 26B A4B QAT conseillé, 14,2 Go ; Ornith 1.5 35B, plus rapide).",
        "Model file of the local agent (path to a .gguf), for “AI: local agent…”. Empty: the largest .gguf in ~/.local/share/tenet/models (Gemma 4 26B A4B QAT recommended, 14.2 GB; Ornith 1.5 35B is faster).",
        "Archivo del modelo del agente local (ruta de un .gguf), para «IA: agente local…». Vacío: el .gguf más grande de ~/.local/share/tenet/models (se recomienda Gemma 4 26B A4B QAT, 14,2 GB; Ornith 1.5 35B es más rápido).",
    ),
    (
        "Gravité de chaque inspection, par code : « error », « warning », « weak », « info » ou « off ». Le plus simple : le formulaire à droite de settings.json, où on la choisit en cochant. Par projet : le même objet dans `.tenet/inspections.json`.",
        "Severity of each inspection, by code: “error”, “warning”, “weak”, “info” or “off”. The easiest way: the form to the right of settings.json, where you pick it with a click. Per project: the same object in `.tenet/inspections.json`.",
        "Gravedad de cada inspección, por código: «error», «warning», «weak», «info» u «off». Lo más sencillo: el formulario a la derecha de settings.json, donde se elige marcando. Por proyecto: el mismo objeto en `.tenet/inspections.json`.",
    ),
];
