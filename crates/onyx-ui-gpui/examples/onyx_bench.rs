//! Reproducible Onyx performance benchmark aligned with RustyFiles's published benchmark suite:
//! 1. Enumerate a 100,000-file directory (`FsEngine`, cold + warm + batched time-to-first-batch).
//! 2. Copy 10,000 small 1 KiB files (`FileOperationsEngine`, standard + byte-verified).
//! 3. Extract a 10,000-file ZIP archive (`onyx_operations::extract_archive`).
//! 4. Search across 100,000 files (`SearchIndex` SQLite FTS5 + `LiveSearchEngine`).

use onyx_core::GenerationId;
use onyx_fs::{EnumerationOptions, FsEngine};
use onyx_operations::{
    ConflictDecision, ConflictInfo, ConflictPolicy, ConflictResolution, FileOperationsEngine,
    TransferOptions, create_archive, extract_archive,
};
use onyx_search::{LiveSearchEngine, SearchIndex, SearchQuery};
use rayon::prelude::*;
use std::error::Error;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const FLAT_FILE_COUNT: usize = 100_000;
const NEEDLE_COUNT: usize = 20;
const COPY_FILE_COUNT: usize = 10_000;
const COPY_FILE_BYTES: usize = 1024;
const WARM_ENUM_RUNS: usize = 3;
const INDEX_QUERY_RUNS: usize = 5;

fn median_ms(mut samples: Vec<f64>) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(f64::total_cmp);
    let mid = samples.len() / 2;
    if samples.len().is_multiple_of(2) {
        (samples[mid - 1] + samples[mid]) / 2.0
    } else {
        samples[mid]
    }
}

fn create_flat_100k_dataset(root: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(root)?;
    const EXTS: [&str; 5] = ["txt", "rs", "json", "log", "png"];

    (0..FLAT_FILE_COUNT).into_par_iter().try_for_each(|idx| {
        let path = if idx < NEEDLE_COUNT {
            root.join(format!("needle_report_{idx:02}.txt"))
        } else {
            let ext = EXTS[idx % EXTS.len()];
            root.join(format!("item_{idx:06}.{ext}"))
        };
        File::create(path)?;
        Ok::<(), std::io::Error>(())
    })?;

    Ok(())
}

