#![cfg(windows)]

use onyx_core::normalize_display_path;
use onyx_core::tree::normalize_tree_key;
use onyx_operations::FileOperationsEngine;
use onyx_windows::{enumerate_recycle_bin, restore_recycle_bin_item};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "requires a Windows user session with a working Recycle Bin for the temp volume"]
async fn restores_recycled_file_to_its_original_path() -> Result<(), Box<dyn std::error::Error>> {
    let temp = TempDir::with_prefix("onyx-recycle-roundtrip-")?;
    let directory = PathBuf::from(normalize_display_path(&fs::canonicalize(temp.path())?));
    let path = directory.join("roundtrip.bin");
    let payload = b"Onyx recycle roundtrip\0\xff";
    fs::write(&path, payload)?;

    let report = FileOperationsEngine::new()
        .recycle_items(std::slice::from_ref(&path), CancellationToken::new(), None)
        .await?;
    let source_removed =
        matches!(fs::symlink_metadata(&path), Err(err) if err.kind() == ErrorKind::NotFound);
    assert_eq!(report.succeeded, std::slice::from_ref(&path), "{report:?}");

    // Match the full original path so unrelated items in the user's bin cannot be restored.
    let original_key = normalize_tree_key(&path);
    let deadline = Instant::now() + Duration::from_secs(3);
    let item = loop {
        if let Some(item) = enumerate_recycle_bin()?.into_iter().find(|item| {
            item.original_path
                .as_deref()
                .is_some_and(|original| normalize_tree_key(original) == original_key)
        }) {
            break item;
        }
        assert!(
            Instant::now() < deadline,
            "Recycle Bin did not list {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    restore_recycle_bin_item(&item)?;
    assert!(
        source_removed,
        "recycled file still existed at its original path"
    );
    assert_eq!(fs::read(&path)?, payload);
    assert!(
        enumerate_recycle_bin()?
            .iter()
            .all(|other| other.shell_path != item.shell_path)
    );
    temp.close()?;
    Ok(())
}
