use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Starts a program without a console window.
pub const HIDDEN: u32 = 0x08000000;

/// Ends a program and everything it started.
pub fn kill_tree(child: &mut Child) {
    let _ = Command::new("taskkill.exe")
        .args(["/F", "/T", "/PID", &child.id().to_string()])
        .creation_flags(HIDDEN)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
    let _ = child.wait();
}

pub fn run(input: Value, cancel: &AtomicBool, limit: Duration) -> Result<Value, String> {
    run_streaming(input, cancel, limit, &|_, _| {})
}

/// Runs the worker and passes on each finished check while it is still working.
pub fn run_streaming(
    input: Value,
    cancel: &AtomicBool,
    limit: Duration,
    emit: crate::native::Emit,
) -> Result<Value, String> {
    const IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/worker.exe"));
    if IMAGE.is_empty() {
        return Err("Sherlock is missing from this development build.".into());
    }
    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
    let path = temp.path().join("sherlock.exe");
    std::fs::write(&path, IMAGE).map_err(|error| error.to_string())?;
    let stream = input["stream"] == true;
    let mut child = Command::new(path)
        .current_dir(temp.path())
        .creation_flags(HIDDEN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let writer = thread::spawn(move || stdin.write_all(input.to_string().as_bytes()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let collected = Arc::clone(&events);
    let reader = thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            if stdout.read_until(b'\n', &mut line)? == 0 {
                return Ok::<_, std::io::Error>(());
            }
            if let Ok(event) = serde_json::from_slice::<Value>(&line) {
                collected.lock().unwrap().push(event);
            }
        }
    });
    let started = Instant::now();
    let mut passed_on = 0;
    let timed_out = loop {
        let fresh: Vec<_> = {
            let events = events.lock().unwrap();
            events[passed_on..].to_vec()
        };
        passed_on += fresh.len();
        for event in fresh {
            if let Some(check) = event.get("check") {
                emit(
                    check,
                    event.get("profile").filter(|profile| profile.is_object()),
                );
            }
        }
        let status = child.try_wait();
        if matches!(status, Ok(Some(_))) {
            break false;
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        let timed_out = started.elapsed() >= limit;
        if cancelled || timed_out || status.is_err() {
            kill_tree(&mut child);
            if cancelled {
                return Err("Search cancelled.".into());
            }
            if status.is_err() || !stream {
                return Err("Sherlock stopped or timed out.".into());
            }
            break timed_out;
        }
        thread::sleep(Duration::from_millis(40));
    };
    if !timed_out {
        let _ = writer.join();
        reader
            .join()
            .map_err(|_| "Worker output reader failed.")?
            .map_err(|error| error.to_string())?;
    }
    let mut events = events.lock().unwrap();
    if timed_out {
        if events
            .last()
            .is_some_and(|event| event["checks"].is_array())
        {
            return Ok(events.pop().unwrap());
        }
        return partial_report(&events);
    }
    let response = events
        .pop()
        .ok_or("Sherlock returned an invalid response.")?;
    if let Some(error) = response.get("error").and_then(Value::as_str) {
        return Err(error.into());
    }
    Ok(response)
}

fn partial_report(events: &[Value]) -> Result<Value, String> {
    let planned = events
        .iter()
        .find_map(|event| event["planned_checks"].as_u64())
        .ok_or("Sherlock timed out before it started its checks.")?;
    let checks: Vec<_> = events
        .iter()
        .filter_map(|event| event.get("check"))
        .collect();
    let profiles: Vec<_> = events
        .iter()
        .filter_map(|event| event.get("profile"))
        .filter(|profile| profile.is_object())
        .collect();
    let unfinished = planned.saturating_sub(checks.len() as u64);
    let unavailable = checks
        .iter()
        .filter(|check| !matches!(check["outcome"].as_str(), Some("match" | "not_found")))
        .count() as u64;
    Ok(json!({
        "profiles":profiles,
        "checks":checks,
        "unavailable":unavailable,
        "unfinished_checks":unfinished,
        "timed_out":true
    }))
}
