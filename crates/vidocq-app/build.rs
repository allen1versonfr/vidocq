fn main() {
    println!("cargo:rerun-if-env-changed=VIDOCQ_WORKER");
    let target = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("worker.exe");
    if let Some(worker) = std::env::var_os("VIDOCQ_WORKER") {
        println!("cargo:rerun-if-changed={}", worker.to_string_lossy());
        std::fs::copy(worker, target).expect("copy Sherlock worker");
    } else {
        std::fs::write(target, []).expect("write development placeholder");
    }
}
