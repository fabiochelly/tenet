---
name: Tenet
description: Un établi de graphite pour le code, sombre, mat et dense, avec un seul accent indigo.
colors:
  indigo: "#7480ee"
  indigo-text: "#a3abff"
  indigo-fill: "#5e6ad2"
  indigo-fill-hover: "#6773dd"
  graphite-bg: "#111217"
  graphite-field: "#131419"
  graphite-editor: "#14161d"
  graphite-solid: "#181a21"
  graphite-raise: "#1f2129"
  graphite-raise-2: "#292c36"
  line: "#272a33"
  line-strong: "#383c48"
  text: "#ededf0"
  text-muted: "#9b9da6"
  text-faint: "#7f828c"
  decor: "#656871"
  on-accent: "#ffffff"
  current-line: "#07080a"
  row-active: "#262a44"
  row-chosen: "#2a2e4a"
  success: "#4cc38a"
  warning: "#e49435"
  danger: "#f06a6f"
  danger-fill: "#924950"
  danger-fill-hover: "#ae5359"
  orange: "#f0a45a"
  caret: "#f7d046"
  gold: "#e0af68"
  neon: "#1fc8ff"
  search-blue: "#7aa2f7"
  search-violet: "#bb9af7"
  git-added: "#4f9e6c"
  git-modified: "#5583c9"
  git-deleted: "#8b909c"
  git-untracked: "#d0835a"
typography:
  heading:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "18px"
    fontWeight: 400
  query:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "16px"
    fontWeight: 400
  body:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "14px"
    fontWeight: 400
  row:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "13px"
    fontWeight: 400
  control:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "12.5px"
    fontWeight: 500
  detail:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "12px"
    fontWeight: 400
  caption:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "11.5px"
    fontWeight: 400
  section-label:
    fontFamily: "Inter, Roboto, Noto Sans, sans-serif"
    fontSize: "11px"
    fontWeight: 600
    letterSpacing: "0.6px"
  code:
    fontFamily: "MonoLisa, Cascadia Code, Monaco, JetBrains Mono, monospace"
    fontSize: "15px"
    fontWeight: 400
    lineHeight: 1.55
  key-cap:
    fontFamily: "MonoLisa, Cascadia Code, Monaco, JetBrains Mono, monospace"
    fontSize: "11px"
    fontWeight: 400
rounded:
  mark: "4px"
  sm: "5px"
  row: "6px"
  md: "7px"
  menu: "8px"
  window: "10px"
  palette: "14px"
spacing:
  item-y: "4px"
  menu: "6px"
  item-x: "8px"
  button-x: "10px"
  window: "14px"
components:
  button-primary:
    backgroundColor: "{colors.indigo-fill}"
    textColor: "{colors.on-accent}"
    typography: "{typography.control}"
    rounded: "{rounded.row}"
    height: "28px"
    padding: "0 11px"
  button-primary-hover:
    backgroundColor: "{colors.indigo-fill-hover}"
  button-secondary:
    backgroundColor: "{colors.graphite-raise}"
    textColor: "{colors.text}"
    typography: "{typography.control}"
    rounded: "{rounded.row}"
    height: "28px"
    padding: "0 11px"
  button-secondary-hover:
    backgroundColor: "{colors.graphite-raise-2}"
  button-danger:
    backgroundColor: "{colors.danger-fill}"
    textColor: "{colors.on-accent}"
    rounded: "{rounded.md}"
    height: "32px"
    padding: "0 14px"
  button-danger-hover:
    backgroundColor: "{colors.danger-fill-hover}"
  icon-button:
    textColor: "{colors.text-muted}"
    rounded: "{rounded.md}"
    size: "24px"
  icon-button-hover:
    backgroundColor: "{colors.graphite-raise-2}"
    textColor: "{colors.text}"
  menu-item:
    textColor: "{colors.text}"
    typography: "{typography.row}"
    rounded: "{rounded.sm}"
    height: "30px"
    padding: "0 10px"
  menu-item-hover:
    backgroundColor: "{colors.graphite-raise-2}"
  tree-row:
    textColor: "{colors.text-muted}"
    typography: "{typography.row}"
    rounded: "{rounded.row}"
    height: "26px"
  tree-row-active:
    backgroundColor: "{colors.row-active}"
    textColor: "{colors.text}"
  palette-row:
    textColor: "{colors.text}"
    rounded: "{rounded.menu}"
    height: "34px"
    padding: "0 12px"
  palette-row-chosen:
    backgroundColor: "{colors.row-chosen}"
    textColor: "{colors.text}"
  tab:
    textColor: "{colors.text-muted}"
    typography: "{typography.control}"
    height: "28px"
  tab-active:
    textColor: "{colors.text}"
  search-trigger:
    backgroundColor: "{colors.graphite-field}"
    textColor: "{colors.text-faint}"
    rounded: "{rounded.menu}"
    height: "30px"
    width: "300px"
  checkbox:
    backgroundColor: "{colors.graphite-field}"
    rounded: "{rounded.mark}"
    size: "16px"
  checkbox-checked:
    backgroundColor: "{colors.indigo}"
    textColor: "{colors.on-accent}"
  key-cap:
    textColor: "{colors.text-muted}"
    typography: "{typography.key-cap}"
    rounded: "{rounded.mark}"
    height: "18px"
    padding: "0 5px"
