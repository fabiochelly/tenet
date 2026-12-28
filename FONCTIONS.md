# Tenet — fonctions principales

IDE natif écrit en Rust (rendu GPU, Linux · macOS · Windows) : la navigation et les
refactorisations d'un IntelliJ, la légèreté d'un éditeur de texte.

Les fonctions sont classées par importance : ① le cœur, sans lequel Tenet n'est pas un IDE ;
② ce qui le rend complet au quotidien ; ③ les outils intégrés qui évitent d'en ouvrir d'autres ;
④ le confort.

---

## ① Le cœur

### 1. Éditeur de code rapide
- Coloration Tree-sitter de nombreux langages (PHP, JS/TS, Python, Rust, HTML, CSS, SQL,
  JSON, YAML, TOML, Bash…), y compris les langages imbriqués (HTML/CSS/JS/SQL dans les chaînes
  PHP, `<style>` et `<script>` dans le HTML).
- Multi-curseurs, sélection en colonne, extension de sélection, déplacement et duplication de
  lignes, retour à la ligne automatique, repli de blocs.
- Défilement collant (en-têtes des blocs englobants), minimap, éditeurs côte à côte (groupes
  d'onglets divisés).
- Très gros fichiers : arbre syntaxique limité à la partie affichée au-delà de 5 Mo
  (10 Mo de PHP ouverts en ~230 Mo de mémoire).
- Encodage d'origine conservé à l'enregistrement (UTF-16, Windows-1252).

### 2. Compréhension du code et navigation
- Index des symboles du projet, gardé sur disque (prêt en ~150 ms au relancement).
- Inférence des types PHP (new, phpdoc, instanceof, foreach, chaînes d'appels, fabriques).
- Aller au fichier / symbole / méthode (`Ctrl-Maj-N`, `Ctrl-N`, `Ctrl-G`), CamelHumps.
- Déclaration (`Ctrl-B`, Ctrl-clic), implémentations, méthode parente, hiérarchie des types
  (`Ctrl-Maj-H`), marques d'héritage.
- Compteurs d'usages au-dessus des déclarations, recherche des usages (`Alt-F7`).
- Infobulles : type et valeur des variables et constantes, documentation PHP.

### 3. Refactorisations
- Renommer (`Maj-F6`), extraire variable / constante / méthode, intégrer variable ou méthode,
  changer une signature, déplacer une classe.
- Suppression sûre, monter / descendre des membres, extraire une interface ou une classe
  abstraite.
- Actions contextuelles `Alt-Entrée` (types `@var`, imports, corrections).

### 4. Complétion
- Complétion qui connaît le code et les types (`->` et `::` comme PhpStorm), fenêtre colorée
  qui dit ce qu'est chaque proposition.
- Modèles de code avec champs, postfixes, « Entourer de » (`Ctrl-Alt-T`), Générer (`Alt-Inser`),
  imports (ajout trié, optimisation).
- Emmet (HTML, JSX, CSS) déployé par Tab.

### 5. Analyse et diagnostics
- Analyse PHP résidente (Mago), PHPStan, ruff, ty, oxlint, serveurs de langage (intelephense,
  typescript-language-server, basedpyright).
- Inspections propres à Tenet (requêtes SQL non vérifiées, code inatteignable, données HTTP
  vers SQL / commande / chemin…).
- Messages réécrits en français clair, bruit écarté (alertes ramenées aux vrais bugs).
- Gravité réglable par inspection, par analyseur et par projet ; `@noinspection` respecté ;
  panneau Problèmes.
- SQL dans les chaînes vérifié contre le schéma réel de la base du projet.
- Audit de sécurité du projet, à la demande et en arrière-plan : Psalm (propagation des
  entrées en PHP), Gitleaks (secrets dans tout l'historique git, valeurs masquées), Trivy
  (Dockerfile, docker-compose), Opengrep (règles libres de Tenet et du projet), ZAP baseline
  (application locale seulement). Outils téléchargés à la demande (versions épinglées,
  SHA-256), rapports SARIF lus par un lecteur générique ; constats groupés par outil et
  gravité, aussi dans le panneau Problèmes.

### 6. Git
- Gouttière des modifications, blame, comparaison avec HEAD, panneau des modifications.
- Commit (complet ou partiel par blocs), push, pull, branches, journal (`Alt-9`), historique
  d'un fichier.
- Git avancé : rebase interactif, cherry-pick, revert, mise de côté (shelve) par fichiers ou
  blocs.
- Message de commit rédigé par l'IA (locale, Gemini ou Claude).

---

## ② Le quotidien

### 7. Recherche et remplacement
- Barre de recherche du fichier (regex expliquées, aperçu du remplacement).
- Rechercher / remplacer dans le projet en direct (filtre, portée, aperçu, `$1`).
- Palette de commandes (`Ctrl-P`) qui trouve tout.

### 8. Multibuffer
- Extraits de plusieurs fichiers modifiables en place dans un seul onglet (résultats de
  recherche, usages, problèmes, modifications git).
- S'ouvre d'un bouton (ou `Ctrl-Alt-Maj-M`) depuis la fenêtre de recherche du projet.
- Curseurs multiples d'un fichier à l'autre : occurrence suivante (`F4`), toutes les
  occurrences (`Ctrl-J`), Alt-clic ; une saisie commune s'annule d'un coup partout.
- Aperçu sur place : la déclaration (`Ctrl-I`, Ctrl-Maj-clic) ou les usages (`Ctrl-Alt-F7`) dans un encart
  modifiable sous la ligne, sans quitter le fichier ; `Échap` le referme.

### 9. Exécuter, tester, déboguer
- Scripts du projet (`F10`), lancement du fichier courant (`F5`).
- Lanceur de tests : PHPUnit, Pest, Jest, Vitest, `cargo test`, ✓ / ✗ dans la gouttière.
- Débogueur (DAP) : points d'arrêt, pile, variables, exécuter jusqu'au curseur (`Alt-F9`),
  évaluer (`Alt-F8`), PHP / Xdebug dans Docker.

### 10. IA
- Agent local (Gemma 4 26B ou Ornith sur llama.cpp, au choix dans la carte, avec un avertissement
  si la mémoire est trop juste) : plan, critique, application sur une copie, contrôles et
  relecture avant toute modification.
- Agent local, « Corriger un bug » : un formulaire (ce qui se passe, quoi vérifier, à ne pas
  changer), des questions étroites posées deux fois, puis une liste de défauts à cocher ; les
  copies du fichier (une par langue) reçoivent la même correction.
- Agent local, autres formulaires : « Sécurité » et « Performance » posent des questions étroites
  sur la fonction du curseur, deux fois chacune, puis on coche ce qu'il faut corriger ; « Ajouter »
  propose un plan avant d'écrire ; « Renommer » se fait sans modèle, en séparant les usages sûrs
  des noms à vérifier ; « Libre » garde la demande en une phrase. Si la relecture garde un doute,
  la modification est proposée avec un avertissement.
- Autocomplétion IA (locale, Gemini ou Claude).
- Expliquer, corriger la sélection, corriger un problème, chercher des failles, rédiger un
  PHPDoc.

### 11. Historique local
- Chaque enregistrement gardé 3 mois ; frise chronologique (`Ctrl-H`), comparaison et
  restauration.

---

## ③ Outils intégrés

### 12. Bases de données
- Client MySQL / MariaDB et SQLite, tunnel SSH, mots de passe chiffrés dans le trousseau, import
  des connexions IntelliJ / DataGrip.
- Grille de résultats modifiable (en transaction), EXPLAIN en arbre, export CSV / JSON / SQL /
  Markdown / Excel, sauvegarde et restauration, comparaison de structures.
- Correction d'une requête en erreur par l'IA.
- Stockage S3 (AWS, Scaleway, OVH, R2, MinIO…) : parcours des buckets, recherche récursive
  (`*.pdf`), téléchargement et envoi en parallèle (gros fichiers par morceaux, fichiers identiques
  passés), visibilité, liens de téléchargement temporaires ou permanents, taille d'une branche,
  suppression récursive.

### 13. Déploiement et serveur distant
- Déploiements SSH / SFTP : correspondances local / distant, envoi des fichiers non commités,
  comparaison avec la version du serveur (`Ctrl-↓`), liste des déploiements (`Ctrl-Maj-D`).
- Explorateur du serveur distant, édition directe avec renvoi atomique et détection des
  conflits.

### 14. Docker
- Conteneurs groupés par projet compose : état, ports, CPU, mémoire, actions, journaux, shell ;
  images, volumes, réseaux et nettoyage.

### 15. Autres outils
- Terminal intégré (`Alt-F12`).
- Client HTTP (fichiers `.http` / `.rest`, `Ctrl-Entrée`).
- Tableur pour fichiers géants (CSV), aperçu Markdown, éditeur hexa, aperçu des images, zips
  modifiables.
- Comparaison de fichiers et de dossiers.

---

## ④ Confort

### 16. Interface et réglages
- Démarrage quasi instantané, analyses sur des fils à part (l'interface ne gèle pas), chien de
  garde.
- Session et onglets restaurés au lancement.
- Raccourcis à la IntelliJ, entièrement personnalisables (`~/.config/tenet/keymap.json`).
- Réglages avec formulaire et description de chaque clé (`F1`), guide interactif (`Maj-F1`).
- Thèmes de code (Graphite, Darcula, Catppuccin, One Dark Pro, Dracula…), styles d'onglets et
  de barre de défilement, polices natives, échelle de l'interface, menu natif sur macOS.
- Outils externes trouvés ou téléchargés automatiquement (llama-server, ruff, serveurs de
  langage, polices) ; paquets Linux, macOS (.dmg) et Windows (installateur).
