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
`Collection.php` ouvert, lancements à chaud, médiane de 3 :

| Éditeur | Temps |
|---|---|
| **Tenet** 0.4.0 | **0,13 s** |
| Zed 1.32 (extension PHP) | 0,35 s |
| VS Code 1.151 | 0,71 s |
| IntelliJ IDEA 2026.3 | 9,6 s |

<sub>Linux (Hyprland), même machine, décembre 2026. VS Code avec un profil vierge, Zed avec un profil
vierge et son extension PHP, IntelliJ avec une configuration habituelle (mesuré avec Tenet 0.1.7).</sub>

## Mémoire et processeur

Mémoire réellement occupée (PSS, tous les processus de l'éditeur et de ses serveurs de langage
additionnés) sur le dépôt Laravel, le même fichier PHP ouvert (`Collection.php`), 3 minutes après
le lancement, et temps de processeur consommé pendant ces 3 minutes :

| Éditeur | Mémoire | Pic | Processeur | Ce qu'il a fait du projet |
|---|---|---|---|---|
| **Tenet** 0.4.0 | **605 Mo** | ≤ 770 Mo | **4 s** | tout le projet indexé, et analysé par Mago en continu (434 Mo, 3,5 s) |
| Zed 1.32 (extension PHP) | 460 Mo | 638 Mo | 5 s | projet approuvé, extension PHP |
| VS Code 1.151 | 938 Mo | 1 346 Mo | 19 s | aucune extension PHP (profil vierge) |
| IntelliJ IDEA 2026.3 | 3 853 Mo | 3 853 Mo | — | projet indexé, aucun fichier ouvert, après 60 s (mesure plus ancienne) |

<sub>Lancement habituel : l'index de Tenet est repris de son cache, comme à chaque ouverture après la
première. Mago, qui garde l'analyse de tout le projet pour signaler les erreurs de tous les fichiers,
pas seulement de ceux ouverts, compte pour 434 Mo ; sans lui, Tenet occupe 171 Mo. Son processeur est
dépensé au lancement (environ 1 s réelle, sur plusieurs cœurs), puis rien au repos.</sub>

## Très gros fichiers

Le même fichier ouvert dans chaque éditeur ; mémoire après 40 à 120 s, et ce qu'il reste du
support du langage. Un arbre syntaxique complet coûte cher (avec tree-sitter, environ 45 octets
par octet de PHP) : un éditeur qui le garde le dit, un éditeur qui le coupe aussi.

| Fichier | Tenet | Zed (extension PHP) | VS Code | IntelliJ IDEA |
|---|---|---|---|---|
| PHP, 10 Mo | **232 Mo** · **arbre de la partie affichée** : coloration, structure, repliage, erreurs de syntaxe ; inspections dans la partie affichée | 837 Mo · **arbre complet** : coloration, structure | 795 Mo · **support coupé** : ni coloration ni repliage | 3 265 Mo · **arbre complet** : coloration, repliage |
| PHP, 100 Mo | **155 Mo** · **analyse coupée** : coloration des lignes affichées, modifiable | 5 750 Mo · **arbre complet** : coloration | 841 Mo · **support coupé** | 2 333 Mo · **support coupé**, **lecture seule** |
| PHP, 1 Go | **1 354 Mo** · **analyse coupée** : coloration des lignes affichées, modifiable | plus de 9 Go¹ · arbre complet, analyse non finie | 1 896 Mo · **support coupé** | 2 363 Mo · **support coupé**, **lecture seule** |
| CSV, 1 Go | **1 142 Mo** · **tableur** : 14,6 millions de lignes, 8 colonnes typées | 2 565 Mo · texte | 1 809 Mo · texte | 2 461 Mo · texte, **lecture seule** |
| CSV, 5 Go | 4 150 Mo² · **tableur** : 71,7 millions de lignes | — | — | — |

<sub>Jusqu'à 5 Mo, Tenet garde l'arbre complet du fichier (toutes les fonctions) ; au-delà, seulement
celui de la partie affichée, le plan, les replis et les erreurs de syntaxe venant d'un parcours du
fichier par morceaux. Tenet 0.1.8 pour le PHP de 10 Mo, 0.1.3 pour les autres lignes. Zed avec l'extension PHP
(arbre tree-sitter, comme Tenet), en mode restreint : sans serveur de langage. ¹ Limite de mémoire
de la mesure atteinte. ² Surtout le fichier projeté en mémoire (mmap), que le système reprend à
volonté. Au-delà de 32 Mo, Tenet passe en mode « texte brut » : coloration des seules lignes
affichées, modification et enregistrement complets, analyse coupée. IntelliJ refuse de modifier un
fichier de plus de 20 Mo ; VS Code coupe la coloration et le repliage dès 20 Mo ou 300 000 lignes.</sub>

## Le tableur pour fichiers géants

Un CSV ou un TSV s'ouvre dans une vraie grille, quelle que soit sa taille : le fichier est projeté
en mémoire et indexé en parallèle, le premier écran s'affiche avant la fin de la lecture.

- Séparateur, encodage et ligne de titres reconnus seuls ; colonnes typées (nombres, dates, booléens).
- Filtre, tri, statistiques par colonne, dédoublonnage, regroupement, comparaison de deux fichiers,
  fusion, découpage, anonymisation, colonnes calculées.
- Modifications, annuler / rétablir, enregistrement atomique avec copie de secours.
- Export Excel, SQLite, Parquet, JSON, HTML, Markdown ; lecture directe des `.gz` et `.zst` ;
  suivi en direct d'un fichier qui grandit (`tail -f`).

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

`Ctrl-Maj-H` montre toutes les classes qui héritent d'un type ; `Ctrl-Alt-H` fait de même pour les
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
- Client MySQL / MariaDB et SQLite intégré, tunnel SSH, mots de passe chiffrés dans le trousseau
  du système, import des connexions d'IntelliJ / DataGrip.
- Complétion et vérification SQL ; requêtes écrites dans le code (PHP, JS…) vérifiées contre le
  schéma réel.
- Résultats en continu dans une grille modifiable (modifications appliquées en transaction),
  arrêt d'une requête longue, plan d'exécution (EXPLAIN) en arbre.
- Export CSV, JSON, SQL, Markdown, Excel ; sauvegarde et restauration parallèles (zstd / gzip) ;
  comparaison de structures et génération des `ALTER`.
- Correction et explication d'une requête en erreur avec l'IA.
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