---

# Design System: Tenet

## Overview

**Creative North Star: "L'établi de graphite"**

Tenet est un plan de travail sombre et mat, où chaque outil a sa place. L'interface s'efface :
seuls le code et l'outil en main ressortent. Les fonds sont des gris presque noirs, très proches
les uns des autres ; la profondeur vient de petits écarts de ton et de filets d'un pixel.

La densité est celle d'un outil utilisé toute la journée : petites tailles, lignes serrées,
libellés courts. Rien ne grossit ni ne se déplace au survol. La couleur porte une information
(action, état, langage, git) ou n'est pas là.

Tenet est une application de bureau en Rust (egui), sans HTML ni CSS. Les « px » de ce document
sont des points logiques egui. Les valeurs de référence sont dans `crates/tenet-app/src/theme.rs`
et les composants communs dans `crates/tenet-app/src/widgets.rs`.

**Key Characteristics:**
- Thème sombre uniquement, gris neutres à peine bleutés.
- Un seul accent d'interface, l'indigo.
- Filets d'un pixel et écarts de ton ; ombres réservées à ce qui flotte.
- Texte d'interface de 11 à 14 px, code à 15 px.
- Transitions de survol de 90 ms, sans mouvement.

## Colors

Une palette de graphite presque monochrome, réveillée par un indigo ; les couleurs vives
appartiennent au code et aux états.

