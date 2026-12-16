use serde_json::Value;
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub fn run(input: Value, cancel: &AtomicBool, limit: Duration) -> Result<Value, String> {
    const IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/worker.exe"));
    const HIDDEN: u32 = 0x08000000;
    if IMAGE.is_empty() {
        return Err("Sherlock is missing from this development build.".into());
    }
    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = temp.path().join("sherlock.exe");
    std::fs::write(&path, IMAGE).map_err(|error| error.to_string())?;
    let mut child = Command::new(path)
        .current_dir(temp.path())
        .creation_flags(HIDDEN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let writer = thread::spawn(move || stdin.write_all(input.to_string().as_bytes()));
    let reader = thread::spawn(move || {
        let mut output = Vec::new();
        stdout.read_to_end(&mut output).map(|_| output)
    });
    let started = Instant::now();
    loop {
        let status = child.try_wait();
        if matches!(status, Ok(Some(_))) {
            break;
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        if cancelled || started.elapsed() >= limit || status.is_err() {
            let _ = Command::new("taskkill.exe")
                .args(["/F", "/T", "/PID", &child.id().to_string()])
                .creation_flags(HIDDEN)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancelled {
                "Search cancelled."
            } else {
                "Sherlock stopped or timed out."
            }
            .into());
        }
        thread::sleep(Duration::from_millis(40));
    }
    let _ = writer.join();
    let output = reader
        .join()
        .map_err(|_| "Worker output reader failed.")?
        .map_err(|error| error.to_string())?;
    let response: Value =
        serde_json::from_slice(&output).map_err(|_| "Sherlock returned an invalid response.")?;
    if let Some(error) = response.get("error").and_then(Value::as_str) {
        return Err(error.into());
    }
    Ok(response)
}
