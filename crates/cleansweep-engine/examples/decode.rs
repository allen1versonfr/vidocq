//! Lets tests/compare_decoding.py see what the engine reads: `decode photo|gray|frames|meta PATH [SIDE]`.
use engine::{decode, meta};
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = std::path::Path::new(&a[2]);
    let side = a.get(3).map(|s| s.parse().unwrap());
    let mut out = std::io::stdout();
    let mut put = |g: engine::pil::Img| {
        out.write_all(
            &[g.w as u32, g.h as u32, g.c as u32]
                .map(u32::to_le_bytes)
                .concat(),
        )
        .unwrap();
        out.write_all(&g.d).unwrap();
    };
    match a[1].as_str() {
        "photo" => decode::photo(p, side, 1, true).map(put).unwrap(),
        "gray" => decode::photo(p, side, 1, false).map(put).unwrap(),
        "frames" => {
            let mut v = decode::Video::open(p).expect("can't open video");
            let d = v.duration().unwrap();
            for k in 0..4 {
                put(v.gray_at(d * (k as f64 + 0.5) / 4.0).unwrap());
            }
        }
        _ => println!(
            "{}",
            serde_json::to_string(&meta::read(p).unwrap()).unwrap()
        ),
    }
}
