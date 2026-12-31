//! CLIP ViT-B/32 and the multilingual Sentence Transformers text encoder.
//! Both produce unit vectors in the same 512-dimensional space.
use super::*;
use crate::onnx::Tensor;
use image::{RgbaImage, imageops};
use tokenizers::Tokenizer;

pub(super) const DIM: usize = 512;
const HIDDEN: usize = 768;
pub(super) type Vector = [f32; DIM];

pub(super) fn normalize<const N: usize>(mut v: [f32; N]) -> Result<[f32; N]> {
    let length = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    ensure!(length.is_finite() && length > 0., "Invalid embedding");
    for x in &mut v {
        *x /= length;
    }
    Ok(v)
}

pub(super) struct Text {
    tokenizer: Tokenizer,
    transformer: Session,
    projection: Vec<f32>,
    generic: Vector,
    prompts: HashMap<&'static str, Vector>,
}
impl Text {
    pub(super) fn open(dir: &Path) -> Result<Self> {
        let tokenizer = Tokenizer::from_bytes(download::TOKENIZER.read(dir)?)
            .map_err(|_| anyhow::anyhow!("Invalid tokenizer"))?;
        let transformer =
            Session::open(&download::TEXT.read(dir)?).context("Text model unavailable")?;
        // The pinned safetensors file contains exactly one little-endian
        // float32 matrix after the length-prefixed JSON header, no bias.
        let data = download::PROJECTION.read(dir)?;
        let start = 8 + u64::from_le_bytes(data[..8].try_into()?) as usize;
        ensure!(start + DIM * HIDDEN * 4 == data.len(), "Invalid projection");
        let projection = data[start..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|s| f32::from_le_bytes(*s))
            .collect();
        let mut encoder = Self {
            tokenizer,
            transformer,
            projection,
            generic: [0.; DIM],
            prompts: HashMap::new(),
        };
        // Some photos score highly for almost any description. Subtract
        // their generic score via one shared query vector, once per search.
        const PROMPTS: [&str; 9] = [
            "image",
            "a picture",
            "photo",
            "a photograph",
            "a picture of something",
            "an image of something",
            "изображение",
            "на фото",
            "照片",
        ];
        for prompt in PROMPTS {
            let vector = encoder.encode(prompt)?;
            for (sum, x) in encoder.generic.iter_mut().zip(vector) {
                *sum += x / PROMPTS.len() as f32;
            }
        }
        Ok(encoder)
    }

    pub(super) fn generic(&self) -> &Vector {
        &self.generic
    }

    pub(super) fn query(&mut self, query: &str) -> Result<Vector> {
        let words = query.nfc().collect::<String>().to_lowercase();
        if let Some(subject) = people::Subject::parse(&words) {
            return self.people_query(subject);
        }
        let raw = self.encode(&words)?;
        // A photographic context helps terse object searches. Preserve
        // the original embedding if the longer input exceeds the limit.
        let contextual = self.encode(&format!("a photo of {words}")).unwrap_or(raw);
        Ok(std::array::from_fn(|i| {
            0.4 * raw[i] + 0.6 * contextual[i] - self.generic[i]
        }))
    }

    // Build and cache only the prompts needed by this search. The combined
    // vector represents score differences, so do not normalize it again.
    fn people_query(&mut self, subject: people::Subject) -> Result<Vector> {
        let mut query = [0.; DIM];
        for (prompt, weight) in subject.prompts() {
            if !self.prompts.contains_key(prompt) {
                let vector = self.encode(prompt)?;
                self.prompts.insert(prompt, vector);
            }
            for (sum, &x) in query.iter_mut().zip(&self.prompts[prompt]) {
                *sum += weight * x;
            }
        }
        Ok(query)
    }

