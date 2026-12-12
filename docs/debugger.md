# Le débogueur de Tenet

Conception. Le but : **un clic dans la gouttière, `Maj-F9`, et ça s'arrête**, sans fichier de
configuration, en PHP (local ou dans Docker), JavaScript / TypeScript, Python et Rust.

## 1. État de l'art

Le standard est le **Debug Adapter Protocol** (DAP, Microsoft) : l'éditeur parle JSON à un
« adaptateur » qui, lui, pilote le vrai débogueur. VS Code, Zed, Neovim (nvim-dap), Helix et
Emacs (dape) s'en servent tous, avec les mêmes adaptateurs. Tenet fait de même : un seul client
DAP, et les meilleurs adaptateurs du moment, téléchargés à la première utilisation.

| Langage | Adaptateur | Lancement | Origine |
|---|---|---|---|
| PHP | **vscode-php-debug** (Xdebug 3) | `node phpDebug.js` (stdio) ; Xdebug se connecte à lui sur le port 9003 | GitHub xdebug/vscode-php-debug, `php-debug-<v>.vsix` |
| JS / TS (Node, Chrome) | **vscode-js-debug** | `node dapDebugServer.js <port> 127.0.0.1` (TCP) ; sessions filles par `startDebugging` | GitHub microsoft/vscode-js-debug, `js-debug-dap-v<v>.tar.gz` |
| Python | **debugpy** | `python <dir>/debugpy/adapter` (stdio) | PyPI, roue `debugpy-<v>-py2.py3-none-any.whl` |
| Rust, C, C++ | **CodeLLDB** (sinon `lldb-dap` du système) | `codelldb` (stdio) | GitHub vadimcn/codelldb, `codelldb-<os>-<arch>.vsix` |

Ce qu'on retient de Zed (`crates/dap`, `dap_adapters`, `project/src/debugger`), récent et natif
en Rust :

- **Poignée de main** : `initialize` (`linesStartAt1`, `pathFormat: "path"`,
  `supportsRunInTerminalRequest`, `supportsStartDebuggingRequest`), puis `launch` / `attach`
  **envoyé tout de suite, sans attendre** l'événement `initialized` : debugpy et js-debug
  n'envoient `initialized` qu'après le `launch`, et ne répondent au `launch` qu'après
  `configurationDone`. À `initialized` : `setBreakpoints` par fichier,
  `setExceptionBreakpoints` (même vide si l'adaptateur annonce des filtres), `configurationDone`.
- **js-debug** : la première session n'est qu'une coquille. L'adaptateur demande
  (`startDebugging`, requête inverse) d'ouvrir une **session fille** : nouvelle connexion TCP au
  même port, poignée de main complète, `launch` avec la `configuration` reçue. Les points
  d'arrêt et les arrêts vivent dans la fille. Types : `node` → `pwa-node`, `chrome` →
  `pwa-chrome`.
- **CodeLLDB** : `sourceLanguages: ["rust"]` (passé par `--settings`) pour les arrêts sur
  panique ; le programme vient de `cargo build --message-format=json`.
- **Valeurs en ligne** : Zed ne demande rien de plus à l'adaptateur ; il relève les noms des
  variables visibles jusqu'à la ligne d'arrêt et les cherche dans les variables du cadre. Tenet
  fait pareil (identifiants du texte, au plus quelques dizaines de lignes au-dessus de l'arrêt).
- **Points d'arrêt** : rangés avec la session du projet ; la ligne et son texte (pour les
  retrouver si le fichier a bougé), la condition.

## 2. Ce que voit l'utilisateur

### Les gestes (convention IntelliJ, comme le reste de Tenet)

| Geste | Effet |
|---|---|
| Clic dans la gouttière (numéros de ligne) d'un fichier débogable | pose / retire un point d'arrêt |
| Clic droit sur un numéro de ligne | condition, message (point de trace), désactiver, retirer |
| `Ctrl-F8` | point d'arrêt sur la ligne du curseur |
| `Maj-F9` | **déboguer** : le test sous le curseur, sinon le fichier courant, sinon le dernier débogage |
| `F9` (pendant une pause) | reprendre (hors pause, `F9` reste « Analyser ») |
| `F8` / `F7` / `Maj-F8` | pas à pas principal / entrer / sortir (seulement pendant un débogage) |
| `Ctrl-F2` | arrêter ; `Ctrl-F5` : redémarrer |
| `Alt-F9` | **exécuter jusqu'au curseur** : point d'arrêt temporaire sur la ligne du curseur, puis continuer ; retiré à l'arrêt suivant, quel qu'il soit |
| `Alt-F8` | **évaluer l'expression** : fenêtre préremplie avec la sélection (ou le nom sous le curseur), champ sur plusieurs lignes (Entrée évalue, Maj-Entrée passe à la ligne), résultat en arbre, réévalué à chaque arrêt |
| Clic droit dans le texte (pendant un débogage) | exécuter jusqu'ici, évaluer, ajouter à la surveillance (à l'endroit du clic) |
| `Alt-5` | panneau du débogueur |
| Menu Outils › « Écouter les connexions Xdebug » | le combiné téléphone de PhpStorm : attend les requêtes web PHP |