fn create_copy_10k_dataset(root: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    fs::create_dir_all(root)?;
    let payload = [b'O'; COPY_FILE_BYTES];

    let paths: Vec<PathBuf> = (0..COPY_FILE_COUNT)
        .into_par_iter()
        .map(|idx| -> Result<PathBuf, std::io::Error> {
            let path = root.join(format!("file_{idx:05}.dat"));
            let mut file = File::create(&path)?;
            file.write_all(&payload)?;
            Ok(path)
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(paths)
}

async fn run_benchmarks() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let bench_root = temp.path();

    println!("=== Onyx 100k / RustyFiles-Parity Benchmark ===");
    println!("Workspace root: {}", bench_root.display());
    println!();

    // --- Setup (excluded from workload measurements) ---
    let setup_sw = Instant::now();
    let flat_100k = bench_root.join("flat_100k");
    create_flat_100k_dataset(&flat_100k)?;

    let copy_10k_dir = bench_root.join("copy_10k_src");
    let copy_sources = create_copy_10k_dataset(&copy_10k_dir)?;

    let archive_path = bench_root.join("archive_10k.zip");
    create_archive(
        vec![copy_10k_dir.clone()],
        archive_path.clone(),
        None,
        CancellationToken::new(),
    )
    .await?;
    let setup_secs = setup_sw.elapsed().as_secs_f64();
    println!(
        "Setup complete in {setup_secs:.2} s (100,000 flat files + 10,000 x 1 KiB files + 10k ZIP)"
    );
    println!();

    // --- 1. Open 100,000-file folder (`FsEngine`) ---
    let fs_engine = FsEngine::new();
    let cold_sw = Instant::now();
    let cold_entries = fs_engine
        .enumerate_dir(
            flat_100k.clone(),
            GenerationId::new(1),
            EnumerationOptions::default(),
            CancellationToken::new(),
        )
        .await?;
    let enum_cold_ms = cold_sw.elapsed().as_secs_f64() * 1000.0;
    if cold_entries.len() != FLAT_FILE_COUNT {
        return Err(format!(
            "expected {FLAT_FILE_COUNT} enumerated entries, got {}",
            cold_entries.len()
        )
        .into());
    }

    let mut warm_runs_ms = Vec::with_capacity(WARM_ENUM_RUNS);
    for run_idx in 0..WARM_ENUM_RUNS {
        let sw = Instant::now();
        let entries = fs_engine
            .enumerate_dir(
                flat_100k.clone(),
                GenerationId::new((run_idx + 2) as u64),
                EnumerationOptions::default(),
                CancellationToken::new(),
            )
            .await?;
        let elapsed_ms = sw.elapsed().as_secs_f64() * 1000.0;
        if entries.len() != FLAT_FILE_COUNT {
            return Err(format!(
                "expected {FLAT_FILE_COUNT} enumerated entries on warm run, got {}",
                entries.len()
            )
            .into());
        }
        warm_runs_ms.push(elapsed_ms);
    }
    let enum_warm_median_ms = median_ms(warm_runs_ms);

    // Batched enumeration: measure time-to-first-batch vs full settled stream.
    let (batch_tx, mut batch_rx) = mpsc::channel(64);
    let batch_engine = FsEngine::new();
    let batch_path = flat_100k.clone();
    let batched_sw = Instant::now();
    let batch_handle = tokio::spawn(async move {
        batch_engine
            .enumerate_dir_batched(
                batch_path,
                GenerationId::new(10),
                EnumerationOptions::default(),
                CancellationToken::new(),
                batch_tx,
            )
            .await
    });
    let mut first_batch_ms = None;
    let mut batched_total_seen = 0usize;
    while let Some(batch) = batch_rx.recv().await {
        if first_batch_ms.is_none() && !batch.entries.is_empty() {
            first_batch_ms = Some(batched_sw.elapsed().as_secs_f64() * 1000.0);
        }
        batched_total_seen = batch.total_seen;
    }
    let _batch_result = batch_handle.await??;
    let batched_settled_ms = batched_sw.elapsed().as_secs_f64() * 1000.0;
    let first_batch_ms = first_batch_ms.unwrap_or(batched_settled_ms);
    if batched_total_seen != FLAT_FILE_COUNT {
        return Err(format!(
            "expected {FLAT_FILE_COUNT} batched entries, got {batched_total_seen}"
        )
        .into());
    }

    println!("[1] Open 100,000-file folder (FsEngine):");
    println!("    Cold enumerate+sort:    {enum_cold_ms:.2} ms");
    println!("    Warm median (3 runs):   {enum_warm_median_ms:.2} ms");
    println!(
        "    Batched first rows:     {first_batch_ms:.2} ms (settled: {batched_settled_ms:.2} ms)"
    );

    // --- 2. Copy 10,000 x 1 KiB files (standard + byte-verified) ---
    let ops = FileOperationsEngine::new();
    let dest_std = bench_root.join("copy_10k_dest_std");
    fs::create_dir_all(&dest_std)?;
    let copy_std_sw = Instant::now();
    let copy_std_report = ops
        .copy_items_with_options(
            &copy_sources,
            &dest_std,
            ConflictPolicy::Overwrite,
            |_: &ConflictInfo| ConflictDecision::for_all(ConflictResolution::Overwrite),
            TransferOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await?;
    let copy_std_secs = copy_std_sw.elapsed().as_secs_f64();
    if copy_std_report.succeeded.len() != COPY_FILE_COUNT || !copy_std_report.failed.is_empty() {
        return Err(format!(
            "standard 10k copy mismatch: succeeded={}, failed={}",
            copy_std_report.succeeded.len(),
            copy_std_report.failed.len()
        )
        .into());
    }

    let dest_ver = bench_root.join("copy_10k_dest_verified");
    fs::create_dir_all(&dest_ver)?;
    let copy_ver_sw = Instant::now();
    let copy_ver_report = ops
        .copy_items_with_options(
            &copy_sources,
            &dest_ver,
            ConflictPolicy::Overwrite,
            |_: &ConflictInfo| ConflictDecision::for_all(ConflictResolution::Overwrite),
            TransferOptions {
                pause_gate: None,
                verify_after_copy: true,
            },
            CancellationToken::new(),
            None,
        )
        .await?;
    let copy_ver_secs = copy_ver_sw.elapsed().as_secs_f64();
    if copy_ver_report.succeeded.len() != COPY_FILE_COUNT || !copy_ver_report.failed.is_empty() {
        return Err(format!(
            "verified 10k copy mismatch: succeeded={}, failed={}",
            copy_ver_report.succeeded.len(),
            copy_ver_report.failed.len()
        )
        .into());
    }

    println!("[2] Copy 10,000 small files (1 KiB each):");
    println!("    Standard (CopyFile2/fast): {copy_std_secs:.2} s");
    println!("    Byte-verified:             {copy_ver_secs:.2} s");

    // --- 3. Extract 10,000-file ZIP archive ---
    let dest_extract = bench_root.join("extract_10k_dest");
    let extract_sw = Instant::now();
    let extract_report = extract_archive(
        archive_path,
        dest_extract,
        ConflictPolicy::Overwrite,
        None,
        CancellationToken::new(),
    )
    .await?;
    let extract_secs = extract_sw.elapsed().as_secs_f64();
    if extract_report.succeeded.len() < COPY_FILE_COUNT || !extract_report.failed.is_empty() {
        return Err(format!(
            "extract 10k zip mismatch: succeeded={}, failed={}",
            extract_report.succeeded.len(),
            extract_report.failed.len()
        )
        .into());
    }

    println!("[3] Extract 10,000-file ZIP archive:");
    println!(
        "    extract_archive:        {extract_secs:.2} s ({} items)",
        extract_report.succeeded.len()
    );

    // --- 4. Search across 100,000 files (`SearchIndex` + `LiveSearchEngine`) ---
    let index_db = bench_root.join("bench_index.db");
    let index = SearchIndex::open(&index_db)?;
    let idx_build_sw = Instant::now();
    let indexed_count = index.index_directory(&flat_100k, &CancellationToken::new())?;
    let idx_build_secs = idx_build_sw.elapsed().as_secs_f64();
    if indexed_count < FLAT_FILE_COUNT {
        return Err(format!(
            "expected at least {FLAT_FILE_COUNT} indexed rows, got {indexed_count}"
        )
        .into());
    }

    let query = SearchQuery {
        text: "needle_report".to_string(),
        max_results: 100,
        ..SearchQuery::default()
    };

    let mut idx_query_samples = Vec::with_capacity(INDEX_QUERY_RUNS);
    let mut idx_hits = 0usize;
    for _ in 0..INDEX_QUERY_RUNS {
        let q_sw = Instant::now();
        let hits = index.query(Some(&flat_100k), &query)?;
        idx_query_samples.push(q_sw.elapsed().as_secs_f64() * 1000.0);
        idx_hits = hits.len();
    }
    let idx_query_median_ms = median_ms(idx_query_samples);
    if idx_hits != NEEDLE_COUNT {
        return Err(format!("expected {NEEDLE_COUNT} indexed search hits, got {idx_hits}").into());
    }

    let live_engine = LiveSearchEngine::new();
    let live_sw = Instant::now();
    let live_hits = live_engine
        .search(flat_100k.clone(), query, CancellationToken::new())
        .await?;
    let live_search_ms = live_sw.elapsed().as_secs_f64() * 1000.0;
    if live_hits.len() != NEEDLE_COUNT {
        return Err(format!(
            "expected {NEEDLE_COUNT} live search hits, got {}",
            live_hits.len()
        )
        .into());
    }

    println!("[4] Search across 100,000 files:");
    println!("    SQLite FTS5 index build: {idx_build_secs:.2} s ({indexed_count} items)");
    println!("    SQLite FTS5 query median:{idx_query_median_ms:.2} ms ({idx_hits} hits)");
    println!(
        "    Live unindexed walk:     {live_search_ms:.2} ms ({} hits)",
        live_hits.len()
    );
    println!();

    // --- Markdown comparison table ---
    println!("### Side-by-Side Comparison (Onyx measured vs. RustyFiles published reference)");
    println!();
    println!(
        "| Workload | Onyx (measured on this PC) | RustyFiles (published 9800X3D) | Windows Explorer (ref) |"
    );
    println!("|---|---:|---:|---:|");
    println!("| Open 100,000 files (cold) | {enum_cold_ms:.1} ms | ~281 ms | ~2,320 ms |");
    println!(
        "| Open 100,000 files (warm / first batch) | {enum_warm_median_ms:.1} ms / {first_batch_ms:.1} ms | ~281 ms | ~2,320 ms |"
    );
    println!("| Copy 10,000 small files (standard) | {copy_std_secs:.2} s | ~1.80 s | ~25.6 s |");
    println!("| Copy 10,000 small files (byte-verified) | {copy_ver_secs:.2} s | n/a | n/a |");
    println!("| Extract 10,000-file ZIP | {extract_secs:.2} s | ~3.6 s | ~32.4 s |");
    println!(
        "| Indexed search (100k items / FTS5) | {idx_query_median_ms:.2} ms (build {idx_build_secs:.2} s) | ~380 ms (global ~3.6M) | — |"
    );
    println!("| Unindexed live search (100k items) | {live_search_ms:.1} ms | — | — |");

    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(32)
        .enable_all()
        .build()?;
    runtime.block_on(run_benchmarks())
}
