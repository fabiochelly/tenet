//! Les outils externes de Tenet (llama-server et ses modèles, ruff, ty, oxlint, Node.js et les
//! serveurs de langage, polices) : où les trouver, et leur téléchargement depuis les versions
//! officielles, pour le système et le processeur courants, dans `<données>/tools/<outil>/`.
//! Tenet les préfère ensuite à ceux du PATH.
//!
//! Les versions sont épinglées dans [`TOOLS`], avec l'empreinte SHA-256 de chaque archive.
//! Monter une version : changer les adresses, puis `python3 packaging/tool-hashes.py`, qui
//! recalcule les empreintes et les tailles (publiées par GitHub, Hugging Face, nodejs.org).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::platform;

/// Une archive (ou un fichier) pour une plateforme : « linux-x86_64 », « macos-aarch64 »,
/// « windows-x86_64 »… ou « any » (polices, modèles).
pub struct Asset {
    pub platform: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

const fn a(platform: &'static str, url: &'static str, sha256: &'static str, size: u64) -> Asset {
    Asset { platform, url, sha256, size }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Une archive (.tar.gz, .zip) qui contient le programme `exe`.
    Program { exe: &'static str },
    /// Un modèle .gguf, rangé dans `<données>/models/`.
    Model { file: &'static str },
    /// Des polices : ces fichiers, pris dans l'archive (ou le fichier lui-même).
    Font { family: &'static str, files: &'static [&'static str] },
    /// Des paquets npm, installés dans `<données>/servers/` (Node.js d'abord s'il manque).
    Npm { packages: &'static [&'static str], bins: &'static [&'static str] },
    /// À installer soi-même (git) : Tenet le cherche et montre où le prendre.
    Guide { exe: &'static str, url: &'static str },
    /// Un adaptateur de débogage : l'archive (.tar.gz, .zip, .vsix, .whl) dépaquetée telle
    /// quelle dans `tools/<id>/` ; `entry`, le fichier qu'on lance (relatif à ce dossier).
    Adapter { entry: &'static str },
}

pub struct Tool {
    /// Nom du dossier sous `tools/`, et clé des demandes.
    pub id: &'static str,
    pub name: &'static str,
    /// À quoi il sert (en français, traduit à l'affichage).
    pub purpose: &'static str,
    /// Groupe (en français, traduit à l'affichage).
    pub group: &'static str,
    pub version: &'static str,
    pub kind: Kind,
    pub assets: &'static [Asset],
    pub homepage: &'static str,
}

impl Tool {
    /// L'archive de la plateforme courante.
    pub fn asset(&self) -> Option<&'static Asset> {
        let here = current_platform();
        self.assets.iter().find(|a| a.platform == here || a.platform == "any")
    }

    /// Les programmes qu'il fournit (pour retrouver l'outil d'un programme manquant).
    pub fn provides(&self, exe: &str) -> bool {
        match self.kind {
            Kind::Program { exe: e } | Kind::Guide { exe: e, .. } => e == exe,
            Kind::Npm { bins, .. } => bins.contains(&exe),
            _ => false,
        }
    }
}

/// « linux-x86_64 », « macos-aarch64 », « windows-x86_64 »…
pub fn current_platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

const LLAMA: &str = "https://github.com/ggml-org/llama.cpp";

/// Les outils, versions épinglées. Polices et modèles valent pour toutes les plateformes.
pub static TOOLS: &[Tool] = &[
    Tool {
        id: "llama",
        name: "llama-server",
        purpose: "Autocomplétion et messages de commit par un modèle local (llama.cpp)",
        group: "Intelligence artificielle locale",
        version: "b13880",
        kind: Kind::Program { exe: "llama-server" },
        assets: &[
            a("linux-x86_64", "https://github.com/ggml-org/llama.cpp/releases/download/b13880/llama-b13880-bin-ubuntu-vulkan-x64.tar.gz", "de8998146335e3b1b3a05833e465219c067ff10b4794c3b100fe20b45f6ddb35", 33153923),
            a("linux-aarch64", "https://github.com/ggml-org/llama.cpp/releases/download/b13880/llama-b13880-bin-ubuntu-vulkan-arm64.tar.gz", "9f9304d0878ad8d49e4eaa488d3b3418b582b349f85d69962712630c348aa38a", 28568935),
            a("macos-aarch64", "https://github.com/ggml-org/llama.cpp/releases/download/b13880/llama-b13880-bin-macos-arm64.tar.gz", "9f245b4069528caf10d583ab8a99d784d5419fbae10915ec8f6af888b120d782", 17999232),
            // Plus d'archive pour Mac Intel dans les versions récentes : Marlin-4B n'y marche pas.
            a("macos-x86_64", "https://github.com/ggml-org/llama.cpp/releases/download/b13132/llama-b13132-bin-macos-x64.tar.gz", "74bfdbd08e8443ed6773c5027c9b2b9b71a5c557da68e95fffae665fa7d7cc34", 12840545),
            a("windows-x86_64", "https://github.com/ggml-org/llama.cpp/releases/download/b13880/llama-b13880-bin-win-vulkan-x64.zip", "7cdfd16bd222b31295d97ef27154d55a0604b097fa6231e773dd00152900b95a", 31274323),
        ],
        homepage: LLAMA,
    },
    Tool {
        id: "model-fim",
        name: "Qwen2.5-Coder 1.5B",
        purpose: "Modèle de l'autocomplétion (complète au curseur)",
        group: "Intelligence artificielle locale",
        version: "Q8_0",
        kind: Kind::Model { file: "qwen2.5-coder-1.5b-q8_0.gguf" },
        assets: &[a("any", "https://huggingface.co/ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF/resolve/main/qwen2.5-coder-1.5b-q8_0.gguf", "29871c94d15727a6e243f79a37113d4ae625a6215b5e800bf41a23af2da32832", 1646573056)],
        homepage: "https://huggingface.co/ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF",
    },
    Tool {
        id: "model-instruct",
        name: "Marlin-4B",
        purpose: "Modèle des messages de commit et des petites corrections",
        group: "Intelligence artificielle locale",
        version: "Q4_K_M",
        kind: Kind::Model { file: "Marlin-4B-Q4_K_M.gguf" },
        assets: &[a("any", "https://huggingface.co/SimeronAI/Marlin-4B/resolve/main/Marlin-4B-Q4_K_M.gguf", "b0f5f60f0de3cd5e09623d2fc18e8e3578e0f054b6ad9367b2f2a48a91cf7fde", 2741248992)],
        homepage: "https://huggingface.co/SimeronAI/Marlin-4B",
    },
    Tool {
        id: "ruff",
        name: "ruff",
        purpose: "Analyse et formatage du Python",
        group: "Python",
        version: "0.17.6",
        kind: Kind::Program { exe: "ruff" },
        assets: &[
            a("linux-x86_64", "https://github.com/astral-sh/ruff/releases/download/0.17.6/ruff-x86_64-unknown-linux-gnu.tar.gz", "94b33791f48cd54ab35ad673a443a5c001d3e6d87effeaba9899070b700d45f3", 10250218),
            a("linux-aarch64", "https://github.com/astral-sh/ruff/releases/download/0.17.6/ruff-aarch64-unknown-linux-gnu.tar.gz", "d4eea36ee6228f6c6bbcf0aea4ebf66fe0e595eedc6cffe628d7b8ba3623390f", 9747726),
            a("macos-aarch64", "https://github.com/astral-sh/ruff/releases/download/0.17.6/ruff-aarch64-apple-darwin.tar.gz", "72a886253072cd1bb6a5978a33a5a7add848ee315a8b0f1589f164a11c26328d", 9496139),
            a("macos-x86_64", "https://github.com/astral-sh/ruff/releases/download/0.17.6/ruff-x86_64-apple-darwin.tar.gz", "5e554db9c2663e1b84911446cab0a9fd4aa6d9a14dc751a4869d2f92209dcb70", 10124482),
            a("windows-x86_64", "https://github.com/astral-sh/ruff/releases/download/0.17.6/ruff-x86_64-pc-windows-msvc.zip", "00c5d5793d308e8575b16b7303527110dd49bd02d46db0a8668b0eefdca14c2e", 10307801),
        ],
        homepage: "https://docs.astral.sh/ruff/",
    },
    Tool {
        id: "ty",
        name: "ty",
        purpose: "Vérification des types Python",
        group: "Python",
        version: "1.3.0",
        kind: Kind::Program { exe: "ty" },
        assets: &[
            a("linux-x86_64", "https://github.com/astral-sh/ty/releases/download/1.3.0/ty-x86_64-unknown-linux-gnu.tar.gz", "34f62e8e200cbfd73b360b5ac499b6607afc3295e0edb451578f22161f5ef26e", 18568466),
            a("linux-aarch64", "https://github.com/astral-sh/ty/releases/download/1.3.0/ty-aarch64-unknown-linux-gnu.tar.gz", "e15c9a54dedf86faae94a324f1149489f7c7ee96a5ebd6d2f88a5ed1056ab0cc", 15360200),
            a("macos-aarch64", "https://github.com/astral-sh/ty/releases/download/1.3.0/ty-aarch64-apple-darwin.tar.gz", "19aa0440f0c143d710f49f9eaed76c2c595c91022f56f8322ef4906bea30dee1", 15016845),
            a("macos-x86_64", "https://github.com/astral-sh/ty/releases/download/1.3.0/ty-x86_64-apple-darwin.tar.gz", "57155186abc5128c9f026dc754a25a7960b3d4aaa3486d2dbe030c84e4d1f5d0", 15451966),
            a("windows-x86_64", "https://github.com/astral-sh/ty/releases/download/1.3.0/ty-x86_64-pc-windows-msvc.zip", "510d563c43348b9166f7ffd2db83910855f14867b5db00ef91a2ae5867cd862f", 15811079),
        ],
        homepage: "https://docs.astral.sh/ty/",
    },
    Tool {
        id: "oxlint",
        name: "oxlint",
        purpose: "Analyse du JavaScript et du TypeScript",
        group: "JavaScript et TypeScript",
        version: "1.97.0",
        kind: Kind::Program { exe: "oxlint" },
        assets: &[
            a("linux-x86_64", "https://github.com/oxc-project/oxc/releases/download/oxlint_v1.97.0/oxlint-x86_64-unknown-linux-gnu.tar.gz", "4bec99880b5826776df4e1bf46f51c80258bd4807281e4bd6a0dba4212dbcef2", 7108597),
            a("linux-aarch64", "https://github.com/oxc-project/oxc/releases/download/oxlint_v1.97.0/oxlint-aarch64-unknown-linux-gnu.tar.gz", "53c4403774bf89b65b9cfd28de9a8566ebd62a3ed0fba13bcc62696adc50a6fc", 6575091),
            a("macos-aarch64", "https://github.com/oxc-project/oxc/releases/download/oxlint_v1.97.0/oxlint-aarch64-apple-darwin.tar.gz", "4db3dcb0bf7e0b615a693187382798768b30978192ab94660efba1eec1e19035", 6185804),
            a("macos-x86_64", "https://github.com/oxc-project/oxc/releases/download/oxlint_v1.97.0/oxlint-x86_64-apple-darwin.tar.gz", "ab521295666909850486bb288c61016cf783151c101de8f38ec3c9ed9f2b45db", 6828670),
            a("windows-x86_64", "https://github.com/oxc-project/oxc/releases/download/oxlint_v1.97.0/oxlint-x86_64-pc-windows-msvc.zip", "0097705e1e54856565b37f09a36af6b67166f07db9dbcc607a3a440768961268", 6486265),
        ],
        homepage: "https://oxc.rs/docs/guide/usage/linter.html",
    },
    Tool {
        id: "node",
        name: "Node.js",
        purpose: "Fait tourner les serveurs de langage installés par npm",
        group: "Serveurs de langage",
        version: "26.15.0",
        kind: Kind::Program { exe: "node" },
        assets: &[
            a("linux-x86_64", "https://nodejs.org/dist/v26.15.0/node-v26.15.0-linux-x64.tar.gz", "a531f5c08156828506cb0db029ef0ed4c4411482a2961763bcb1408ff2dbc0c0", 63894106),
            a("linux-aarch64", "https://nodejs.org/dist/v26.15.0/node-v26.15.0-linux-arm64.tar.gz", "7fee839b2ac4e5f1ed4cf56c2e484b317e9ca8e06b7829fa10ba465a98251e67", 63135532),
            a("macos-aarch64", "https://nodejs.org/dist/v26.15.0/node-v26.15.0-darwin-arm64.tar.gz", "6de622de10ad1bd66a25d6d5d9cef09aafc9b9985a79e83dfa0d52f0c93be406", 58355930),
            a("macos-x86_64", "https://nodejs.org/dist/v26.15.0/node-v26.15.0-darwin-x64.tar.gz", "4cb7bb2d4757f21159359588d340a77df31c6055af4948e0891de910474f7f06", 59860348),
            a("windows-x86_64", "https://nodejs.org/dist/v26.15.0/node-v26.15.0-win-x64.zip", "879421a4c4fc4c77a55c8e12ac1e1dadb3c4d4a52292d89d86a853468ba97f53", 41178511),
        ],
        homepage: "https://nodejs.org/",
    },
    Tool {
        id: "lsp-servers",
        name: "typescript-language-server · basedpyright",
        purpose: "Serveurs de langage JavaScript / TypeScript et Python (npm)",
        group: "Serveurs de langage",
        version: "npm",
        kind: Kind::Npm { packages: crate::lsp::NPM_PACKAGES, bins: &["typescript-language-server", "basedpyright-langserver", "basedpyright"] },
        assets: &[],
        homepage: "https://www.npmjs.com/",
    },
    Tool {
        id: "html-validate",
        name: "html-validate",
        purpose: "Validation du HTML (et des pages modèles déclarées dans .tenet/inspections.json)",
        group: "Analyse du HTML",
        version: "npm",
        kind: Kind::Npm { packages: &["html-validate@11"], bins: &["html-validate"] },
        assets: &[],
        homepage: "https://html-validate.org/",
    },
    Tool {
        id: "font-jetbrains-mono",
        name: "JetBrains Mono",
        purpose: "Police à chasse fixe du code",
        group: "Polices",
        version: "2.304",
        kind: Kind::Font { family: "JetBrains Mono", files: &["JetBrainsMono[wght].ttf", "JetBrainsMono-Italic[wght].ttf"] },
        assets: &[a("any", "https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip", "6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf", 5622857)],
        homepage: "https://www.jetbrains.com/lp/mono/",
    },
    Tool {
        id: "font-inter",
        name: "Inter",
        purpose: "Police de l'interface",
        group: "Polices",
        version: "4.1",
        kind: Kind::Font { family: "Inter", files: &["Inter.ttc"] },
        assets: &[a("any", "https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip", "9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e", 33707794)],
        homepage: "https://rsms.me/inter/",
    },
    Tool {
        id: "font-emoji",
        name: "Noto Color Emoji",
        purpose: "Emoji en couleur dans l'éditeur",
        group: "Polices",
        version: "2.051",
        kind: Kind::Font { family: "Noto Color Emoji", files: &["NotoColorEmoji.ttf"] },
        assets: &[a("any", "https://github.com/googlefonts/noto-emoji/raw/v2.051/fonts/NotoColorEmoji.ttf", "72a635cb3d2f3524c51620cdde406b217204e8a6a06c6a096ff8ed4b5fd6e27b", 10673480)],
        homepage: "https://github.com/googlefonts/noto-emoji",
    },
    Tool {
        id: "debugpy",
        name: "debugpy",
        purpose: "Débogueur Python (Microsoft)",
        group: "Débogage",
        version: "1.8.22",
        kind: Kind::Adapter { entry: "debugpy/adapter/__init__.py" },
        assets: &[a("any", "https://files.pythonhosted.org/packages/56/3d/c7dc9f35bc9e22cdb53679f844bee40fd5cff871862f60595869a433400d/debugpy-1.8.22-py2.py3-none-any.whl", "a9e9d3550e15ca479c59333e90845029190531f0cacfedab3b815a57bd913947", 5374857)],
        homepage: "https://github.com/microsoft/debugpy",
    },
    Tool {
        id: "js-debug",
        name: "vscode-js-debug",
        purpose: "Débogueur JavaScript et TypeScript (Node.js, Chrome)",
        group: "Débogage",
        version: "1.151.0",
        kind: Kind::Adapter { entry: "js-debug/src/dapDebugServer.js" },
        assets: &[a("any", "https://github.com/microsoft/vscode-js-debug/releases/download/v1.151.0/js-debug-dap-v1.151.0.tar.gz", "e106f4b93e28240a6d02587709c9b243b866f0fa4a2db3fc44d6e7f69bef27d4", 1265567)],
        homepage: "https://github.com/microsoft/vscode-js-debug",
    },
    Tool {
        id: "php-debug",
        name: "vscode-php-debug",
        purpose: "Débogueur PHP (Xdebug 3)",
        group: "Débogage",
        version: "1.40.2",
        kind: Kind::Adapter { entry: "extension/out/phpDebug.js" },
        assets: &[a("any", "https://github.com/xdebug/vscode-php-debug/releases/download/v1.40.2/php-debug-1.40.2.vsix", "17631993fe800083a2fc89a6782c8bf58a79603ad201ddff60d9b59ba2345d5f", 1797181)],
        homepage: "https://github.com/xdebug/vscode-php-debug",
    },
    Tool {
        id: "codelldb",
        name: "CodeLLDB",
        purpose: "Débogueur Rust, C et C++ (LLDB)",
        group: "Débogage",
        version: "1.12.3",
        kind: Kind::Adapter { entry: CODELLDB },
        assets: &[
            a("linux-x86_64", "https://github.com/vadimcn/codelldb/releases/download/v1.12.3/codelldb-linux-x64.vsix", "1cd7f386598022b51a5b93b9ffa23e812b23f519cfe1833384ec4bef4bfd1be1", 55571094),
            a("linux-aarch64", "https://github.com/vadimcn/codelldb/releases/download/v1.12.3/codelldb-linux-arm64.vsix", "0887f67d440554617894266f80706b700907c36b95e6e49d23b95a0e05318101", 54544514),
            a("macos-aarch64", "https://github.com/vadimcn/codelldb/releases/download/v1.12.3/codelldb-darwin-arm64.vsix", "2f114a990e1b368dd1dbd33c80c0e719767af2d228391ec0df0571c957f9ac91", 45390048),
            a("macos-x86_64", "https://github.com/vadimcn/codelldb/releases/download/v1.12.3/codelldb-darwin-x64.vsix", "e25cc716b94c62c07fec268ff2785d2b797245b160502baef8b9c970a0c4d8e8", 47735596),
            a("windows-x86_64", "https://github.com/vadimcn/codelldb/releases/download/v1.12.3/codelldb-win32-x64.vsix", "a916e509308dac817732f63ca604a8b93ed29cd16f38a2fa9f0b64ed58e8f51a", 50943475),
        ],
        homepage: "https://github.com/vadimcn/codelldb",
    },
    // Audit de sécurité (secaudit.rs) : téléchargés à la première analyse qui les demande.
    Tool {
        id: "psalm",
        name: "Psalm",
        purpose: "Audit de sécurité : propagation des entrées en PHP (lancé par php)",
        group: "Audit de sécurité",
        version: "7.41.0",
        kind: Kind::Program { exe: "psalm.phar" },
        assets: &[a("any", "https://github.com/vimeo/psalm/releases/download/7.41.0/psalm.phar", "0b249c278bb8782fd9f749c1966761c1b3921ad34eaae633a26b8429324e7400", 79933911)],
        homepage: "https://psalm.dev",
    },
    Tool {
        id: "gitleaks",
        name: "Gitleaks",
        purpose: "Audit de sécurité : secrets dans l'historique git",
        group: "Audit de sécurité",
        version: "8.30.1",
        kind: Kind::Program { exe: "gitleaks" },
        assets: &[
            a("linux-x86_64", "https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_linux_x64.tar.gz", "551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb", 8230402),
            a("linux-aarch64", "https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_linux_arm64.tar.gz", "e4a487ee7ccd7d3a7f7ec08657610aa3606637dab924210b3aee62570fb4b080", 7601421),
            a("macos-aarch64", "https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_darwin_arm64.tar.gz", "b40ab0ae55c505963e365f271a8d3846efbc170aa17f2607f13df610a9aeb6a5", 7897593),
            a("macos-x86_64", "https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_darwin_x64.tar.gz", "dfe101a4db2255fc85120ac7f3d25e4342c3c20cf749f2c20a18081af1952709", 8359235),
            a("windows-x86_64", "https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/gitleaks_8.30.1_windows_x64.zip", "d29144deff3a68aa93ced33dddf84b7fdc26070add4aa0f4513094c8332afc4e", 8438883),
        ],
        homepage: "https://github.com/gitleaks/gitleaks",
    },
    Tool {
        id: "trivy",
        name: "Trivy",
        purpose: "Audit de sécurité : Dockerfile, docker-compose, Kubernetes",
        group: "Audit de sécurité",
        version: "0.77.0",
        kind: Kind::Program { exe: "trivy" },
        assets: &[
            a("linux-x86_64", "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-64bit.tar.gz", "c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6", 53080331),
            a("linux-aarch64", "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-ARM64.tar.gz", "fd74c0251b136a68532f1cdbe38c3a52c2da1b4f11b0b81f643babfbc36ca595", 47708446),
            a("macos-aarch64", "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_macOS-ARM64.tar.gz", "83a0ed9b360e31c07b9bdfed3dadea01136f83fbe3b7f6f57112b2aa033783c5", 50112717),
            a("macos-x86_64", "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_macOS-64bit.tar.gz", "80418b41b3371b2013a28d438f6051e0d430ba6619a71efb4bcb423b367fdfd7", 54173535),
            a("windows-x86_64", "https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_windows-64bit.zip", "a9edb7f1fa8cc1617368dc9012a949448f37e0649f3995028bf15d0915115ceb", 54285569),
        ],
        homepage: "https://trivy.dev",
    },
    Tool {
        id: "opengrep",
        name: "Opengrep",
        purpose: "Audit de sécurité : motifs dangereux (PHP, JavaScript, Python)",
        group: "Audit de sécurité",
        version: "2.1.0",
        kind: Kind::Program { exe: "opengrep" },
        assets: &[
            a("linux-x86_64", "https://github.com/opengrep/opengrep/releases/download/v2.1.0/opengrep_linux_x86", "d6a68a84c01a3d8ee933f60847decf1b4d0fd7791a26833b32b95922baf28974", 161695104),
            a("linux-aarch64", "https://github.com/opengrep/opengrep/releases/download/v2.1.0/opengrep_linux_aarch64", "3abfc87d66f208efd143a1b408d489af934cea7d9968ab1f37dca001f9886092", 165911416),
            a("macos-aarch64", "https://github.com/opengrep/opengrep/releases/download/v2.1.0/opengrep_osx_arm64", "0beb60121c3f1702c0aee34c0a7ca02599902f16676f54e4a95f317838f19bdd", 175536424),
            a("macos-x86_64", "https://github.com/opengrep/opengrep/releases/download/v2.1.0/opengrep_osx_x86", "4009b6fa5c45e027835b54837eedf7aa5ea7d778c77a9f98f27cfbc463b2a0da", 167123072),
            a("windows-x86_64", "https://github.com/opengrep/opengrep/releases/download/v2.1.0/opengrep_windows_x86.zip", "de250811f7209619e4fdafff55e5f13cb24a70c9cb0ea86435c2c92393ea04ab", 44150190),
        ],
        homepage: "https://github.com/opengrep/opengrep",
    },
    Tool {
        id: "git",
        name: "Git",
        purpose: "Historique, différences, commits, branches",
        group: "Système",
        version: "",
        kind: Kind::Guide { exe: "git", url: GIT_URL },
        assets: &[],
        homepage: GIT_URL,
    },
];

/// Le programme de CodeLLDB dans son .vsix.
#[cfg(windows)]
const CODELLDB: &str = "extension/adapter/codelldb.exe";
#[cfg(not(windows))]
const CODELLDB: &str = "extension/adapter/codelldb";

#[cfg(windows)]
const GIT_URL: &str = "https://git-scm.com/downloads/win";
#[cfg(target_os = "macos")]
const GIT_URL: &str = "https://git-scm.com/downloads/mac";
#[cfg(not(any(windows, target_os = "macos")))]
const GIT_URL: &str = "https://git-scm.com/downloads/linux";

pub fn tool(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.id == id)
}

// ------------------------------------------------------------------------ Dossiers

pub fn tools_dir() -> PathBuf {
    platform::data_dir().join("tools")
}

pub fn models_dir() -> PathBuf {
    platform::data_dir().join("models")
}

/// Les polices téléchargées (lues par fonts.rs en plus de celles du système).
pub fn fonts_dir() -> PathBuf {
    tools_dir().join("fonts")
}

/// Où npm installe les serveurs de langage.
pub fn servers_dir() -> PathBuf {
    platform::data_dir().join("servers")
}

const MANIFEST: &str = "tenet-tool.json";

/// Ce que Tenet a installé : version, et dossier du programme (relatif au dossier de l'outil).
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Manifest {
    pub version: String,
    pub bin: String,
}

pub fn manifest(id: &str) -> Option<Manifest> {
    serde_json::from_slice(&std::fs::read(tools_dir().join(id).join(MANIFEST)).ok()?).ok()
}

static BIN_DIRS: RwLock<Option<Vec<PathBuf>>> = RwLock::new(None);

/// Les dossiers des programmes installés par Tenet (gardés en cache ; voir [`refresh`]).
pub fn bin_dirs() -> Vec<PathBuf> {
    if let Some(d) = BIN_DIRS.read().ok().and_then(|g| g.clone()) {
        return d;
    }
    let mut dirs: Vec<PathBuf> = TOOLS
        .iter()
        .filter(|t| matches!(t.kind, Kind::Program { .. }))
        .filter_map(|t| manifest(t.id).map(|m| tools_dir().join(t.id).join(m.bin)))
        .filter(|d| d.is_dir())
        .collect();
    let npm_bin = servers_dir().join("node_modules/.bin");
    if npm_bin.is_dir() {
        dirs.push(npm_bin);
    }
    if let Ok(mut g) = BIN_DIRS.write() {
        *g = Some(dirs.clone());
    }
    dirs
}

/// Après une installation : les dossiers sont relus.
pub fn refresh() {
    if let Ok(mut g) = BIN_DIRS.write() {
        *g = None;
    }
}

/// Le PATH des programmes lancés par Tenet : ses outils d'abord. None : rien d'installé.
pub fn child_path() -> Option<OsString> {
    let dirs = bin_dirs();
    if dirs.is_empty() {
        return None;
    }
    let path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    std::env::join_paths(dirs.into_iter().chain(path.into_iter().filter(|d| !d.as_os_str().is_empty()))).ok()
}

// ------------------------------------------------------------------------ État

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Installé par Tenet (chemin du programme, du modèle, ou du dossier des polices).
    Tenet(PathBuf),
    /// Trouvé sur le système (PATH, polices du système) ; chemin vide pour une police.
    System(PathBuf),
    Missing,
}

impl Status {
    pub fn present(&self) -> bool {
        !matches!(self, Status::Missing)
    }
}

/// Le programme dans le PATH seulement (hors outils de Tenet).
fn in_system_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    platform::find_in(path, exe)
}