### Pendant une pause

(`F9` reprend ; `F7`, `F8`, `Maj-F8`, `Ctrl-F2`, `Ctrl-F5` ne vont au débogueur que pendant une
session : hors session, la comparaison garde `F7`.)


- La ligne d'exécution est surlignée, une flèche dans la gouttière ; l'onglet du fichier
  s'ouvre de lui-même.
- Les **valeurs des variables** s'affichent en fin de ligne, en italique atténué (`$total = 42`),
  comme IntelliJ, sur les lignes au-dessus de l'arrêt dans la fonction courante.
- **Valeur au survol** (réglage `debug_hover_values`, actif par défaut) : le nom sous la souris
  avec ses receveurs (`$this->items`, `obj.attr`, jamais un appel), ou la sélection survolée, est
  évalué (`evaluate`, contexte `hover`) ; sa valeur s'affiche en tête de l'infobulle de
  documentation, en arbre dépliable (`variables`), avec « Ajouter à la surveillance » et
  « Évaluer… ».
- **Panneau du bas** (« Débogage ») : barre de contrôle (continuer, pas à pas principal, entrer,
  sortir, arrêter, redémarrer), **pile d'appels** à gauche (cliquer un cadre change les
  variables et ouvre la ligne), **variables** en arbre dépliable au milieu (portées : Locals,
  Superglobals…), **expressions surveillées** et **console d'évaluation** à droite (avec la
  sortie du programme). Double-clic sur une variable : sa valeur devient un champ (`setVariable`,
  si l'adaptateur l'annonce). Sous la pile, **arrêt sur exception** : une case par filtre de
  l'adaptateur (`exceptionBreakpointFilters` : debugpy « Raised / Uncaught », js-debug « Caught /
  Uncaught », php-debug « Notices / Warnings / Exceptions… », CodeLLDB « Rust panic… ») ; le choix
  est gardé par adaptateur dans la session du projet.

## 3. Zéro configuration : comment Tenet devine

`Maj-F9` regarde l'onglet actif :

