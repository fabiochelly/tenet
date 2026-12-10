# Installer Tenet

Chaque version publiée sur <https://github.com/fabiochelly/tenet/releases> contient :

| Système | Fichier | Contenu |
|---|---|---|
| Linux x86_64 | `tenet-<v>-x86_64-linux.tar.gz` | `tenet`, `tenet-mago`, `tenet.desktop`, `tenet.svg`, `install.sh` |
| macOS (Apple Silicon et Intel) | `tenet-<v>-macos-universal.dmg` (ou `.zip`) | `Tenet.app` |
| Windows x86_64 | `tenet-<v>-windows-x86_64-setup.exe` ou `…-windows-x86_64.zip` | `tenet.exe`, `tenet-mago.exe` |

`tenet-mago` (l'analyse PHP résidente) doit rester à côté de `tenet`. Chaque fichier a son
empreinte `.sha256`.

## Linux

```sh
curl -fsSL https://github.com/fabiochelly/tenet/releases/latest/download/install.sh | sh
```

ou, depuis l'archive décompressée : `./install.sh` (installe dans `~/.local/bin`, sans droits
administrateur).

## macOS : application non signée

Tenet n'est pas signé par un certificat de développeur Apple ni notarié. Au premier lancement,
Gatekeeper refuse de l'ouvrir (« Tenet est endommagé » ou « développeur non identifié »).
Après avoir glissé `Tenet.app` dans `Applications` :

```sh
xattr -d com.apple.quarantine /Applications/Tenet.app
```

ou bien : clic droit sur Tenet.app › Ouvrir › Ouvrir (une fois), ou Réglages Système ›
Confidentialité et sécurité › « Ouvrir quand même ».

Pour le lancer depuis un terminal (`tenet dossier`) :

```sh
ln -s /Applications/Tenet.app/Contents/MacOS/tenet /usr/local/bin/tenet
```

Le trousseau de macOS peut demander, après une mise à jour, d'autoriser Tenet à lire sa clé
(mots de passe des bases de données) : « Toujours autoriser ».

## Windows : SmartScreen

L'installateur et `tenet.exe` ne sont pas signés : SmartScreen affiche « Windows a protégé
votre ordinateur ». Cliquer sur **Informations complémentaires**, puis **Exécuter quand même**.
L'installateur s'installe pour l'utilisateur courant (`%LOCALAPPDATA%\Programs\Tenet`), sans
droits administrateur ; il peut ajouter Tenet au PATH. La version `.zip` se lance telle quelle.

Git pour Windows (<https://git-scm.com/downloads/win>) est nécessaire aux fonctions git.

## Outils externes

Tenet se sert de programmes externes qu'il ne contient pas : llama-server et ses modèles
(autocomplétion, messages de commit), ruff, ty, oxlint, Node.js et les serveurs de langage
(intelephense, typescript-language-server, basedpyright), des polices (JetBrains Mono, Inter,
Noto Color Emoji). La fenêtre **Outils externes** (palette de commandes : « Outils externes »)
les montre, trouvés ou non, et télécharge les versions officielles pour le système et le
processeur courants, vérifiées par leur empreinte SHA-256, dans :

| Système | Dossier |
|---|---|
| Linux | `~/.local/share/tenet/tools` (modèles : `…/tenet/models`) |
| macOS | `~/Library/Application Support/tenet/tools` |
| Windows | `%LOCALAPPDATA%\tenet\tools` |

Tenet les préfère ensuite à ceux du PATH. Quand une fonction a besoin d'un outil absent, Tenet
propose de l'installer. Git n'est pas installé par Tenet : la fenêtre indique où le prendre.

Les versions sont épinglées dans `crates/tenet-app/src/tools.rs`. Pour en monter une : changer
ses adresses, puis `python3 packaging/tool-hashes.py --write` recalcule empreintes et tailles.

## Réglages et données

| Système | Réglages | État, journaux |
|---|---|---|
| Linux | `~/.config/tenet` | `~/.local/state/tenet` |
| macOS | `~/Library/Application Support/tenet` | idem |
| Windows | `%APPDATA%\tenet` | `%LOCALAPPDATA%\tenet` |
