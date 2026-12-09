//! Construit une fois les définitions PHP natives de Mago (fonctions, classes) et les embarque compressées.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let prelude = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(mago_prelude::Prelude::build)
        .unwrap()
        .join()
        .unwrap();
    let bytes = prelude.encode().expect("prélude Mago");
    let packed = zstd::bulk::compress(&bytes, 9).unwrap();
    std::fs::write(out.join("prelude.bin"), bytes.len().to_le_bytes().iter().copied().chain(packed).collect::<Vec<u8>>()).unwrap();
}
