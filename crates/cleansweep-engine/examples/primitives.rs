//! Lets tests/compare_primitives.py run single picture operations: `primitives OP W H C ARGS...`, pixels on stdin.
use engine::{cv, pil::*};
use std::io::{Read, Write};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let n = |i: usize| a[i].parse::<usize>().unwrap();
    let mut d = vec![];
    std::io::stdin().read_to_end(&mut d).unwrap();
    let first = n(1) * n(2) * n(3);
    let rest = d.split_off(first);
    let g = Img::new(n(1), n(2), n(3), d);
    let out = match a[0].as_str() {
        "box" => g.resize(n(4), n(5), Filter::Box).d,
        "bilinear" => g.resize(n(4), n(5), Filter::Bilinear).d,
        "lanczos" => g.resize(n(4), n(5), Filter::Lanczos).d,
        "gray" => g.gray().d,
        "max3" => g.max3().d,
        "min3" => g.min3().d,
        "blur" => g.gaussian_blur(2.0).d,
        "turn" => g.turn(Turn::from_id(n(4) as i64).unwrap()).d,
        "area" => cv::resize_area_u8(&g, n(4), n(5)).d,
        "cubic" => cv::resize_cubic_u8(&g, n(4), n(5)).d,
        "exact" => cv::resize_linear_exact(&g, n(4), n(5)).d,
        "orb" => {
            let p = cv::orb(&g, 400, 10);
            p.pts
                .iter()
                .zip(&p.des)
                .flat_map(|(p, d)| [&p[0].to_le_bytes()[..], &p[1].to_le_bytes()[..], d].concat())
                .collect()
        }
        "template" => {
            let t = Img::new(n(4), n(5), 1, rest);
            let (s, x, y) = cv::Searcher::new(&(&g).into()).best(&(&t).into());
            format!("{s} {x} {y}").into_bytes()
        }
        _ => panic!("unknown operation"),
    };
    std::io::stdout().write_all(&out).unwrap();
}
