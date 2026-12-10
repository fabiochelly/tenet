//! Les informations de construction affichées dans « À propos » : commit, date, compilateur.
use std::process::Command;

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

fn main() {
    let commit = run("git", &["rev-parse", "--short=9", "HEAD"]).unwrap_or_default();
    let date = run("git", &["log", "-1", "--format=%cs"]).or_else(|| run("date", &["-u", "+%Y-%m-%d"])).unwrap_or_default();
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let rustc = run(&rustc, &["-V"]).unwrap_or_default();
    println!("cargo:rustc-env=TENET_COMMIT={commit}");
    println!("cargo:rustc-env=TENET_COMMIT_DATE={date}");
    println!("cargo:rustc-env=TENET_RUSTC={rustc}");
    println!("cargo:rustc-env=TENET_PROFILE={}", std::env::var("PROFILE").unwrap_or_default());
    for f in ["../../.git/HEAD", "../../.git/refs/heads", "../../.git/packed-refs"] {
        println!("cargo:rerun-if-changed={f}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

/// Windows : l'icône (celle de l'Explorateur, de la barre des tâches) et la version dans
/// tenet.exe. L'icône .ico est faite ici de assets/tenet-256.png (un .ico peut contenir un PNG).
/// Sans compilateur de ressources (rc.exe, windres), un avertissement, pas d'échec.
fn windows_resources() {
    println!("cargo:rerun-if-changed=assets/tenet-256.png");
    let png = std::fs::read("assets/tenet-256.png").expect("assets/tenet-256.png");
    let mut ico = Vec::with_capacity(png.len() + 22);
    ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]); // en-tête : icône, une image
    ico.extend_from_slice(&[0, 0, 0, 0, 1, 0, 32, 0]); // 256 × 256 (0), sans palette, 1 plan, 32 bits
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());
    ico.extend_from_slice(&png);
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("tenet.ico");
    std::fs::write(&out, ico).expect("tenet.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon(&out.to_string_lossy());
    res.set("ProductName", "Tenet");
    res.set("FileDescription", "Tenet — éditeur de code");
    res.set("LegalCopyright", "© 2026 Fabio Chelly · MIT");
    if let Err(e) = res.compile() {
        println!("cargo:warning=ressources Windows (icône) non compilées : {e}");
    }
}
