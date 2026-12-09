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
}