### Primary
- **Indigo** (#7480ee) : repères actifs, case cochée, curseur des champs, bord de la ligne choisie.
- **Indigo clair** (#a3abff) : texte et icônes d'accent, liens, lettres trouvées par la recherche.
- **Indigo plein** (#5e6ad2) : fond des boutons principaux, sous un texte blanc.

### Secondary
- **Bleu de recherche** (#7aa2f7) et **violet de recherche** (#bb9af7) : pastille de la loupe et
  filet sous le champ de la palette de commandes.
- **Néon** (#1fc8ff) : onglet actif et occurrences trouvées dans le code.

### Tertiary
- **Vert d'état** (#4cc38a) : réussite, service en marche, branche git.
- **Orange d'alerte** (#e49435) : avertissement. **Rouge d'erreur** (#f06a6f) : erreur, danger.
- **Jaune du curseur** (#f7d046) : curseur de texte du code, et lui seul.
- **Or** (#e0af68) : occurrences du nom sous le curseur.
- **Git** : ajouté (#4f9e6c), modifié (#5583c9), supprimé (#8b909c), non suivi (#d0835a), dans la
  gouttière et sur les noms de fichiers.

### Neutral
- **Fond** (#111217) : fond le plus profond, intérieur des champs de saisie standard.
- **Champ** (#131419) : barre du haut, explorateur, barre d'onglets, pied de fenêtre.
- **Éditeur** (#14161d) : fond du code. La ligne du curseur est plus sombre (#07080a).
- **Plein** (#181a21) : menus, fenêtres, palette de commandes.
- **Relevé** (#1f2129) et **relevé 2** (#292c36) : boutons au repos, puis au survol.
- **Filet** (#272a33) et **filet fort** (#383c48) : séparations ; contours de ce qui flotte ou se
  clique.
- **Texte** (#ededf0), **texte atténué** (#9b9da6), **texte effacé** (#7f828c) : trois niveaux.
- **Décor** (#656871) : chevrons, séparateurs, icônes au repos, numéros de ligne ; jamais une phrase.

### Named Rules
**The Un Seul Accent Rule.** L'indigo est le seul accent d'action de l'interface. Une autre couleur
vive doit désigner un état, un langage, un service ou une recherche.

**The Graphite Partout Rule.** Graphite est la seule palette de l'interface, module Bases de
données compris. Tokyo Night ne colore que le code (PHP, SQL…). `crates/tenet-dbui/src/theme.rs`
recopie les valeurs de `crates/tenet-app/src/theme.rs` : les changer ensemble.

**The Texte Effacé Rule.** Le texte effacé (#7f828c) tient 4.5:1 sur le fond, les champs, les
fenêtres et l'éditeur, mais pas sur les fonds relevés (#1f2129, #292c36) : là, prendre le texte
atténué (#9b9da6). Le décor (#656871) n'atteint que 3:1. Un test de `theme.rs` vérifie ces seuils.

## Typography

**Body Font:** la police native d'abord : San Francisco sur macOS, Segoe UI sur Windows, Inter sur
Linux (puis Roboto, Noto Sans). L'utilisateur peut en choisir une autre.
**Label/Mono Font:** la première trouvée parmi MonoLisa, Cascadia Code, Monaco, JetBrains Mono…

Une linéale neutre pour l'interface, une chasse fixe à italique marqué pour le code. La hiérarchie
vient de la graisse et du ton plus que de la taille.

### Hierarchy
- **Heading** (400, 18px) : style de titre par défaut d'egui, rare.
- **Query** (400, 16px) : saisie de la palette de commandes.
- **Body** (400, 14px) : texte courant des fenêtres ; base de l'échelle de l'interface.
- **Row** (400, 13px) : lignes de l'explorateur et des menus ; 500 pour le fichier actif.
- **Control** (500, 12.5px) : boutons, onglets, Local / Remote.
- **Detail** (400, 12px) et **Caption** (400, 11.5px) : chemins, raccourcis, compteurs.
- **Section label** (600, 11px, espacement 0.6px, capitales) : titres de panneau comme « PROJECT ».
- **Code** (400, 15px, interligne 1.55) : éditeur ; commentaires en vrai italique.
- **Key cap** (400, 11px, chasse fixe) : touches dessinées.

### Named Rules
**The Taille de l'Utilisateur Rule.** Le réglage `ui_font_size` met à l'échelle toute l'interface
(14 = 100 %) et `code_font_size` règle le code à part. Une surface nouvelle doit rester juste quand
ces deux valeurs changent.

**The Largeur Stable Rule.** Passer un libellé en graisse 500 ne doit rien déplacer : réserver la
largeur de la version grasse, comme le font les onglets.

## Layout

Une coque fixe entoure le code : barre du haut (46px), explorateur à gauche, onglets (40px),
éditeur au centre, pied de fenêtre (36px). Les panneaux Problèmes, Tests, Débogueur et Terminal
s'ouvrent en bas ; l'explorateur et les panneaux se redimensionnent.

- **Hauteurs de ligne :** explorateur 26px, menu 30px, palette de commandes 34px.
- **Rythme :** 8px en largeur et 4px en hauteur entre éléments ; marge de 6px dans les menus, de
  14px dans les fenêtres.
- **Icônes :** 14 ou 16px, avec 6 à 10px avant le libellé. Zone cliquable de 24px pour une icône
  seule.
- **Palette de commandes :** centrée, à 11 % du haut de la fenêtre, 13 lignes au plus.
- **Place manquante :** le texte se tronque avec « … » ; la mention secondaire cède avant le nom.

## Elevation & Depth

Tout ce qui est ancré est plat : la profondeur se lit dans l'écart de ton entre les fonds et dans
un filet d'un pixel. Seul ce qui flotte au-dessus du travail porte une ombre, noire et diffuse.

### Shadow Vocabulary
- **Menu** (`box-shadow: 0 10px 30px rgba(0,0,0,0.50)`) : menus et listes ancrées.
- **Fenêtre** (`box-shadow: 0 16px 40px rgba(0,0,0,0.75)`) : fenêtres egui.
- **Palette** (`box-shadow: 0 28px 70px rgba(0,0,0,0.59)`) : palette de commandes et sélecteurs.

### Named Rules
**The Ancré donc Plat Rule.** Un panneau, une ligne ou un bouton posé dans la fenêtre n'a pas
d'ombre. S'il en faut une pour le distinguer, c'est le ton ou le filet qui est mal choisi.

**The Lueur de l'Actif Rule.** Une lueur ou un dégradé fin marque uniquement l'élément actif :
l'onglet ouvert (trait néon de 1.5px et halo discret), le champ de recherche (filet de 1.5px).
Jamais en décoration ni sur plusieurs éléments à la fois.

## Shapes

Des angles serrés, qui s'ouvrent avec la taille de l'objet : marques et touches (4px), éléments de
menu (5px), lignes et boutons compacts (6px), boutons et icônes (7px), menus et champs (8px),
fenêtres (10px), palette de commandes (14px). Les pastilles (branche, compteurs, étiquettes) sont
entièrement arrondies.

Les contours font un pixel, dessinés vers l'intérieur et calés sur les pixels physiques. Les icônes
sont au trait et teintées ; celles des fichiers et des symboles, reprises d'IntelliJ, gardent leurs
couleurs.

## Components

### Buttons
Compacts et mats : le survol change le ton, jamais la taille.
- **Principal :** indigo plein, texte blanc 500, 28px de haut, angles de 6px (7px dans certaines
  vues). Au survol, le fond glisse de 40 % vers l'indigo.
- **Secondaire :** fond relevé (#1f2129), contour filet fort ; relevé 2 au survol.
- **Danger :** rouge sourd (#924950), texte blanc, 32px ; réservé aux suppressions.
- **Icône :** sans fond au repos, texte atténué ; relevé 2 et texte plein au survol ou ouvert.
- **Désactivé :** fond relevé, texte effacé.
- **Focus :** un seul anneau pour toute l'interface (`widgets::focus_ring`), 1.5px, indigo clair
  (#a3abff), montré après Tab et caché au clic. Un bouton n'en dessine pas lui-même.
- **Dialogue :** il appelle `widgets::capture_input` ; Tab tourne entre ses boutons, et Entrée
  valide seulement si aucun bouton n'a le focus (`widgets::enter_is_free`).

### Chips
Pastille de 18px, texte de 11 à 11.5px, fond de sa propre couleur à 14–17 % d'opacité ; relevé 2
et texte atténué quand elle n'a pas de couleur.

### Cards / Containers
Pas de cartes décoratives. Un groupe est délimité par un ton de fond ou un filet ; les fenêtres
ont un fond plein, un contour filet fort et des angles de 10px.

### Inputs / Fields
En creux, plus sombres que ce qui les entoure.
- **Champ standard :** fond #111217, texte plein, curseur indigo de 2px qui ne clignote pas.
- **Focus (tableur) :** contour indigo et anneau de 4px à 25 % ; erreur : contour rouge et anneau
  de 3px à 20 %.
- **Case à cocher :** 16px, angles de 4px ; cochée, indigo avec une coche blanche ; focus,
  anneau commun.
- **Interrupteur :** 34 × 18px, indigo plein quand il est actif, pastille blanche.
- **Sélecteur segmenté :** cadre commun, segment choisi teinté d'indigo.

### Navigation
- **Onglets :** 28px de haut dans une barre de 40px ; icône, nom, croix ou point « non
  enregistré ». L'actif passe en texte plein 500, avec le trait néon au pied de la barre. D'autres
  styles se choisissent dans les réglages ; « neon » est celui par défaut.
- **Explorateur :** lignes de 26px ; fichier actif sur fond indigo sourd (#262a44), survol en
  relevé. La couleur du nom donne l'état git ; le rouge signale un fichier qui ne se charge pas.
- **Pied de fenêtre :** groupes d'icônes de 24px, ternies à 42 % au repos, à 75 % au survol ;
  l'icône active s'allume dans sa couleur, sans fond.

### Menus
Fond plein, contour filet fort, angles de 8px, marge de 6px. Ligne de 30px : icône de 16px,
libellé, raccourci à droite. Désactivé à 40 % d'opacité. Le focus clavier a l'aspect du survol.

**Couleurs des menus :** dans tous les menus (principal, contextuels, « ⋯ »), l'icône est colorée
selon le genre d'action, la même couleur partout : bleu (ouvre, montre, cherche, sélectionne), vert
(ajoute, enregistre, lance), jaune (modifie, annule), violet (compare, historique, structure,
analyse, IA), cyan (envoie, récupère, installe), orange (le sous-menu Git), gris (copie, ferme,
masque, règle), rouge (détruit, arrête ; survol rouge). La couleur suit l'action, pas le dessin. Ordre : l'action la plus courante en haut, des groupes de quatre lignes au plus, les
variantes d'une même action en sous-menu, ce qui détruit seul en bas. Code : `Tone`
(`tenet-app/src/widgets.rs`), `commands::tone` et `menu.rs` (`tenet-dbui`).

**Texte en lecture seule :** partout où l'on montre du code (comparaison, version passée, ancien
code d'un bloc git), il se sélectionne et se copie comme dans l'éditeur. Code : `textsel.rs`.

### Palette de commandes (signature)
Le cœur de l'interface. Champ de 52px avec une loupe dans une pastille bleue et un filet bleu-violet
dessous ; lignes de 34px. La ligne choisie a un fond indigo sourd (#2a2e4a), un contour indigo à
55 % et un trait de 3px à gauche. Les lettres trouvées passent en indigo clair 600.

### Méthode du curseur (signature)
La méthode où se trouve le curseur est posée sur une carte vitrée à peine visible : voile de 1 %,
reflet au coin haut gauche, filet de lumière en haut. Elle situe le lecteur sans colorer le code.

## Do's and Don'ts

### Do:
- **Do** prendre les couleurs dans `crates/tenet-app/src/theme.rs` et les composants dans
  `widgets.rs` avant d'en écrire de nouveaux.
- **Do** mettre le texte blanc sur l'indigo plein (#5e6ad2, 4.7:1) et non sur l'indigo (#7480ee,
  3.5:1).
- **Do** montrer le focus clavier sur chaque élément cliquable : ne jamais appeler deux
  fois `interact` sur le même identifiant, un `Sense::hover()` lui retire le focus.
- **Do** limiter les transitions au ton, en 90 ms, et les couper quand `animation_time` vaut 0.
- **Do** écrire les raccourcis en touches dessinées dans la palette, en texte à droite dans les
  menus.
- **Do** doubler la couleur d'un état par une icône, un nombre ou un texte.

### Don't:
- **Don't** colorer l'interface avec Tokyo Night (#1a1b26, #7aa2f7) : il est réservé au code.
- **Don't** ajouter une lueur ou un dégradé ailleurs que sur l'élément actif.
- **Don't** écrire une information utile avec la couleur de décor (#656871).
- **Don't** agrandir ni déplacer un élément au survol (`expansion` reste à 0).
- **Don't** faire clignoter le curseur ni animer en continu une vue au repos : chaque image coûte de
  la batterie.
- **Don't** employer le triangle plein d'egui dans les listes déroulantes : c'est un chevron.