/// Où en est l'outil (quelques accès disque : pas à chaque image).
pub fn status(t: &Tool) -> Status {
    match t.kind {
        Kind::Program { exe } => {
            if let Some(p) = manifest(t.id).and_then(|m| platform::find_in([tools_dir().join(t.id).join(m.bin)], exe)) {
                return Status::Tenet(p);
            }
            in_system_path(exe).map_or(Status::Missing, Status::System)
        }
        Kind::Model { file } => {
            let p = models_dir().join(file);
            if p.is_file() { Status::Tenet(p) } else { Status::Missing }
        }
        Kind::Font { family, files } => {
            let dir = fonts_dir().join(t.id);
            if files.iter().all(|f| dir.join(f).is_file()) {
                return Status::Tenet(dir);
            }
            if t.id == "font-emoji" {
                return crate::emoji::system_font().map_or(Status::Missing, Status::System);
            }
            if crate::fonts::has_family(family) { Status::System(PathBuf::new()) } else { Status::Missing }
        }
        Kind::Npm { packages, bins } => {
            // Tous les programmes : une installation d'avant l'ajout d'un serveur (pyright
            // avant basedpyright) est à compléter.
            let dir = servers_dir().join("node_modules/.bin");
            if let Some(p) = platform::find_in([dir.clone()], bins[0])
                && bins.iter().all(|b| platform::find_in([dir.clone()], b).is_some())
                // TypeScript 7 (le portage en Go) n'a plus de tsserver : le serveur de
                // langage n'y démarre pas.
                && (!packages.iter().any(|p| p.starts_with("typescript@") || *p == "typescript") || servers_dir().join("node_modules/typescript/lib/tsserver.js").is_file())
            {
                return Status::Tenet(p);
            }
            in_system_path(bins[0]).map_or(Status::Missing, Status::System)
        }
        Kind::Guide { exe, .. } => in_system_path(exe).map_or(Status::Missing, Status::System),
        Kind::Adapter { entry } => {
            let p = tools_dir().join(t.id).join(entry);
            if p.is_file() { Status::Tenet(p) } else { Status::Missing }
        }
    }
}

