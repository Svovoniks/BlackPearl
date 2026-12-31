//! Offline, opt-in benchmark. Only generated scratch profiles are writable by the app.
use super::{Library, lookup, search};
use crate::library::LibraryFolder;
use anyhow::{Result, ensure};
use serde_json::json;
use std::{fs, path::PathBuf, sync::atomic::Ordering, time::Instant};

#[derive(serde::Deserialize)]
struct Album {
    path: PathBuf,
    queries: Vec<String>,
}

#[test]
#[ignore = "requires a local camera model, fixture directories and benchmark manifest"]
fn camera_benchmark() -> Result<()> {
    let manifest = std::env::var_os("BLACKPEARL_BENCHMARK").expect("Set BLACKPEARL_BENCHMARK");
    let albums: Vec<Album> = serde_json::from_slice(&fs::read(manifest)?)?;
    let source = PathBuf::from(
        std::env::var_os("BLACKPEARL_TEST_CAMERA_MODEL").expect("Set BLACKPEARL_TEST_CAMERA_MODEL"),
    )
    .join("camera-search-v1");
    let minimum = match std::env::var("BLACKPEARL_BENCHMARK_MODE").as_deref() {
        Ok("broad") => search::BROAD_CONFIDENCE,
        Ok("balanced") | Err(_) => search::DEFAULT_CONFIDENCE,
        Ok(value) => value
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| {
                anyhow::anyhow!("Expected balanced, broad or a percentage from 1 to 100")
            })?,
    };
    let mut report = Vec::new();
    for album in albums {
        let tmp = tempfile::tempdir()?;
        let db = Library::open(tmp.path())?;
        let dir = tmp.path().join("camera-search-v1");
        fs::create_dir(&dir)?;
        for file in fs::read_dir(&source)? {
            let file = file?;
            if file.file_type()?.is_file()
                && matches!(
                    file.path().extension().and_then(|s| s.to_str()),
                    Some("onnx" | "safetensors" | "json")
                )
            {
                fs::copy(file.path(), dir.join(file.file_name()))?;
            }
        }
        ensure!(
            album.path.is_absolute() && album.path.is_dir(),
            "Choose an absolute fixture directory"
        );
        db.set_folders(&[LibraryFolder {
            path: album.path.to_string_lossy().into_owned(),
            kind: "Camera".into(),
        }])?;
        let model = search::Model::installed(&db).unwrap();
        let files = db.camera_slides(&db.camera_entries(None)?)?;
        let n = files.len();
        ensure!(n > 0, "Empty fixture directory");
        let start = Instant::now();
        let job = search::SearchJob::default();
        if std::env::var("BLACKPEARL_BENCHMARK_BOOST").as_deref() == Ok("1") {
            job.boost.store(true, Ordering::Relaxed);
        }
        let mut previous = 0;
        let mut peak_workers = 0;
        let skipped = model.refresh(&db, &job, |done, _| {
            peak_workers = peak_workers.max(done - previous);
            previous = done;
        })?;
        ensure!(skipped == 0, "Could not index all files");
        let index_ms = start.elapsed().as_millis();
        let start = Instant::now();
        ensure!(model.refresh(&db, &job, |_, _| {})? == 0);
        let reuse_ms = start.elapsed().as_millis();
        let mut queries = Vec::new();
        let files: std::sync::Arc<[_]> = files.into();
        for q in album.queries {
            let start = Instant::now();
            let results = lookup(db.clone(), None, &q, Some(files.clone()))?
                .with_descriptions(&q, &model, minimum);
            let micros = start.elapsed().as_micros();
            ensure!(!results.note.contains("unavailable"), "Search unavailable");
            let entries = results
                .entries
                .iter()
                .map(|f| json!([f.name, f.match_ms]))
                .collect::<Vec<_>>();
            queries.push(json!({"q":q,"matches":entries,"ranked":results.ranked,"us":micros}));
        }
        report.push(json!({"count":n,"peak_workers":peak_workers,"index_ms":index_ms,"reuse_ms":reuse_ms,"bytes":fs::metadata(dir.join("frames.db"))?.len(),"queries":queries}));
    }
    let output =
        std::env::var_os("BLACKPEARL_BENCHMARK_OUTPUT").expect("Set BLACKPEARL_BENCHMARK_OUTPUT");
    serde_json::to_writer(fs::File::create_new(output)?, &report)?;
    Ok(())
}
