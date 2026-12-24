//! How long each stage of a scan takes: `stages FOLDER`.
use std::sync::Mutex;
use std::time::Instant;

fn main() {
    let root = dunce::canonicalize(std::env::args().nth(1).unwrap()).unwrap();
    let start = Instant::now();
    let seen: Mutex<Vec<(String, f64)>> = Mutex::new(vec![]);
    engine::scan::scan(
        &root,
        false,
        true,
        &[],
        &|stage, _, _| {
            let mut s = seen.lock().unwrap();
            let t = start.elapsed().as_secs_f64();
            match s.last_mut() {
                Some(l) if l.0 == stage => l.1 = t,
                _ => s.push((stage.into(), t)),
            }
        },
        None,
    )
    .unwrap();
    let mut last = 0.0;
    for (stage, t) in seen.into_inner().unwrap() {
        println!("{:6.2}s  {stage}", t - last);
        last = t;
    }
    println!("{:6.2}s  total", start.elapsed().as_secs_f64());
}