/// La version d'un programme (`--version`, première ligne utile). Lent : pas sur le fil de
/// l'interface.
pub fn probe_version(exe: &Path) -> Option<String> {
    let out = platform::command(exe).arg("--version").stdin(std::process::Stdio::null()).output().ok()?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let line = text.lines().map(str::trim).find(|l| l.chars().any(|c| c.is_ascii_digit()))?;
    Some(line.chars().take(48).collect())
}

/// Le numéro de construction du `llama-server` utilisé (13880). Celui de Tenet se lit dans le nom
/// de son dossier (`llama-b13880` : sur Mac Intel, l'archive est plus ancienne que `version`) ;
/// celui du système est interrogé une seule fois.
pub fn llama_build() -> Option<u32> {
    if let Some(m) = manifest("llama") {
        return m.bin.split_once("llama-b").map_or(m.version.trim_start_matches('b'), |(_, n)| n.split('/').next().unwrap_or(n)).parse().ok();
    }
    static SYSTEM: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *SYSTEM.get_or_init(|| parse_build(&probe_version(&in_system_path("llama-server")?)?))
}

/// « version: 1.0.0-dev (build 12359, commit …) », ou « version: 12110 (…) » avant.
fn parse_build(version: &str) -> Option<u32> {
    let rest = version.split_once("build ").or_else(|| version.split_once("version: "))?.1;
    let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
    n.parse().ok().filter(|n| *n > 1000)
}

