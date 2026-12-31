//! The only network path for camera search. No library data or queries enter
//! a request. Publish the directory only after verifying every pinned asset.
use super::*;
use reqwest::{StatusCode, blocking::Client, header};
use std::{
    io::{Read, Write},
    time::Duration,
};

const TEXT_REPO: &str = "https://huggingface.co/sentence-transformers/clip-ViT-B-32-multilingual-v1/resolve/58edf8cada9e398793dca955574a48cbb7f18be2";
const IMAGE_REPO: &str = "https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523";

pub(super) const ASSETS: [Asset; 4] = [TOKENIZER, PROJECTION, VISION, TEXT];

pub(super) struct Asset {
    repo: &'static str,
    path: &'static str,
    size: u64,
    digest: &'static str,
}

pub(super) const VISION: Asset = Asset {
    repo: IMAGE_REPO,
    path: "onnx/vision_model_quantized.onnx",
    size: 89_117_001,
    digest: "583fd1110a514667812fee7d684952aaf82a99b959760c8d7dca7e0ab9839299",
};
pub(super) const TEXT: Asset = Asset {
    repo: TEXT_REPO,
    path: "onnx/model_quint8_avx2.onnx",
    size: 135_377_779,
    digest: "fbc8fbeaa5237d96bd1bf430057c70d34de8334a463e933a5faa305f6caeed9c",
};
pub(super) const TOKENIZER: Asset = Asset {
    repo: TEXT_REPO,
    path: "tokenizer.json",
    size: 1_961_847,
    digest: "5b4e1a8171c81dfd666ae40265b9530c6e0b3d53923fe8ac493dcc84229adf81",
};
pub(super) const PROJECTION: Asset = Asset {
    repo: TEXT_REPO,
    path: "2_Dense/model.safetensors",
    size: 1_572_984,
    digest: "d12568dc7300970a4d3dbb49068ad16cd89b99840b74b026f8e48071e9414f74",
};

impl Asset {
    pub(super) fn file(&self, dir: &Path) -> PathBuf {
        dir.join(self.path.rsplit('/').next().unwrap())
    }

    fn verify(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() as u64 == self.size
                && format!("{:x}", Sha256::digest(bytes)) == self.digest,
            "Model verification failed"
        );
        Ok(())
    }

    pub(super) fn read(&self, dir: &Path) -> Result<Vec<u8>> {
        let path = self.file(dir);
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_file() && !link(&meta) && meta.len() == self.size,
            "Invalid model file"
        );
        let mut data = Vec::with_capacity(self.size as usize);
        fs::File::open(path)?
            .take(self.size + 1)
            .read_to_end(&mut data)?;
        self.verify(&data)?;
        Ok(data)
    }

    // Resume a dropped connection at the last byte actually received. A
    // non-range server may only supply the file from its beginning.
    fn fetch(&self, client: &Client, progress: &mut impl FnMut(u64) -> bool) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(self.size as usize);
        let mut failures = 0;
        while data.len() < self.size as usize {
            let start = data.len() as u64;
            ensure!(progress(start), "Cancelled");
            let end = (start + 8 * 1024 * 1024).min(self.size) - 1;
            let mut request = client.get(format!("{}/{}", self.repo, self.path));
            if end + 1 < self.size || start != 0 {
                request = request.header(header::RANGE, format!("bytes={start}-{end}"));
            }
            let read =
                || -> Result<()> {
                    let mut response = request.send()?.error_for_status()?;
                    let limit =
                        match response.status() {
                            StatusCode::OK if start == 0 => self.size,
                            StatusCode::PARTIAL_CONTENT
                                if response.headers().get(header::CONTENT_RANGE).is_some_and(
                                    |v| v == format!("bytes {start}-{end}/{}", self.size).as_str(),
                                ) =>
                            {
                                end + 1
                            }
                            _ => anyhow::bail!("Unexpected model response"),
                        };
                    let mut buffer = [0; 65536];
                    while (data.len() as u64) < limit {
                        let n = response.read(&mut buffer)?;
                        ensure!(
                            n > 0 && data.len() as u64 + n as u64 <= limit,
                            "Unexpected model size"
                        );
                        data.extend_from_slice(&buffer[..n]);
                        ensure!(progress(data.len() as u64), "Cancelled");
                    }
                    Ok(())
                };
            if let Err(e) = read() {
                failures += 1;
                if failures >= 3 || !progress(data.len() as u64) {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(400));
            } else {
                failures = 0;
            }
        }
        self.verify(&data)?;
        Ok(data)
    }
}

pub(super) fn install(root: &Path, mut progress: impl FnMut(u8) -> bool) -> Result<()> {
    ensure!(Session::available(), "Missing ONNX Runtime");
    let dir = tempfile::Builder::new()
        .prefix("camera-model-")
        .tempdir_in(root)?;
    let client = Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(90))
        .build()?;
    let assets = ASSETS;
    let total = assets.iter().map(|a| a.size).sum::<u64>();
    let mut done = 0;
    for asset in assets {
        let bytes = asset.fetch(&client, &mut |n| progress(((done + n) * 100 / total) as u8))?;
        let mut file = fs::File::create_new(asset.file(dir.path()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        done += asset.size;
    }
    ensure!(progress(100), "Cancelled");
    fs::rename(dir.path(), root.join(DIRECTORY))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_has_unique_destinations_and_matches_the_settings_size() {
        let files: std::collections::HashSet<_> =
            ASSETS.iter().map(|a| a.file(Path::new("model"))).collect();
        assert_eq!(files.len(), ASSETS.len());
        assert_eq!(ASSETS.iter().map(|a| a.size).sum::<u64>(), 228_029_611);
    }
}
