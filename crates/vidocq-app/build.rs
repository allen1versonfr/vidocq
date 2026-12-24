use std::{io::Write, path::PathBuf};

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        // Some editions of Windows come without these, and Vidocq has to start there too.
        for part in ["mfplat.dll", "mfreadwrite.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{part}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    println!("cargo:rerun-if-env-changed=VIDOCQ_WORKER");
    let target = out.join("worker.exe");
    if let Some(worker) = std::env::var_os("VIDOCQ_WORKER") {
        println!("cargo:rerun-if-changed={}", worker.to_string_lossy());
        std::fs::copy(worker, target).expect("copy Sherlock worker");
    } else {
        std::fs::write(target, []).expect("write development placeholder");
    }
    println!("cargo:rerun-if-env-changed=VIDOCQ_DECODERS");
    let decoders = std::env::var_os("VIDOCQ_DECODERS").map(PathBuf::from);
    std::fs::write(out.join("decoders.bin"), pack(decoders)).expect("write CleanSweep decoders");
}

/// All files of the folder in one compressed piece: name length, name, size, contents.
fn pack(folder: Option<PathBuf>) -> Vec<u8> {
    let Some(folder) = folder else {
        return Vec::new();
    };
    println!("cargo:rerun-if-changed={}", folder.display());
    let mut files: Vec<_> = std::fs::read_dir(folder)
        .expect("read the decoder folder")
        .map(|entry| entry.expect("read the decoder folder").path())
        .collect();
    files.sort();
    let mut packed = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    for file in files {
        let name = file.file_name().unwrap().to_str().unwrap().as_bytes();
        let contents = std::fs::read(&file).expect("read a decoder");
        packed.write_all(&[name.len() as u8]).unwrap();
        packed.write_all(name).unwrap();
        packed
            .write_all(&(contents.len() as u64).to_le_bytes())
            .unwrap();
        packed.write_all(&contents).unwrap();
    }
    packed.finish().unwrap()
}