/// La version d'un paquet installé par npm dans le dossier des serveurs.
pub fn npm_version(package: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(servers_dir().join("node_modules").join(package).join("package.json")).ok()?).ok()?;
    v.get("version")?.as_str().map(String::from)
}

// ------------------------------------------------------------------------ Demandes

/// Outils manquants demandés par une fonction (autocomplétion, analyse, LSP) : proposés à
/// l'utilisateur par la fenêtre des outils, une fois par session.
static WANTED: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());

/// Une fonction a besoin de l'outil `id` (raison affichée : `why`).
pub fn want(id: &str, why: &str) {
    let Some(t) = tool(id) else { return };
    if t.asset().is_none() && !matches!(t.kind, Kind::Npm { .. } | Kind::Guide { .. }) {
        return;
    }
    if let Ok(mut w) = WANTED.lock()
        && !w.iter().any(|(i, _)| *i == t.id)
    {
        w.push((t.id, why.to_string()));
    }
}

/// Un programme manque (`ruff`, `basedpyright`, `llama-server`…) : l'outil qui le fournit.
pub fn want_exe(exe: &str, why: &str) {
    if let Some(t) = TOOLS.iter().find(|t| t.provides(exe)) {
        want(t.id, why);
    }
}

pub fn take_wanted() -> Vec<(&'static str, String)> {
    WANTED.lock().map(|mut w| std::mem::take(&mut *w)).unwrap_or_default()
}

