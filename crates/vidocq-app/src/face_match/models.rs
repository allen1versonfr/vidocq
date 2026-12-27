//! First-use Windows CPU runtime and InsightFace antelopev2 weights.
use super::Progress;
use ort::session::Session;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;

const RUNTIME: &str = "https://github.com/microsoft/onnxruntime/releases/download/v1.23.2/onnxruntime-win-x64-1.23.2.zip";
const MODELS: &str = "https://huggingface.co/DIAMONIK7777/antelopev2/resolve/ba0c3e10f4548361eb9a63265d87ce1140ab5a05/";
const DLL: &str = "onnxruntime-win-x64-1.23.2/lib/onnxruntime.dll";

fn valid(path: &Path, digest: &str) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).is_ok() && format!("{:x}", hash.finalize()) == digest
}

fn install(
    dir: &Path,
    name: &str,
    hash: &str,
    progress: &Progress,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = dir.join(name);
    progress.set(format!("Checking {name}…"));
    if valid(&path, hash) {
        return Ok(path);
    }
    let runtime = name.ends_with(".dll");
    let url = if runtime {
        RUNTIME.to_string()
    } else {
        format!("{MODELS}{name}")
    };
    progress.set(format!("Downloading {name}…"));
    let mut response = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(900))
        .build()?
        .get(url)
        .send()?
        .error_for_status()?;
    let mut file = NamedTempFile::new_in(dir)?;
    let mut count = 0;
    let mut buffer = vec![0; 128 * 1024];
    loop {
        progress.check()?;
        let n = response.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        count += n;
        if count > 300_000_000 {
            return Err("Download too large".into());
        }
        file.write_all(&buffer[..n])?;
        progress.set(format!("Downloading {name}… {} MB", count / 1_000_000));
    }
    if runtime {
        let mut archive = zip::ZipArchive::new(file.reopen()?)?;
        let mut dll = NamedTempFile::new_in(dir)?;
        io::copy(&mut archive.by_name(DLL)?, &mut dll)?;
        file = dll;
    }
    progress.check()?;
    if !valid(file.path(), hash) {
        return Err("The downloaded file failed its SHA-256 check.".into());
    }
    file.persist(path.as_path())?;
    Ok(path)
}

pub(super) fn load(dir: &Path, progress: &Progress) -> Result<super::inference::Models, String> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Err("Faces needs 64-bit Windows on x64.".into());
    }
    fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let get = |name: &str, hash: &str| {
        progress.check()?;
        install(dir, name, hash, progress).map_err(|e| {
            format!("Could not prepare {name}: {e}. Check the connection and disk space, then try again.")
        })
    };
    // ONNX Runtime permits just one environment per process. Retry failed setup
    // on the next scan, but keep a successful environment across people and jobs.
    static RUNTIME_ENV: std::sync::Mutex<Option<ort::environment::Environment>> =
        std::sync::Mutex::new(None);
    let env = {
        let mut current = RUNTIME_ENV.lock().map_err(|e| e.to_string())?;
        if current.is_none() {
            let dll = get(
                "onnxruntime-1.23.2.dll",
                "dec964ab1ee36cc9b0ae247d13b376627992fc57dec0454354017ab8fd84f1ea",
            )?;
            let env = ort::init_from(dll)
                .map_err(|e| format!("Cannot load ONNX Runtime: {e}"))?
                .with_telemetry(false)
                .build()
                .map_err(|e| e.to_string())?;
            *current = Some(env);
        }
        current.as_ref().unwrap().clone()
    };
    let detector = get(
        "scrfd_10g_bnkps.onnx",
        "5838f7fe053675b1c7a08b633df49e7af5495cee0493c7dcf6697200b85b5b91",
    )?;
    let encoder = get(
        "glintr100.onnx",
        "4ab1d6435d639628a6f3e5008dd4f929edf4c4124b1a7169e1048f9fef534cdf",
    )?;
    progress.check()?;
    progress.set("Loading face models…".into());
    let session = |path: PathBuf| -> Result<Session, String> {
        progress.check()?;
        Session::builder(&env)
            .and_then(|mut builder| builder.commit_from_file(&path))
            .map_err(|e| format!("Cannot load {}: {e}", path.display()))
    };
    Ok(super::inference::Models {
        detector: session(detector)?,
        encoder: session(encoder)?,
    })
}
