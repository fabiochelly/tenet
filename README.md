<p align="center">
  <img src="packaging/tenet.svg" width="96" alt="Tenet">
</p>

<h1 align="center">Tenet</h1>

<p align="center">
  <b>Un IDE natif, écrit en Rust, qui ne fait jamais attendre.</b><br>
  La navigation et les refactorisations d'un IntelliJ, la légèreté d'un éditeur de texte.<br>
  Linux · macOS · Windows
</p>

<p align="center">
  <a href="https://github.com/fabiochelly/tenet/releases/latest"><b>Télécharger</b></a> ·
  <a href="packaging/README.md">Installer</a> ·
  <a href="#raccourcis-essentiels">Raccourcis</a>
</p>

![Tenet sur le framework Laravel : explorateur, onglets, compteurs d'usages](docs/screenshots/hero.png)

## Pourquoi Tenet

- **Instantané.** Un binaire natif (Rust, rendu GPU), pas d'Electron ni de JVM. La fenêtre
  s'ouvre aussitôt, la frappe, le défilement et les recherches restent fluides sur des projets de
  plusieurs milliers de fichiers. L'indexation, l'analyse et git tournent sur des fils à part :
  l'interface ne gèle pas.
- **Compréhension réelle du code.** Index des symboles du projet, compteurs d'usages au-dessus
  des déclarations, aller à la déclaration ou aux implémentations, hiérarchie des types et des
  appels, renommer et extraire en toute sécurité.
- **Tout au même endroit.** Terminal, git, bases de données, déploiement SFTP, client HTTP,
  lanceur de tests, aperçu Markdown, éditeur hexa : pas besoin d'outils à côté.
- **Clavier d'abord.** Raccourcis à la IntelliJ, palette de commandes qui trouve tout, carte
  des touches entièrement personnalisable (`keymap.json`).
- **Résilient.** Un chien de garde surveille les lenteurs et les plantages, un historique local
  garde chaque version de vos fichiers, les sessions et les onglets sont restaurés au lancement.
- **IA locale, si vous le voulez.** Autocomplétion et messages de commit avec un modèle qui
  tourne sur votre machine (llama-server), sans envoyer votre code ailleurs.

## Temps de lancement

Du lancement à l'apparition de la fenêtre du projet, sur le dépôt du framework Laravel (3 500 fichiers),
lancements à chaud, médiane de 3 :

| Éditeur | Temps |
|---|---|
| **Tenet** 0.1.3 | **0,22 s** |
| Zed 1.32 | 0,75 s |
| VS Code 1.150 | 2,9 s |
| IntelliJ IDEA 2026.3 | 9,6 s |

<sub>Linux (Hyprland), même machine. VS Code et Zed avec un profil vierge, IntelliJ avec une configuration habituelle.</sub>

## En images

### Palette de commandes et fichiers

Un seul raccourci (`Ctrl-P`) pour les commandes, les onglets, les fichiers et les projets ; la
recherche floue met en évidence les lettres trouvées.

![Recherche de fichiers floue](docs/screenshots/palette.png)

### Rechercher dans le projet

Résultats instantanés groupés par fichier, aperçu du code en contexte, masque de fichiers,
remplacement dans tout le projet.

![Rechercher dans les fichiers, avec aperçu](docs/screenshots/search.png)

### Hiérarchie des types

`Ctrl-H` montre toutes les classes qui héritent d'un type ; `Ctrl-Alt-H` fait de même pour les
appels.

![Hiérarchie des types de Model dans Laravel](docs/screenshots/hierarchy.png)

### Terminal intégré

Un vrai terminal (couleurs, icônes, Claude Code), dans un panneau ou des onglets, ouvert sur le
dossier du projet (`Alt-F12`).

![Terminal intégré](docs/screenshots/terminal.png)

### Aperçu Markdown

Code et rendu côte à côte, défilement synchronisé (`Ctrl-Maj-V`).

![Aperçu Markdown côte à côte](docs/screenshots/markdown.png)

## Fonctions

### Éditeur
- Coloration Tree-sitter : PHP, JavaScript, TypeScript, Python, Rust, HTML, CSS, SQL, JSON,
  YAML, TOML, XML, Bash, Lua, INI, nginx, Pascal…, y compris les langages imbriqués (HTML, CSS,
  JS et SQL dans les chaînes PHP, `<style>` et `<script>` dans le HTML).
- Multi-curseurs, sélection en colonne, extension de sélection, déplacement et duplication de
  lignes, retour à la ligne automatique, repli de blocs.
- Complétion, documentation rapide, infos sur les paramètres, modèles de code, actions
  contextuelles (`Alt-Entrée`), manipulation de texte et styles de nommage.
- Signets, emplacements récents, historique local de chaque fichier.
- Aperçu des images, des archives zip (fichiers modifiables) et des binaires ; éditeur hexa qui
  ouvre les gros fichiers instantanément.

### Navigation et refactorisation
- Aller au fichier, au symbole, à la méthode, à la ligne ; déclaration, implémentations,
  méthode parente, type.
- Compteurs d'usages et recherche des usages (`Alt-F7`).
- Renommer, extraire une variable, une constante ou une méthode, intégrer une variable,
  changer une signature, déplacer une classe, générer du code, optimiser les imports.
- Structure du fichier, TODO et FIXME du projet.

### Analyse
- Analyse PHP résidente ([Mago](https://github.com/carthage-software/mago)) qui répond en
  quelques millisecondes, PHPStan, ruff, ty, oxlint, serveurs de langage (intelephense,
  typescript-language-server, basedpyright).
- Panneau des problèmes, navigation d'une erreur à l'autre (`F2`), `@noinspection` respecté.
- Requêtes SQL dans les chaînes vérifiées contre le schéma de la base du projet.

### Git
- Gouttière des modifications, blame, comparaison avec HEAD, fichiers modifiés.
- Commit (avec message proposé par l'IA locale), push, pull, branches, journal, historique d'un
  fichier.
- Comparaison de fichiers et de dossiers.

### Exécuter et tester
- Scripts du projet (`F10` : composer, npm, cargo…) et lancement du fichier courant (`F5`).
- Lanceur de tests à la IntelliJ : PHPUnit, Pest, Jest, Vitest, `cargo test`, avec ✓ / ✗ dans
  la gouttière, relance d'un test ou des échecs.
- Client HTTP : fichiers `.http` exécutés avec `Ctrl-Entrée`.

### Bases de données et déploiement
- Explorateur de bases MySQL / MariaDB et SQLite, tunnel SSH, grille de résultats, correction
  d'une requête en erreur avec l'IA.
- Déploiement SFTP : correspondances local / distant, envoi des fichiers non commités,
  comparaison avec la version du serveur.

### Confort
- Guide interactif (`Maj-F1`) : cherchez une fonction, Tenet vous montre pas à pas où cliquer
  dans l'interface.
- Réglages présentés dans une liste filtrable, avec la description de chaque clé.
- Polices natives (San Francisco, Segoe UI) ou de votre choix, échelle de l'interface, menu
  natif sur macOS.
- Fenêtre « Outils externes » qui trouve ou télécharge ruff, llama-server, les serveurs de
  langage et les polices.

## Raccourcis essentiels

| Action | Raccourci |
|---|---|
| Palette de commandes | `Ctrl-P` |
| Fichier / symbole / méthode du fichier | `Ctrl-Maj-N` / `Ctrl-N` / `Ctrl-G` |
| Rechercher dans le projet | `Ctrl-Maj-F` |
| Déclaration / implémentations | `Ctrl-B` (ou Ctrl-clic) / `Ctrl-Alt-B` |
| Usages | `Alt-F7` |
| Renommer | `Maj-F6` |
| Actions contextuelles | `Alt-Entrée` |
| Terminal | `Alt-F12` |
| Commit / push / pull | `Ctrl-K` / `Ctrl-Maj-K` / `Ctrl-T` |
| Lancer un script / le fichier courant | `F10` / `F5` |
| Réglages | `F1` |
| Guide interactif | `Maj-F1` |

Toutes les commandes sont dans la palette, et chaque raccourci se change dans
`~/.config/tenet/keymap.json`.

## Installer

Linux :

```sh
curl -fsSL https://github.com/fabiochelly/tenet/releases/latest/download/install.sh | sh
```

macOS (`.dmg` universel) et Windows (installateur ou `.zip`) : voir les
[versions publiées](https://github.com/fabiochelly/tenet/releases/latest) et le
[guide d'installation](packaging/README.md), qui explique aussi comment ouvrir une application
non signée.

## Compiler

```sh
cargo build --release -p tenet-app
```

Le binaire est `target/release/tenet` ; `tenet-mago` (l'analyse PHP) doit rester à côté.
Pour itérer vite : `cargo build --profile fast -p tenet-app`.

## Licence

MIT