/// Les outils qu'on ne veut plus se voir proposer (`<données>/tools/ignored`, un par ligne).
pub fn ignored() -> Vec<String> {
    std::fs::read_to_string(tools_dir().join("ignored")).map(|s| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
}

pub fn ignore(id: &str) {
    let mut list = ignored();
    if !list.iter().any(|l| l == id) {
        list.push(id.to_string());
        let _ = std::fs::create_dir_all(tools_dir());
        let _ = std::fs::write(tools_dir().join("ignored"), list.join("\n") + "\n");
    }
}

// ------------------------------------------------------------------------ Installation

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Download { got: u64, total: u64 },
    Verify,
    Unpack,
    /// npm install (durée inconnue).
    Npm,
    Done,
    Failed(String),
    Cancelled,
}

/// Une installation en cours, suivie par l'interface.
pub struct Job {
    pub phase: Mutex<Phase>,
    pub cancel: AtomicBool,
}

impl Job {
    pub fn phase(&self) -> Phase {
        self.phase.lock().map(|p| p.clone()).unwrap_or(Phase::Failed("?".into()))
    }

    pub fn finished(&self) -> bool {
        matches!(self.phase(), Phase::Done | Phase::Failed(_) | Phase::Cancelled)
    }
}

/// Lance l'installation dans un fil. L'interface n'est redessinée qu'à chaque progrès
/// (au plus toutes les 100 ms pendant un téléchargement) et à la fin.
pub fn install(ctx: &egui::Context, t: &'static Tool) -> Arc<Job> {
    let job = Arc::new(Job { phase: Mutex::new(Phase::Download { got: 0, total: t.asset().map_or(0, |a| a.size) }), cancel: AtomicBool::new(false) });
    let (j, ctx) = (job.clone(), ctx.clone());
    std::thread::Builder::new()
        .name(format!("tenet-install-{}", t.id))
        .spawn(move || {
            let result = run(&ctx, &j, t);
            refresh();
            let end = match result {
                Ok(()) => Phase::Done,
                Err(_) if j.cancel.load(Ordering::Relaxed) => Phase::Cancelled,
                Err(e) => Phase::Failed(e),
            };
            if let Ok(mut p) = j.phase.lock() {
                *p = end;
            }
            ctx.request_repaint();
        })
        .ok();
    job
}

