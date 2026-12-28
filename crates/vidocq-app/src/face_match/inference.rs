//! SCRFD detection, five-point alignment, then ArcFace recognition.
use super::{Embedding, Progress};
use image::{
    RgbImage,
    imageops::{self, FilterType},
};
use ort::{session::Session, value::Tensor};

pub(super) struct Models {
    pub detector: Session,
    pub encoder: Session,
}

const SIDE: usize = 640;
type Points = [(f32, f32); 5];
const TEMPLATE: Points = [
    (38.2946, 51.6963),
    (73.5318, 51.5014),
    (56.0252, 71.7366),
    (41.5493, 92.3655),
    (70.7299, 92.2041),
];

struct Face {
    score: f32,
    bounds: [f32; 4],
    points: Points,
}

impl Face {
    fn area(&self) -> f32 {
        let [l, t, r, b] = self.bounds;
        (r - l) * (b - t)
    }

    fn overlaps(&self, other: &Face) -> bool {
        let [l, t, r, b] = self.bounds;
        let [x, y, u, v] = other.bounds;
        let intersection = (r.min(u) - l.max(x)).max(0.) * (b.min(v) - t.max(y)).max(0.);
        intersection > 0.4 * (self.area() + other.area() - intersection)
    }
}

fn detect(session: &mut Session, img: &RgbImage) -> ort::Result<Vec<Face>> {
    let scale = SIDE as f32 / img.width().max(img.height()) as f32;
    let width = (img.width() as f32 * scale).round().clamp(1., SIDE as f32) as u32;
    let height = (img.height() as f32 * scale).round().clamp(1., SIDE as f32) as u32;
    let resized = imageops::resize(img, width, height, FilterType::Triangle);
    let mut data = vec![-127.5 / 128.; 3 * SIDE * SIDE];
    for (x, y, p) in resized.enumerate_pixels() {
        for c in 0..3 {
            data[(c * SIDE + y as usize) * SIDE + x as usize] = (p[c] as f32 - 127.5) / 128.;
        }
    }
    let input = Tensor::from_array(([1, 3, SIDE, SIDE], data))?;
    let output = session.run(ort::inputs![input])?;
    if output.len() != 9 {
        return Err(ort::Error::new("Expected nine SCRFD outputs"));
    }
    let mut candidates = Vec::new();
    // Two anchors per grid location. Distances and landmarks are in stride units.
    for (level, stride) in [8, 16, 32].into_iter().enumerate() {
        let scores = output[level].try_extract_tensor::<f32>()?.1;
        let boxes = output[level + 3].try_extract_tensor::<f32>()?.1;
        let points = output[level + 6].try_extract_tensor::<f32>()?.1;
        let cols = SIDE / stride;
        if scores.len() != cols * cols * 2
            || boxes.len() != scores.len() * 4
            || points.len() != scores.len() * 10
        {
            return Err(ort::Error::new("Unexpected SCRFD output dimensions"));
        }
        for (i, &score) in scores.iter().enumerate() {
            if score < 0.5 {
                continue;
            }
            let x = (i / 2 % cols) as f32;
            let y = (i / 2 / cols) as f32;
            let d = stride as f32 / scale;
            let b = &boxes[i * 4..];
            let k = &points[i * 10..];
            candidates.push(Face {
                score,
                bounds: [
                    (x - b[0]) * d,
                    (y - b[1]) * d,
                    (x + b[2]) * d,
                    (y + b[3]) * d,
                ],
                points: std::array::from_fn(|j| ((x + k[2 * j]) * d, (y + k[2 * j + 1]) * d)),
            });
        }
    }
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut faces = Vec::new();
    for face in candidates {
        if !faces.iter().any(|other| face.overlaps(other)) {
            faces.push(face)
        }
    }
    faces.sort_by(|a, b| b.area().total_cmp(&a.area()));
    Ok(faces)
}

// Least-squares similarity transform from the 112px ArcFace template back to source pixels.
fn transform(points: Points) -> impl Fn(f32, f32) -> (f32, f32) {
    let center = |points: Points| {
        (
            points.iter().map(|p| p.0).sum::<f32>() / 5.,
            points.iter().map(|p| p.1).sum::<f32>() / 5.,
        )
    };
    let (cx, cy) = center(TEMPLATE);
    let (tx, ty) = center(points);
    let (mut dot, mut cross, mut norm) = (0., 0., 0.);
    for ((x, y), (u, v)) in TEMPLATE.into_iter().zip(points) {
        let (x, y, u, v) = (x - cx, y - cy, u - tx, v - ty);
        dot += x * u + y * v;
        cross += x * v - y * u;
        norm += x * x + y * y;
    }
    let (a, b) = (dot / norm, cross / norm);
    move |x, y| {
        (
            tx + a * (x - cx) - b * (y - cy),
            ty + b * (x - cx) + a * (y - cy),
        )
    }
}

fn aligned_rgb(img: &RgbImage, points: Points) -> Vec<f32> {
    let source = transform(points);
    let mut data = vec![-1.; 3 * 112 * 112];
    for i in 0..112 * 112 {
        let (x, y) = source((i % 112) as f32, (i / 112) as f32);
        if let Some(pixel) = imageops::interpolate_bilinear(img, x, y) {
            for c in 0..3 {
                data[c * 112 * 112 + i] = (pixel[c] as f32 - 127.5) / 127.5
            }
        }
    }
    data
}

fn encode(session: &mut Session, img: &RgbImage, points: Points) -> ort::Result<Embedding> {
    let input = Tensor::from_array(([1, 3, 112, 112], aligned_rgb(img, points)))?;
    let output = session.run(ort::inputs![input])?;
    let values = output[0].try_extract_tensor::<f32>()?.1;
    values
        .try_into()
        .map_err(|_| ort::Error::new("Expected 512 ArcFace values"))
}

impl Models {
    pub(super) fn boxes(&mut self, img: &RgbImage) -> Option<Vec<[f32; 4]>> {
        let faces = detect(&mut self.detector, img).ok()?;
        Some(faces.into_iter().map(|face| face.bounds).collect())
    }

    pub(super) fn embeddings(
        &mut self,
        img: &RgbImage,
        progress: &Progress,
    ) -> Result<Vec<Embedding>, String> {
        let faces =
            detect(&mut self.detector, img).map_err(|e| format!("Detection failed: {e}"))?;
        faces
            .into_iter()
            .map(|face| {
                progress.check()?;
                encode(&mut self.encoder, img, face.points)
                    .map_err(|e| format!("Face comparison failed: {e}"))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_samples_source_pixels_in_rgb_planes() {
        let image = RgbImage::from_fn(224, 224, |x, y| image::Rgb([x as u8, y as u8, 255]));
        let pixels = aligned_rgb(&image, TEMPLATE.map(|(x, y)| (x * 2., y * 2.)));
        let i = 70 * 112 + 20;
        assert!((pixels[i] - (40. - 127.5) / 127.5).abs() < 0.01);
        assert!((pixels[112 * 112 + i] - (140. - 127.5) / 127.5).abs() < 0.01);
        assert_eq!(pixels[2 * 112 * 112 + i], 1.);
    }

    #[test]
    fn alignment_recovers_scale_rotation_and_translation() {
        let map = transform(TEMPLATE.map(|(x, y)| (300. - 2. * y, 2. * x + 10.)));
        let (x, y) = map(20., 70.);
        assert!((x - 160.).abs() < 0.001 && (y - 50.).abs() < 0.001);
    }
}