1. **Test sous le curseur** (les ▶ de la gouttière, `testrun.rs`) : PHPUnit / Pest, Jest /
   Vitest, `cargo test`, pytest (`def test_…` d'un `test_*.py`) → on débogue ce test seul.
2. **Sinon le fichier** selon son langage.
3. **Sinon** : dans package.json, le script de la ligne ; ailleurs, la première configuration
   de `.tenet/debug.json`, ou le dernier débogage.

| Langage | Programme | Interpréteur cherché |
|---|---|---|
| Python | `program` = fichier courant (ou `module: "pytest"` + `fichier::test`) ; `cwd` = racine | `.venv`, `venv`, `env` du projet, `$VIRTUAL_ENV`, `poetry`/`uv` (`.venv`), sinon `python3` / `python` / `py` |
| JS / TS | `pwa-node`, `program` = fichier ; un `.ts` passe par `tsx` du projet s'il existe, sinon Node (23.6 et plus retire les types) ; un script de package.json → `runtimeExecutable: npm` (ou pnpm, yarn, bun), `runtimeArgs: ["run", nom]` | `node` du PATH (mise, nvm…), sinon celui de Tenet |
| PHP (local) | Tenet lance `php -dxdebug.mode=debug -dxdebug.start_with_request=yes -dxdebug.client_port=<port> fichier` ; vscode-php-debug écoute | `php` du PATH |
| PHP (Docker) | voir § 4 | `docker compose exec` |
| Rust | `cargo build --message-format=json` (ou `cargo test --no-run` pour un test), le binaire trouvé dans les messages | `cargo` |

Pas de choix à faire : quand il manque quelque chose, Tenet le dit (§ 6).

### Les adaptateurs, à la première utilisation

Ils entrent dans l'installeur d'outils de Tenet (`tools.rs`, groupe « Débogage ») comme ruff ou
Node.js : versions épinglées, empreinte SHA-256 vérifiée, rangés dans
`<données>/tools/<id>/`. Au premier `Maj-F9`, si l'adaptateur manque, la carte d'outil
s'affiche (« debugpy manque — Déboguer le Python ») : un clic l'installe, l'utilisateur garde la
main. Le débogage part de lui-même à la fin de l'installation.

- debugpy : la roue PyPI est pure Python, dépaquetée telle quelle. Si le venv du projet a déjà
  debugpy, c'est lui qu'on prend.
- js-debug et php-debug : JavaScript, lancés avec le `node` du système ou celui de Tenet (installé
  lui aussi s'il manque).
- CodeLLDB : un `.vsix` par plateforme ; `lldb-dap` / `lldb-vscode` du système en secours.

### `.tenet/debug.json` (facultatif)

Seulement pour les cas spéciaux ; absent, rien ne change. Une liste de configurations dans le
format de VS Code (`launch.json`), plus deux clés de Tenet :

```json
{
  "configurations": [
    { "name": "API", "type": "php", "request": "launch", "port": 9003,
      "pathMappings": { "/srv/app": "${workspaceFolder}" } },
    { "name": "Serveur", "type": "node", "request": "launch",
      "runtimeExecutable": "npm", "runtimeArgs": ["run", "dev"] }
  ],
  "php": { "service": "app", "clientHost": "172.17.0.1" }
}
```

`${workspaceFolder}`, `${file}`, `${fileDirname}`, `${env:NOM}` sont remplacés. La première
configuration part quand `Maj-F9` ne trouve rien à déboguer dans l'onglet (Chrome, attache à
un processus, programme compilé à part…). `php` accepte aussi `port` (écoute) et `local: true`
(ignorer Docker).

## 4. PHP

### Script en ligne de commande (local)

vscode-php-debug écoute sur un port libre (pas forcément 9003 : deux projets peuvent tourner) ;
Tenet lance `php -dxdebug.mode=debug -dxdebug.start_with_request=yes
-dxdebug.client_host=127.0.0.1 -dxdebug.client_port=<port> fichier.php`. La sortie du
script va dans la console du débogueur. Aucune ligne de php.ini à écrire.

Si `php -m` ne cite pas Xdebug : message avec la commande d'installation (`pecl install
xdebug`, `apt install php-xdebug`, `brew install shivammathur/extensions/xdebug@8.4`…).

### Requêtes web : « Écouter les connexions Xdebug »

Comme le combiné de PhpStorm : Tenet écoute sur **9003** (le port standard d'Xdebug 3) sur
toutes les interfaces, et chaque requête du navigateur qui démarre Xdebug devient une session.
Un indicateur reste dans la barre d'état tant que l'écoute dure.

### Avec Docker (le cas de crmchelly)

Tenet ne modifie **aucun** fichier de l'utilisateur et ne touche pas aux conteneurs ; il lit :

1. **Le fichier compose** à la racine (`docker-compose.yml`, `compose.yaml`…) et le service PHP :
   celui dont l'image ou le `build.target` évoque PHP (`app`, `php`, `fpm`…) ; `php.service` de
   `.tenet/debug.json` le force.
2. **Le conteneur qui tourne** (`docker compose ps`, puis `docker inspect`, lecture seule) :
   ses montages, ses réseaux, et `com.docker.compose.project.working_dir`.
3. **Les correspondances de chemins** :
   - chaque montage *bind* d'un dossier du projet : `destination → source` ;
   - un montage de **fichier** du projet (`./config.inc.php:/var/www/crm/config.inc.php`) révèle le
     dossier : même suffixe des deux côtés ⇒ `/var/www/crm → <racine>` ;
   - à défaut, le `WORKDIR` du Dockerfile suivi de `COPY . .` ⇒ `WORKDIR → <racine>` (le code est
     dans l'image : Tenet prévient que les lignes ne correspondent que si l'image est à jour).
4. **L'adresse de Tenet vue du conteneur** (`xdebug.client_host`) :
   - macOS et Windows (Docker Desktop) : `host.docker.internal` ;
   - Linux : la **passerelle du réseau** du conteneur (`docker network inspect`, IPAM `Gateway`,
     par exemple `172.30.53.1`), qui est une adresse du poste. Elle marche **même sur un réseau
     `internal: true`** (le cas de crmchelly : le réseau `back` n'a pas de sortie, mais le poste
     a bien `172.30.53.1` sur le pont, et le trafic vers lui ne passe pas par le routage bloqué).
     Tenet écoute alors sur `0.0.0.0` ;
   - pare-feu du poste : il doit laisser entrer le port 9003 depuis le pont Docker (ufw, firewalld).
5. **Script CLI dans le conteneur** : `docker compose exec -T app php -dxdebug.mode=debug
   -dxdebug.start_with_request=yes -dxdebug.client_host=<passerelle>
   -dxdebug.client_port=<port> /var/www/crm/chemin/du/script.php`.
6. **Xdebug absent de l'image** : Tenet le voit au premier essai (`php -m` dans le conteneur, en
   lecture, seulement quand l'utilisateur lance le débogage) et affiche, prêt à copier :

   ```dockerfile
   # Dockerfile, cible de développement (PHP 8.5 demande Xdebug 3.5 ou plus récent)
   RUN pecl install xdebug && docker-php-ext-enable xdebug
   ```

   ```ini
   ; php.ini de développement (crmchelly : docker/local/php-dev.ini, monté par docker-compose.dev.yml)
   xdebug.mode = debug
   xdebug.start_with_request = yes
   xdebug.client_host = 172.30.53.1   ; ou host.docker.internal sous macOS / Windows
   xdebug.client_port = 9003
   xdebug.log_level = 0               ; pas d'avertissement quand Tenet n'écoute pas
   ```

   Pour les scripts CLI, seule la ligne `RUN` est nécessaire : les réglages passent par `-d`.

## 5. Architecture

```
debug/dap.rs      client DAP générique : en-têtes Content-Length, stdio et TCP, requêtes
                  (réponses par numéro), événements, requêtes inverses ; un fil de lecture par
                  connexion, aucun appel bloquant sur le fil de l'interface.
debug/launch.rs   devinettes : langage, interpréteur, programme, configuration de lancement.
debug/phpdocker.rs compose, conteneur, montages ⇒ correspondances de chemins, client_host.
debug/session.rs  une session : son fil, la poignée de main, les sessions filles (js-debug),
                  l'état (pile, portées, variables) publié pour l'interface.
debug/view.rs     panneau du bas, barre de contrôle, menu des points d'arrêt.
debug/mod.rs      points d'arrêt (persistés dans la session du projet).
```

Le fil d'une session reçoit dans un seul canal les événements de ses connexions et les ordres de
l'interface ; il publie un instantané (`Arc<Mutex<State>>`) et demande un rafraîchissement
d'image. Les variables d'un nœud ne sont demandées qu'au dépliage.

## 6. En cas d'échec

Toujours une phrase qui dit quoi faire, jamais un code d'erreur seul :

- adaptateur absent → carte d'installation (outils) ;
- `python` introuvable → « Aucun interpréteur Python : créez un venv (`python3 -m venv .venv`) ou
  installez Python » ;
- `node` introuvable → proposé à l'installation (outil Node.js) ;
- Xdebug absent (local ou conteneur) → la commande ou les lignes à ajouter (§ 4) ;
- conteneur arrêté → « Le service app ne tourne pas : `docker compose up -d app` » ;
- écoute Xdebug : l'adresse et le port attendus sont écrits dans la console ;
- l'adaptateur meurt → ses dernières lignes d'erreur dans la console ;
- point d'arrêt refusé (ligne vide, fichier non chargé) → pastille grise et la raison au survol.

### La validation du débogage

Comme « Web Server Debug Validation » de PhpStorm : une fenêtre (`debug/checkview.rs`, logique
dans `debug/check.rs`) ouverte par le bouton « Valider la configuration » du panneau, la commande
`debug_check` de la palette, ou d'elle-même quand une session échoue. Pour PHP : adaptateur, PHP
(version, NTS/TS, architecture), Xdebug chargé et compatible (table `debug/xdebugver.rs`,
d'après xdebug.org/docs/compat), `xdebug.mode`, `client_host`/`client_port` effectifs comparés à
l'adresse d'écoute, port libre ou écouté, **test réel** (écoute temporaire puis `fsockopen` lancé
dans le conteneur : connecté, refusé, ou délai dépassé = pare-feu), correspondances de chemins,
déclenchement. Pour Python, Node et Rust : interpréteur et adaptateur.

Pare-feu (`debug/firewall.rs`) : ufw, firewalld (exécutés par `pkexec` sur un clic, puis nouvelle
vérification ; sans pkexec, la ligne `sudo …` dans le terminal intégré), nftables/iptables
(commande montrée seulement), macOS et Windows (`netsh`, élevé par `Start-Process -Verb RunAs`).
Le sous-réseau vient de `docker network inspect`. Xdebug manquant : la ligne `pecl install
xdebug-<version épinglée>` dans une étape `app-dev` du Dockerfile, le compose et l'ini à monter ;
le paquet de la distribution ; pecl/brew ; sous Windows le nom exact de la DLL et son
téléchargement dans le dossier `ext` après accord.

## 7. Vérifié

Tests `#[ignore]` qui lancent les vrais adaptateurs (`TENET_DEBUG_ADAPTERS=<dossier>` : les
archives dépaquetées, rangées comme dans `<données>/tools/`) :

```
TENET_DEBUG_ADAPTERS=… cargo test --profile fast -p tenet-app dap_real -- --ignored
```

- Python (debugpy 1.8.22), Node (js-debug 1.151.0, session fille comprise), Rust (CodeLLDB
  1.12.3, après `cargo build`) : arrêt au point d'arrêt, cadre, variable, valeurs en ligne,
  expression surveillée, sortie du programme, fin ;
- PHP : l'écoute de vscode-php-debug ; le script avec Xdebug seulement si `php -m` le cite ;
- Docker (lecture seule, `TENET_DEBUG_DOCKER_ROOT=<projet>`) : service, correspondances de
  chemins et `client_host` d'un vrai projet compose.