fn set(ctx: &egui::Context, job: &Job, phase: Phase) {
    if let Ok(mut p) = job.phase.lock() {
        *p = phase;
    }
    ctx.request_repaint();
}

fn run(ctx: &egui::Context, job: &Job, t: &'static Tool) -> Result<(), String> {
    match t.kind {
        Kind::Npm { packages, .. } => {
            if platform::which("npm").is_none() {
                let node = tool("node").ok_or("node")?;
                run(ctx, job, node)?;
                refresh();
            }
            set(ctx, job, Phase::Npm);
            npm_install(packages, &job.cancel)
        }
        Kind::Guide { .. } => Err(crate::i18n::t("à installer soi-même").to_string()),
        _ => {
            let asset = t.asset().ok_or_else(|| crate::i18n::tr!("pas de version pour {}", current_platform()))?;
            let parts = tools_dir().join(".partial");
            std::fs::create_dir_all(&parts).map_err(|e| e.to_string())?;
            let file_name = asset.url.rsplit('/').next().unwrap_or("download").to_string();
            let part = parts.join(format!("{}-{file_name}", t.id));
            let result = download(ctx, job, asset, &part).and_then(|()| {
                set(ctx, job, Phase::Unpack);
                place(t, &part, &file_name, &job.cancel)
            });
            let _ = std::fs::remove_file(&part);
            result
        }
    }
}

