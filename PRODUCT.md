# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

**En premier : le développeur PHP / web** qui travaille toute la journée sur de gros projets PHP,
JavaScript et SQL, et qui vient d'IntelliJ ou de PhpStorm. Il garde Tenet ouvert en permanence et
passe sans cesse du code à la recherche, à git, à la base de données et au serveur.

Les autres langages (TypeScript, Python, Rust…) sont pris en charge, mais passent en second quand
il faut trancher.

## Product Purpose

Un IDE natif qui ne fait jamais attendre : la navigation et les refactorisations d'un IntelliJ, la
légèreté d'un éditeur de texte. C'est réussi quand le développeur ne sent aucune attente et n'est
pas submergé d'informations.

## Positioning

Une vraie compréhension du code PHP (index du projet, inférence des types, analyse résidente, SQL
des chaînes vérifié contre le schéma réel de la base) dans un binaire Rust rendu par le GPU, sans
Electron ni JVM, qui s'ouvre presque instantanément.

## Operating Context

- Application de bureau : Linux, macOS, Windows. Utilisée au clavier et à la souris, souvent sur
  un portable, pendant de longues sessions.
- Raccourcis à la IntelliJ, modifiables dans `~/.config/tenet/keymap.json` ; toutes les commandes
  se trouvent dans la palette (`Ctrl-P`).
- Remplace des outils séparés : terminal, git, bases de données, stockage S3, déploiement SFTP,
  Docker, client HTTP, lanceur de tests, débogueur, tableur pour fichiers géants.
- Interface en français, anglais et espagnol. Les textes sont écrits en français dans le code et
  traduits par une table (`crates/tenet-app/src/i18n.rs`).

## Capabilities and Constraints

- **Interface native en Rust, avec egui / eframe (OpenGL).** Pas de HTML, de CSS ni de navigateur.
  La valeur `web` de `## Platform` est un choix par défaut : le format d'impeccable n'a pas de
  valeur pour le bureau. Les conseils propres au web ou au mobile ne s'appliquent pas tels quels,
  et le mode live d'impeccable ne peut pas servir.
- Performance, dans cet ordre : réactivité, puis processeur (batterie), puis mémoire. Un gain de
  mémoire ne doit jamais coûter de la vitesse.
- L'interface ne gèle pas : indexation, analyse et git tournent sur des fils à part.
- Les analyses restent génériques : elles ne sont pas taillées sur les conventions d'un seul
  projet.
- La liste des fonctions, par importance, est dans `FONCTIONS.md`.

## Brand Commitments

- Nom : Tenet. Icône : `packaging/tenet.svg`.
- Phrase d'accroche actuelle : « Un IDE natif, écrit en Rust, qui ne fait jamais attendre. »
- Messages en langage clair ; ceux des analyseurs sont réécrits et leur bruit est écarté.

## Evidence on Hand

- Mesures comparées à Zed, VS Code et IntelliJ (lancement, mémoire, processeur, gros fichiers),
  avec leurs conditions : `README.md`. Les reprendre avec la version et la date de mesure.
- Captures : `docs/screenshots/` (accueil, palette, recherche, hiérarchie, terminal, Markdown).
- Absents du dépôt, à ne pas inventer : témoignages, nombre d'utilisateurs, clients, presse.

## Product Principles

1. **La réactivité et la sobriété l'emportent.** Face à l'étendue des outils ou à la fidélité à
   IntelliJ, c'est l'absence d'attente et de surcharge qui tranche.
2. **Trouvable plutôt qu'affiché.** Une fonction secondaire vit dans la palette, pas à l'écran en
   permanence.
3. **Moins de bruit.** Listes courtes, pas de message superflu, seules les alertes utiles.
4. **Le clavier d'abord**, avec des raccourcis familiers à qui vient d'IntelliJ.
5. **Tout au même endroit, sans encombrer.** Les outils intégrés évitent d'en ouvrir d'autres ;
   ils ne doivent pas alourdir l'éditeur.

## Accessibility & Inclusion

Exigences pour les futurs travaux d'interface (la conformité de l'existant n'a pas été vérifiée) :

- Contraste WCAG AA : 4,5:1 pour le texte, 3:1 pour les grands textes et les icônes utiles.
- Chaque action atteignable au clavier, avec un focus visible.
- Réglage de réduction des animations respecté partout. Aujourd'hui, la fonction `reduced_motion`
  n'est appelée que dans le module tableur (`crates/tenet-app/src/sheet/`).