    fn encode(&mut self, query: &str) -> Result<Vector> {
        ensure!(query.len() <= 1024, "Query too long");
        let tokens = self
            .tokenizer
            .encode(query, true)
            .map_err(|_| anyhow::anyhow!("Cannot tokenize query"))?;
        let n = tokens.len();
        ensure!((3..=128).contains(&n), "Invalid query length");
        let mut ids: Vec<_> = tokens.get_ids().iter().copied().map(i64::from).collect();
        let mut hidden = vec![0.; HIDDEN * n];
        let shape = [1, n as i64];
        self.transformer
            .run(
                [
                    Tensor::Integers(c"input_ids", &mut ids, &shape),
                    Tensor::Integers(c"attention_mask", &mut vec![1; n], &shape),
                ],
                [Tensor::Floats(
                    c"last_hidden_state",
                    &mut hidden,
                    &[1, n as i64, HIDDEN as i64],
                )],
            )
            .context("Cannot encode query")?;
        // No padding for single queries. Mean-pool all tokens including CLS/SEP.
        let mut mean = [0.; HIDDEN];
        for token in hidden.as_chunks::<HIDDEN>().0 {
            for (sum, value) in mean.iter_mut().zip(token) {
                *sum += value / n as f32;
            }
        }
        let mut result = [0.; DIM];
        for (out, row) in result
            .iter_mut()
            .zip(self.projection.as_chunks::<HIDDEN>().0)
        {
            *out = row.iter().zip(&mean).map(|(a, b)| a * b).sum();
        }
        normalize(result)
    }
}

pub(super) struct Vision {
    clip: Session,
}
impl Vision {
    pub(super) fn open(dir: &Path) -> Result<Self> {
        Ok(Self {
            clip: Session::open(&download::VISION.read(dir)?).context("Image model unavailable")?,
        })
    }

    // Combine the center and the complete view before storage, then
    // separately encode each quarter for small or off-center subjects.
    pub(super) fn views(&mut self, frame: &RgbaImage, cancel: &AtomicBool) -> Result<[Vector; 5]> {
        let (w, h) = frame.dimensions();
        let edge = w.min(h);
        ensure!(edge > 0, "Empty image");
        let mut patch = |x, y, width, height| {
            ensure!(
                !cancel.load(std::sync::atomic::Ordering::Relaxed),
                "Cancelled"
            );
            let crop = imageops::crop_imm(frame, x, y, width, height);
            self.encode(&imageops::resize(
                &*crop,
                224,
                224,
                imageops::FilterType::CatmullRom,
            ))
        };
        let full = patch(0, 0, w, h)?;
        let mut result = [full; 5];
        if w != h {
            let center = patch((w - edge) / 2, (h - edge) / 2, edge, edge)?;
            result[0] = std::array::from_fn(|i| (full[i] + center[i]) * 0.5);
        }
        if edge >= 2 {
            for (i, region) in result[1..].iter_mut().enumerate() {
                let x = if i % 2 == 0 { 0 } else { w / 2 };
                let y = if i < 2 { 0 } else { h / 2 };
                *region = patch(
                    x,
                    y,
                    if x == 0 { w / 2 } else { w - x },
                    if y == 0 { h / 2 } else { h - y },
                )?;
            }
        }
        Ok(result)
    }

    fn encode(&mut self, image: &RgbaImage) -> Result<Vector> {
        let mut pixels = vec![0.; 3 * 224 * 224];
        for (i, pixel) in image.pixels().enumerate() {
            for c in 0..3 {
                pixels[c * 224 * 224 + i] = (pixel[c] as f32 / 255.
                    - [0.48145466, 0.4578275, 0.40821073][c])
                    / [0.26862954, 0.2613026, 0.2757771][c];
            }
        }
        let mut result = [0.; DIM];
        self.clip
            .run(
                [Tensor::Floats(
                    c"pixel_values",
                    &mut pixels,
                    &[1, 3, 224, 224],
                )],
                [Tensor::Floats(
                    c"image_embeds",
                    &mut result,
                    &[1, DIM as i64],
                )],
            )
            .context("Cannot encode image")?;
        normalize(result)
    }
}