/// Télécharge `asset` dans `dest` en vérifiant son empreinte.
fn download(ctx: &egui::Context, job: &Job, asset: &Asset, dest: &Path) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("tenet/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(None::<Duration>)
        .build()
        .map_err(|e| e.to_string())?;
    let mut resp = client.get(asset.url).send().and_then(|r| r.error_for_status()).map_err(|e| e.to_string())?;
    let total = resp.content_length().unwrap_or(asset.size);
    let mut file = std::fs::File::create(dest).map_err(|e| format!("{} : {e}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let (mut got, mut shown, mut last) = (0u64, 0u64, Instant::now());
    loop {
        if job.cancel.load(Ordering::Relaxed) {
            return Err(crate::i18n::t("annulé").to_string());
        }
        let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        // Un progrès visible (0,5 %) et 100 ms écoulées : une image de plus, pas davantage.
        if (got - shown) * 200 >= total.max(1) && last.elapsed() >= Duration::from_millis(100) {
            shown = got;
            last = Instant::now();
            set(ctx, job, Phase::Download { got, total });
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    set(ctx, job, Phase::Verify);
    let sum: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !asset.sha256.is_empty() && !sum.eq_ignore_ascii_case(asset.sha256) {
        return Err(crate::i18n::tr!("empreinte SHA-256 inattendue ({}) : fichier refusé", &sum[..16]));
    }
    Ok(())
}

/// Range le fichier téléchargé : modèle déplacé, archive dépaquetée (puis le programme trouvé
/// dedans), polices extraites.
fn place(t: &Tool, part: &Path, file_name: &str, cancel: &AtomicBool) -> Result<(), String> {
    match t.kind {
        Kind::Model { file } => {
            let dir = models_dir();
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            move_file(part, &dir.join(file))
        }
        Kind::Font { files, .. } => {
            let dir = fonts_dir().join(t.id);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            if file_name.ends_with(".zip") {
                unzip(part, &dir, Some(files), cancel)
            } else {
                move_file(part, &dir.join(files[0]))
            }
        }
        Kind::Program { exe } => {
            let dest = tools_dir().join(t.id);
            let fresh = tools_dir().join(format!(".{}-new", t.id));
            let _ = std::fs::remove_dir_all(&fresh);
            std::fs::create_dir_all(&fresh).map_err(|e| e.to_string())?;
            let unpacked = if file_name.ends_with(".zip") {
                unzip(part, &fresh, None, cancel)
            } else if file_name.ends_with(".tar.gz") || file_name.ends_with(".tgz") {
                untar_gz(part, &fresh, cancel)
            } else {
                // Le programme lui-même (opengrep_linux_x86, psalm.phar) : renommé.
                std::fs::copy(part, fresh.join(&platform::exe_names(exe)[0])).map(|_| ()).map_err(|e| e.to_string())
            };
            let found = unpacked.and_then(|()| find_program(&fresh, exe).ok_or_else(|| crate::i18n::tr!("{} absent de l'archive", exe)));
            let exe_path = match found {
                Ok(p) => p,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&fresh);
                    return Err(e);
                }
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&exe_path, std::fs::Permissions::from_mode(0o755));
            }
            let bin = exe_path.parent().and_then(|p| p.strip_prefix(&fresh).ok()).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let m = Manifest { version: t.version.to_string(), bin };
            std::fs::write(fresh.join(MANIFEST), serde_json::to_vec_pretty(&m).unwrap_or_default()).map_err(|e| e.to_string())?;
            // L'ancienne version laisse la place (sous Windows, échoue si elle tourne encore).
            if dest.exists() {
                std::fs::remove_dir_all(&dest).map_err(|e| format!("{} : {e}", dest.display()))?;
            }
            std::fs::rename(&fresh, &dest).map_err(|e| e.to_string())
        }
        Kind::Adapter { entry } => {
            let dest = tools_dir().join(t.id);
            let fresh = tools_dir().join(format!(".{}-new", t.id));
            let _ = std::fs::remove_dir_all(&fresh);
            std::fs::create_dir_all(&fresh).map_err(|e| e.to_string())?;
            let gz = file_name.ends_with(".tar.gz") || file_name.ends_with(".tgz");
            let unpacked = if gz { untar_gz(part, &fresh, cancel) } else { unzip(part, &fresh, None, cancel) };
            let checked = unpacked.and_then(|()| if fresh.join(entry).is_file() { Ok(()) } else { Err(crate::i18n::tr!("{} absent de l'archive", entry)) });
            if let Err(e) = checked {
                let _ = std::fs::remove_dir_all(&fresh);
                return Err(e);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(fresh.join(entry), std::fs::Permissions::from_mode(0o755));
            }
            let m = Manifest { version: t.version.to_string(), bin: String::new() };
            std::fs::write(fresh.join(MANIFEST), serde_json::to_vec_pretty(&m).unwrap_or_default()).map_err(|e| e.to_string())?;
            if dest.exists() {
                std::fs::remove_dir_all(&dest).map_err(|e| format!("{} : {e}", dest.display()))?;
            }
            std::fs::rename(&fresh, &dest).map_err(|e| e.to_string())
        }
        _ => Ok(()),
    }
}

/// Le fichier lancé d'un adaptateur de débogage installé par Tenet.
pub fn adapter_entry(id: &str) -> Option<PathBuf> {
    // Tests d'intégration : les adaptateurs téléchargés à part (TENET_DEBUG_ADAPTERS/<id>/…).
    #[cfg(test)]
    let base = std::env::var_os("TENET_DEBUG_ADAPTERS").map(PathBuf::from).unwrap_or_else(tools_dir);
    #[cfg(not(test))]
    let base = tools_dir();
    match tool(id)?.kind {
        Kind::Adapter { entry } => Some(base.join(id).join(entry)).filter(|p| p.is_file()),
        _ => None,
    }
}

fn move_file(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to).map(|_| ()).map_err(|e| format!("{} : {e}", to.display()))
}

/// Le programme `exe` dans l'arbre dépaqueté (au plus 4 niveaux). À défaut du nom exact, un
/// nom suivi de sa plateforme (oxlint : « oxlint-aarch64-apple-darwin »), renommé en `exe`.
fn find_program(root: &Path, exe: &str) -> Option<PathBuf> {
    let found = find_named(root, exe);
    if found.is_some() {
        return found;
    }
    let suffixed = find_suffixed(root, exe)?;
    let target = suffixed.with_file_name(&platform::exe_names(exe)[0]);
    std::fs::rename(&suffixed, &target).ok()?;
    Some(target)
}

fn find_named(root: &Path, exe: &str) -> Option<PathBuf> {
    let names = platform::exe_names(exe);
    find_file(root, |n| names.iter().any(|x| x == n))
}

/// « exe-<plateforme> » (et « .exe » sous Windows), mais pas un fichier d'accompagnement
/// (« oxlint-x.d.ts », « oxlint-x.json »).
fn find_suffixed(root: &Path, exe: &str) -> Option<PathBuf> {
    let prefix = format!("{exe}-");
    find_file(root, |n| {
        let stem = n.strip_suffix(".exe").unwrap_or(n);
        stem.starts_with(&prefix) && !stem.contains('.') && (cfg!(windows) == n.ends_with(".exe"))
    })
}

fn find_file(root: &Path, matches: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut stack = vec![(root.to_path_buf(), 0)];
    let mut found = Vec::new();
    while let Some((dir, depth)) = stack.pop() {
        for e in std::fs::read_dir(&dir).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth < 4 {
                    stack.push((p, depth + 1));
                }
            } else if p.file_name().and_then(|n| n.to_str()).is_some_and(&matches) {
                found.push(p);
            }
        }
    }
    // Le moins profond (node : bin/node plutôt qu'un exemple dans lib/).
    found.into_iter().min_by_key(|p| p.components().count())
}

fn untar_gz(archive: &Path, dest: &Path, cancel: &AtomicBool) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut tar =tar::Archive::new(flate2::read::GzDecoder::new(std::io::BufReader::new(file)));
    tar.set_preserve_permissions(true);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::i18n::t("annulé").to_string());
        }
        let mut entry = entry.map_err(|e| e.to_string())?;
        // unpack_in refuse tout chemin qui sortirait du dossier.
        entry.unpack_in(dest).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Dépaquette un .zip ; `only` : seulement ces fichiers (par leur nom), posés à plat.
fn unzip(archive: &Path, dest: &Path, only: Option<&[&str]>, cancel: &AtomicBool) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let mut wanted: Vec<&str> = only.map(|o| o.to_vec()).unwrap_or_default();
    for i in 0..zip.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::i18n::t("annulé").to_string());
        }
        let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
        // Un chemin qui sortirait du dossier (« ../ », absolu) est ignoré.
        let Some(rel) = f.enclosed_name() else { continue };
        let out = match only {
            Some(names) => {
                let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if f.is_dir() || !names.contains(&name) {
                    continue;
                }
                wanted.retain(|w| *w != name);
                dest.join(name)
            }
            None => dest.join(&rel),
        };
        if f.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut w = std::fs::File::create(&out).map_err(|e| format!("{} : {e}", out.display()))?;
        std::io::copy(&mut f, &mut w).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if let Some(mode) = f.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777));
        }
    }
    match wanted.first() {
        Some(missing) if only.is_some() => Err(crate::i18n::tr!("{} absent de l'archive", missing)),
        _ => Ok(()),
    }
}

/// `npm install` des serveurs de langage dans `<données>/servers` (avec le Node.js de Tenet
/// s'il l'a installé).
pub fn npm_install(packages: &[&str], cancel: &AtomicBool) -> Result<(), String> {
    let dir = servers_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let log = dir.join("npm-install.log");
    let err_file = std::fs::File::create(&log).map_err(|e| e.to_string())?;
    let mut child = platform::command("npm")
        .args(["install", "--prefix"])
        .arg(&dir)
        .args(["--no-fund", "--no-audit", "--loglevel=error"])
        .args(packages)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(err_file)
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { crate::i18n::t("npm est introuvable : installez Node.js").to_string() } else { e.to_string() })?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(crate::i18n::t("annulé").to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                let text = std::fs::read_to_string(&log).unwrap_or_default();
                return Err(text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("npm").trim().to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// oxlint : l'archive porte « oxlint-<plateforme> » ; il est trouvé et renommé en « oxlint ».
    #[test]
    fn a_program_suffixed_by_its_platform_is_found_and_renamed() {
        let dir = std::env::temp_dir().join(format!("tenet-find-program-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ext = if cfg!(windows) { ".exe" } else { "" };
        std::fs::write(dir.join(format!("oxlint-aarch64-apple-darwin{ext}")), b"bin").unwrap();
        std::fs::write(dir.join("oxlint-config.json"), b"{}").unwrap();
        let found = find_program(&dir, "oxlint").unwrap();
        assert_eq!(found, dir.join(&platform::exe_names("oxlint")[0]));
        assert!(found.is_file());
        // Le nom exact l'emporte.
        assert_eq!(find_program(&dir, "oxlint"), Some(found));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn llama_build_is_read_in_both_formats() {
        assert_eq!(parse_build("version: 1.0.0-dev (build 12359, commit b1b770d90d)"), Some(12_359));
        assert_eq!(parse_build("version: 12110 (abcdef123)"), Some(12_110));
        assert_eq!(parse_build("version: 1.2.0"), None);
    }

    #[test]
    fn the_table_is_consistent() {
        let mut ids = std::collections::HashSet::new();
        for t in TOOLS {
            assert!(ids.insert(t.id), "outil en double : {}", t.id);
            for a in t.assets {
                assert!(a.url.starts_with("https://"), "{}", a.url);
                assert_eq!(a.sha256.len(), 64, "empreinte de {}", a.url);
                assert!(a.sha256.chars().all(|c| c.is_ascii_hexdigit()));
                assert!(["any", "linux-x86_64", "linux-aarch64", "macos-aarch64", "macos-x86_64", "windows-x86_64"].contains(&a.platform), "{}", a.platform);
            }
            if matches!(t.kind, Kind::Program { .. }) {
                // Les trois plateformes des paquets de Tenet.
                for p in ["linux-x86_64", "macos-aarch64", "macos-x86_64", "windows-x86_64"] {
                    assert!(t.assets.iter().any(|a| a.platform == p || a.platform == "any"), "{} : pas de {p}", t.id);
                }
            }
        }
        assert!(TOOLS.iter().any(|t| t.provides("typescript-language-server")));
        assert!(TOOLS.iter().any(|t| t.provides("llama-server")));
    }

    /// Un programme livré nu (opengrep_linux_x86, psalm.phar) : renommé, rendu exécutable.
    #[test]
    fn raw_programs_are_renamed() {
        let dir = std::env::temp_dir().join(format!("tenet-tools-raw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("opengrep_linux_x86");
        std::fs::write(&part, b"#!/bin/sh\n").unwrap();
        let t = tool("opengrep").unwrap();
        place(t, &part, "opengrep_linux_x86", &AtomicBool::new(false)).unwrap();
        let found = platform::find_in([tools_dir().join("opengrep").join(manifest("opengrep").unwrap().bin)], "opengrep");
        assert!(found.is_some());
        let _ = std::fs::remove_dir_all(tools_dir().join("opengrep"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archives_are_unpacked_and_the_program_found() {
        let dir = std::env::temp_dir().join(format!("tenet-tools-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Un .tar.gz comme ceux de ruff : un dossier, le programme dedans.
        let tgz = dir.join("a.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(std::fs::File::create(&tgz).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            let data = b"#!/bin/sh\necho 1.0\n";
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, "ruff-x/ruff", &data[..]).unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let out = dir.join("out");
        untar_gz(&tgz, &out, &AtomicBool::new(false)).unwrap();
        let exe = if cfg!(windows) { None } else { find_program(&out, "ruff") };
        if !cfg!(windows) {
            assert_eq!(exe, Some(out.join("ruff-x/ruff")));
        }
        // Un .zip de polices : seulement les fichiers voulus, à plat.
        let z = dir.join("f.zip");
        {
            let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            w.start_file("fonts/variable/A.ttf", o).unwrap();
            w.write_all(b"a").unwrap();
            w.start_file("fonts/ttf/B.ttf", o).unwrap();
            w.write_all(b"b").unwrap();
            w.finish().unwrap();
        }
        let fonts = dir.join("fonts");
        unzip(&z, &fonts, Some(&["A.ttf"]), &AtomicBool::new(false)).unwrap();
        assert!(fonts.join("A.ttf").is_file() && !fonts.join("B.ttf").exists());
        assert!(unzip(&z, &fonts, Some(&["C.ttf"]), &AtomicBool::new(false)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
